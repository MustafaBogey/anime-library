//! Opening and ending times from AniSkip (<https://aniskip.com>), for files whose chapters don't
//! mark them: the player's "Skip intro" and "Skip ending" fall back to them.
//!
//! An episode is looked up by its MyAnimeList id and its number within that entry, both from the
//! title's season mapping (`online_season_map`: the titles mapping's parts, else the count
//! mapping's). Answers are cached per (MAL id, episode) in `online_skip`, misses too, so an
//! episode is asked about at most once a month (a miss: every three days). The player decides
//! whether a window fits the file ([`opening_fits`], [`ending_fits`]); nothing here is trusted
//! blindly. Answers cached before endings were asked for are asked again.

use crate::library::Library;
use rusqlite::Connection;
use serde_json::Value;
use std::time::Duration;

const API: &str = "https://api.aniskip.com/v2/skip-times";
const FOUND_FRESH_SECS: i64 = 30 * 24 * 3600;
const MISS_FRESH_SECS: i64 = 3 * 24 * 3600;

/// An opening or ending song from AniSkip: seconds into the episode, and the length of the
/// episode it was timed on (`None`: not given).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SkipWindow {
    pub start: f64,
    pub end: f64,
    pub timed_on: Option<f64>,
}

/// What AniSkip knows about an episode: its opening and its ending song, either may be missing.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct OnlineSkip {
    pub op: Option<SkipWindow>,
    pub ed: Option<SkipWindow>,
}

/// Whether an AniSkip opening can be used on a file `duration` seconds long: the same rules as
/// a chapter opening (20–150 s, starting before 40 % of the episode), and timed on an episode
/// within a minute of this file's length.
pub fn opening_fits(i: &SkipWindow, duration: f64) -> bool {
    let len = i.end - i.start;
    duration >= 300.0
        && i.start >= 0.0
        && i.start < duration * 0.4
        && (20.0..=150.0).contains(&len)
        && i.end <= duration
        && i.timed_on.is_none_or(|t| t <= 0.0 || (t - duration).abs() <= 60.0)
}

/// Whether an AniSkip ending song can be used on a file `duration` seconds long: 20–180 s (an
/// OVA's credit roll runs near three minutes),
/// starting in the episode's last 40 % (as a chapter ending must) and over by the file's end (a
/// second's slack). The episode it was timed on must be within 20 s of this file's length: an
/// ending sits late, so a cut that differs by more than that has likely moved it.
pub fn ending_fits(i: &SkipWindow, duration: f64) -> bool {
    let len = i.end - i.start;
    duration >= 300.0
        && i.start >= duration * 0.6
        && (20.0..=180.0).contains(&len)
        && i.end <= duration + 1.0
        && i.timed_on.is_none_or(|t| t <= 0.0 || (t - duration).abs() <= 20.0)
}

/// The MAL entry and its episode number for a title's (shown) season and number.
pub(crate) fn mal_episode(conn: &Connection, title_id: i64, season: i64, number: i64) -> Option<(i64, i64)> {
    let (parts, count_parts): (Option<String>, Option<String>) = conn
        .query_row(
            "SELECT m.parts, m.count_parts FROM online_season_map m JOIN titles t ON t.id = m.title_id AND t.path_key = m.title_path_key
             WHERE m.title_id = ?1 AND m.season = ?2",
            rusqlite::params![title_id, season],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .ok()?;
    let find = |raw: Option<String>, titles: bool| -> Option<(i64, i64)> {
        let v: Value = serde_json::from_str(&raw?).ok()?;
        v.as_array()?.iter().find_map(|p| {
            let (first, last, mal) = (p["first"].as_i64()?, p["last"].as_i64()?, p["mal_id"].as_i64()?);
            if number < first || number > last {
                return None;
            }
            let k = if titles { number - p["offset"].as_i64()? } else { number - first + 1 };
            (k >= 1).then_some((mal, k))
        })
    };
    find(parts, true).or_else(|| find(count_parts, false))
}

fn now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

/// The ending columns of `online_skip`, added when missing (rows from before them read as not
/// asked about endings, so they're asked again).
pub(crate) fn ensure_ending_columns(conn: &Connection) {
    let have: Vec<String> = match conn.prepare("PRAGMA table_info(online_skip)") {
        Ok(mut stmt) => stmt.query_map([], |r| r.get::<_, String>(1)).map(|rows| rows.flatten().collect()).unwrap_or_default(),
        Err(_) => return,
    };
    for (name, ty) in [("ed_start", "REAL"), ("ed_end", "REAL"), ("ed_length", "REAL"), ("ed_asked", "INTEGER NOT NULL DEFAULT 0")] {
        if !have.iter().any(|c| c == name) {
            // another thread may add it first: the error is that, and harmless
            let _ = conn.execute(&format!("ALTER TABLE online_skip ADD COLUMN {name} {ty}"), []);
        }
    }
}

/// The cached answer, if still fresh: `Some(None)` is a fresh miss.
fn cached(conn: &Connection, mal: i64, ep: i64) -> Option<Option<OnlineSkip>> {
    type Row = (i64, Option<f64>, Option<f64>, Option<f64>, Option<f64>, Option<f64>, Option<f64>, Option<i64>, i64);
    let (found, op_start, op_end, op_len, ed_start, ed_end, ed_len, ed_asked, at): Row = conn
        .query_row(
            "SELECT found, op_start, op_end, episode_length, ed_start, ed_end, ed_length, ed_asked, fetched_at
             FROM online_skip WHERE mal_id = ?1 AND episode = ?2",
            rusqlite::params![mal, ep],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?, r.get(7)?, r.get(8)?)),
        )
        .ok()?;
    let fresh = now() - at < if found != 0 { FOUND_FRESH_SECS } else { MISS_FRESH_SECS };
    if !fresh || ed_asked.unwrap_or(0) == 0 {
        return None;
    }
    let window = |s: Option<f64>, e: Option<f64>, len: Option<f64>| Some(SkipWindow { start: s?, end: e?, timed_on: len });
    let got = OnlineSkip { op: window(op_start, op_end, op_len), ed: window(ed_start, ed_end, ed_len) };
    Some((found != 0 && got != OnlineSkip::default()).then_some(got))
}

/// The opening and ending in an AniSkip answer (`results[]` with `skipType` "op" and "ed"; a
/// "mixed-ed", credits over the story, isn't one to skip). `None` when it has neither.
pub(crate) fn parse(body: &Value) -> Option<OnlineSkip> {
    if !body["found"].as_bool().unwrap_or(false) {
        return None;
    }
    let results = body["results"].as_array()?;
    let find = |kind: &str| {
        results.iter().find_map(|r| {
            if r["skipType"].as_str() != Some(kind) {
                return None;
            }
            Some(SkipWindow {
                start: r["interval"]["startTime"].as_f64()?,
                end: r["interval"]["endTime"].as_f64()?,
                timed_on: r["episodeLength"].as_f64().filter(|l| *l > 0.0),
            })
        })
    };
    let got = OnlineSkip { op: find("op"), ed: find("ed") };
    (got != OnlineSkip::default()).then_some(got)
}

/// Ask AniSkip. `Err` for a network or server failure (nothing is cached then).
fn fetch(mal: i64, ep: i64, length: Option<f64>) -> Result<Option<OnlineSkip>, String> {
    let client = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(8))
        .user_agent("AnimeLibrary/2.0 (local library tool)")
        .build()
        .map_err(|e| e.to_string())?;
    let len = length.map(|l| format!("{l:.0}")).unwrap_or_else(|| "0".into());
    let url = format!("{API}/{mal}/{ep}?types[]=op&types[]=ed&episodeLength={len}");
    let resp = client.get(&url).send().map_err(|e| e.to_string())?;
    let status = resp.status();
    // 404: AniSkip knows no times for the episode, an answer like any other
    if status.as_u16() == 404 {
        return Ok(None);
    }
    if !status.is_success() {
        return Err(format!("AniSkip answered {status}"));
    }
    let body: Value = crate::artfinder::json_capped(resp)?;
    Ok(parse(&body))
}

impl Library {
    /// The AniSkip opening and ending of an episode, from the cache or (blocking, network) from
    /// AniSkip. `None`: no mapping, no known times, the online switch is off, or AniSkip is
    /// unreachable. The caller checks each against the file ([`opening_fits`], [`ending_fits`]).
    pub fn online_skip(&self, episode_id: i64) -> Option<OnlineSkip> {
        let enabled = self.db().get_setting_json(crate::online_titles::SETTING_KEY).and_then(|v| v.as_bool()).unwrap_or(true);
        if !enabled {
            return None;
        }
        let (mal, ep, length) = {
            let conn = self.db().conn().ok()?;
            let (title_id, season, number, end, kind, duration_ms): (i64, i64, f64, Option<f64>, Option<String>, Option<i64>) = conn
                .query_row(
                    "SELECT title_id, season, episode_number, episode_end, kind, duration_ms FROM episodes WHERE id = ?1",
                    [episode_id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)),
                )
                .ok()?;
            let oped = kind.as_deref() == Some("oped");
            if oped || season < 1 || number.fract() != 0.0 || end.is_some_and(|e| e > number) {
                return None;
            }
            let (season, number, _) = match crate::online_titles::season_shift_for(&conn, title_id) {
                Some(shift) => shift.apply(season, number, end, oped),
                None => (season, number, end),
            };
            let (mal, ep) = mal_episode(&conn, title_id, season, number as i64)?;
            if let Some(hit) = cached(&conn, mal, ep) {
                return hit;
            }
            (mal, ep, duration_ms.filter(|d| *d > 0).map(|d| d as f64 / 1000.0))
        };
        let got = fetch(mal, ep, length).ok()?;
        if let Ok(conn) = self.db().conn() {
            let (op, ed) = (got.and_then(|g| g.op), got.and_then(|g| g.ed));
            let _ = conn.execute(
                "INSERT OR REPLACE INTO online_skip(mal_id, episode, found, op_start, op_end, episode_length, ed_start, ed_end, ed_length, ed_asked, fetched_at)
                 VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, 1, ?10)",
                rusqlite::params![
                    mal,
                    ep,
                    got.is_some() as i64,
                    op.map(|w| w.start),
                    op.map(|w| w.end),
                    op.and_then(|w| w.timed_on),
                    ed.map(|w| w.start),
                    ed.map(|w| w.end),
                    ed.and_then(|w| w.timed_on),
                    now()
                ],
            );
        }
        got
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn the_opening_and_ending_are_read_from_an_answer() {
        let body = json!({"found": true, "results": [
            {"interval": {"startTime": 1417.1, "endTime": 1507.1}, "skipType": "ed", "episodeLength": 1510.1},
            {"interval": {"startTime": 3.2, "endTime": 93.2}, "skipType": "op", "episodeLength": 1559.9}
        ]});
        assert_eq!(
            parse(&body),
            Some(OnlineSkip {
                op: Some(SkipWindow { start: 3.2, end: 93.2, timed_on: Some(1559.9) }),
                ed: Some(SkipWindow { start: 1417.1, end: 1507.1, timed_on: Some(1510.1) }),
            })
        );
        // only an ending; a mixed ending (credits over the story) isn't one to skip
        let body = json!({"found": true, "results": [
            {"interval": {"startTime": 1325.4, "endTime": 1433.0}, "skipType": "mixed-ed", "episodeLength": 1434.0},
            {"interval": {"startTime": 1314.0, "endTime": 1422.0}, "skipType": "ed", "episodeLength": 1434.0}
        ]});
        assert_eq!(parse(&body), Some(OnlineSkip { op: None, ed: Some(SkipWindow { start: 1314.0, end: 1422.0, timed_on: Some(1434.0) }) }));
        let recap = json!({"found": true, "results": [{"interval": {"startTime": 1.0, "endTime": 2.0}, "skipType": "recap"}]});
        assert_eq!(parse(&recap), None);
        assert_eq!(parse(&json!({"found": false, "results": []})), None);
    }

    #[test]
    fn an_opening_must_fit_the_file() {
        let i = SkipWindow { start: 3.2, end: 93.2, timed_on: Some(1440.0) };
        assert!(opening_fits(&i, 1430.0));
        assert!(!opening_fits(&i, 1300.0), "timed on a different cut");
        assert!(opening_fits(&SkipWindow { timed_on: None, ..i }, 1300.0));
        assert!(!opening_fits(&SkipWindow { start: 700.0, end: 790.0, timed_on: None }, 1440.0), "too late for an opening");
        assert!(!opening_fits(&SkipWindow { start: 10.0, end: 20.0, timed_on: None }, 1440.0), "too short");
        assert!(!opening_fits(&i, 200.0), "a short clip");
    }

    #[test]
    fn an_ending_must_fit_the_file() {
        // a 90 s song ending 17 s before the file's end, timed on a cut 12 s shorter
        let e = SkipWindow { start: 1277.1, end: 1367.1, timed_on: Some(1372.0) };
        assert!(ending_fits(&e, 1384.5));
        assert!(ending_fits(&SkipWindow { timed_on: None, ..e }, 1384.5));
        assert!(!ending_fits(&e, 1420.0), "timed on a cut 48 s shorter: the song has likely moved");
        assert!(!ending_fits(&SkipWindow { start: 600.0, end: 690.0, timed_on: None }, 1440.0), "too early for an ending");
        assert!(!ending_fits(&SkipWindow { start: 1380.0, end: 1460.0, timed_on: None }, 1440.0), "runs past the file");
        assert!(!ending_fits(&SkipWindow { start: 1200.0, end: 1420.0, timed_on: None }, 1440.0), "too long for a song");
        // a second past the file's end is rounding
        assert!(ending_fits(&SkipWindow { start: 1350.0, end: 1440.6, timed_on: None }, 1440.0));
    }

    #[test]
    fn cached_answers_from_before_endings_are_asked_again() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE online_skip (mal_id INTEGER NOT NULL, episode INTEGER NOT NULL, found INTEGER NOT NULL,
               op_start REAL, op_end REAL, episode_length REAL, fetched_at INTEGER NOT NULL, PRIMARY KEY(mal_id, episode));",
        )
        .unwrap();
        conn.execute("INSERT INTO online_skip VALUES(1, 1, 1, 3.0, 93.0, 1440.0, ?1)", [now()]).unwrap();
        ensure_ending_columns(&conn);
        ensure_ending_columns(&conn);
        assert_eq!(cached(&conn, 1, 1), None, "an opening-only row is asked again");
        conn.execute(
            "INSERT OR REPLACE INTO online_skip(mal_id, episode, found, op_start, op_end, episode_length, ed_start, ed_end, ed_length, ed_asked, fetched_at)
             VALUES(1, 2, 1, NULL, NULL, NULL, 1300.0, 1390.0, NULL, 1, ?1), (1, 3, 0, NULL, NULL, NULL, NULL, NULL, NULL, 1, ?1)",
            [now()],
        )
        .unwrap();
        assert_eq!(cached(&conn, 1, 2), Some(Some(OnlineSkip { op: None, ed: Some(SkipWindow { start: 1300.0, end: 1390.0, timed_on: None }) })));
        assert_eq!(cached(&conn, 1, 3), Some(None), "a fresh miss");
    }

    #[test]
    fn an_episode_finds_its_mal_entry_through_the_season_mapping() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE titles(id INTEGER PRIMARY KEY, path_key TEXT);
             CREATE TABLE online_season_map(title_id INTEGER, title_path_key TEXT, season INTEGER, parts TEXT, count_parts TEXT);
             INSERT INTO titles VALUES(1, 'x:/a'), (2, 'x:/b');",
        )
        .unwrap();
        // titles mapping: season 2 numbered on from season 1 (13..24 are the entry's 1..12)
        conn.execute("INSERT INTO online_season_map VALUES(1, 'x:/a', 2, ?1, NULL)", [r#"[{"mal_id":900,"first":13,"last":24,"offset":12}]"#]).unwrap();
        // count mapping only: a split of two entries
        conn.execute(
            "INSERT INTO online_season_map VALUES(2, 'x:/b', 1, NULL, ?1)",
            [r#"[{"mal_id":700,"first":1,"last":12},{"mal_id":701,"first":13,"last":24}]"#],
        )
        .unwrap();
        // a stale row (the folder now belongs to another title) is ignored
        conn.execute("INSERT INTO online_season_map VALUES(2, 'x:/old', 3, ?1, NULL)", [r#"[{"mal_id":5,"first":1,"last":12,"offset":0}]"#]).unwrap();
        assert_eq!(mal_episode(&conn, 1, 2, 14), Some((900, 2)));
        assert_eq!(mal_episode(&conn, 1, 2, 30), None);
        assert_eq!(mal_episode(&conn, 2, 1, 5), Some((700, 5)));
        assert_eq!(mal_episode(&conn, 2, 1, 15), Some((701, 3)));
        assert_eq!(mal_episode(&conn, 2, 3, 1), None);
    }
}
