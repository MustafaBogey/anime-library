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

/// The MAL entry and episode number AniSkip is asked about for an episode's file: the first of
/// the entry's episodes the file holds (a joined edition's file holds several shorts, a recut's
/// names its originals). `None` for OP/ED, specials, `13.5` and files holding two episodes.
pub(crate) fn aniskip_episode(conn: &Connection, episode_id: i64) -> Option<(i64, i64)> {
    let (title_id, season, number, end, kind): (i64, i64, f64, Option<f64>, Option<String>) = conn
        .query_row(
            "SELECT title_id, season, episode_number, episode_end, kind FROM episodes WHERE id = ?1",
            [episode_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .ok()?;
    let oped = kind.as_deref() == Some("oped");
    if oped || season < 1 || number.fract() != 0.0 || end.is_some_and(|e| e > number) {
        return None;
    }
    let (shown, n, _) = match crate::online_titles::season_shift_for(conn, title_id) {
        Some(shift) => shift.apply(season, number, end, oped),
        None => (season, number, end),
    };
    // a recut is counted by its originals: the file is the first one it names
    if shown == season {
        if let Some(first) = recut_first(conn, title_id, season, episode_id) {
            return mal_episode(conn, title_id, season, first, false);
        }
    }
    mal_episode(conn, title_id, shown, n as i64, true)
}

/// The first original episode an episode's file names, when its season is a recut (see
/// [`crate::episode_kinds::recut_owned`]).
fn recut_first(conn: &Connection, title_id: i64, season: i64, episode_id: i64) -> Option<i64> {
    let mut stmt = conn
        .prepare("SELECT id, episode_number, episode_end, missing, kind, file_path FROM episodes WHERE title_id = ?1 AND season = ?2")
        .ok()?;
    let rows: Vec<(i64, crate::online_titles::CountEp)> = stmt
        .query_map(rusqlite::params![title_id, season], |r| {
            let ep = crate::online_titles::CountEp::new(season, r.get(1)?, r.get(2)?, r.get::<_, i64>(3)? != 0, r.get::<_, Option<String>>(4)?.as_deref())
                .with_file(&r.get::<_, String>(5)?);
            Ok((r.get(0)?, ep))
        })
        .ok()?
        .flatten()
        .collect();
    crate::episode_kinds::recut_owned(rows.iter().map(|(_, e)| e))?;
    rows.iter().find(|(id, _)| *id == episode_id)?.1.originals.as_ref()?.first().copied()
}

/// The MAL entry and its episode number for a title's (shown) season and number: through the
/// titles mapping first (when `titles`), then the count mapping. A part that joins episodes
/// (`bundle` to a file) gives its file's first; a count share of an entry starts at `entry_first`.
pub(crate) fn mal_episode(conn: &Connection, title_id: i64, season: i64, number: i64, titles: bool) -> Option<(i64, i64)> {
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
            // the file's place in the part (from 1), then the entry's episode it starts with
            let k = if titles { number - p["offset"].as_i64()? } else { number - first + 1 };
            let bundle = p["bundle"].as_i64().unwrap_or(1).max(1);
            let start = if titles { 1 } else { p["entry_first"].as_i64().unwrap_or(1).max(1) };
            (k >= 1).then_some((mal, start + (k - 1) * bundle))
        })
    };
    let by_titles = if titles { find(parts, true) } else { None };
    by_titles.or_else(|| find(count_parts, false))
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
            let (mal, ep) = aniskip_episode(&conn, episode_id)?;
            if let Some(hit) = cached(&conn, mal, ep) {
                return hit;
            }
            let duration_ms: Option<i64> = conn.query_row("SELECT duration_ms FROM episodes WHERE id = ?1", [episode_id], |r| r.get(0)).ok()?;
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
            {"interval": {"startTime": 1361.4, "endTime": 1451.4}, "skipType": "ed", "episodeLength": 1455.0},
            {"interval": {"startTime": 5.6, "endTime": 95.6}, "skipType": "op", "episodeLength": 1462.3}
        ]});
        assert_eq!(
            parse(&body),
            Some(OnlineSkip {
                op: Some(SkipWindow { start: 5.6, end: 95.6, timed_on: Some(1462.3) }),
                ed: Some(SkipWindow { start: 1361.4, end: 1451.4, timed_on: Some(1455.0) }),
            })
        );
        // only an ending; a mixed ending (credits over the story) isn't one to skip
        let body = json!({"found": true, "results": [
            {"interval": {"startTime": 1288.7, "endTime": 1396.0}, "skipType": "mixed-ed", "episodeLength": 1401.0},
            {"interval": {"startTime": 1279.0, "endTime": 1387.0}, "skipType": "ed", "episodeLength": 1401.0}
        ]});
        assert_eq!(parse(&body), Some(OnlineSkip { op: None, ed: Some(SkipWindow { start: 1279.0, end: 1387.0, timed_on: Some(1401.0) }) }));
        let recap = json!({"found": true, "results": [{"interval": {"startTime": 1.0, "endTime": 2.0}, "skipType": "recap"}]});
        assert_eq!(parse(&recap), None);
        assert_eq!(parse(&json!({"found": false, "results": []})), None);
    }

    #[test]
    fn an_opening_must_fit_the_file() {
        let i = SkipWindow { start: 6.5, end: 96.5, timed_on: Some(1420.0) };
        assert!(opening_fits(&i, 1415.0));
        assert!(!opening_fits(&i, 1290.0), "timed on a different cut");
        assert!(opening_fits(&SkipWindow { timed_on: None, ..i }, 1290.0));
        assert!(!opening_fits(&SkipWindow { start: 700.0, end: 790.0, timed_on: None }, 1440.0), "too late for an opening");
        assert!(!opening_fits(&SkipWindow { start: 10.0, end: 20.0, timed_on: None }, 1440.0), "too short");
        assert!(!opening_fits(&i, 200.0), "a short clip");
    }

    #[test]
    fn an_ending_must_fit_the_file() {
        // a 90 s song ending 29 s before the file's end, timed on a cut 13 s shorter
        let e = SkipWindow { start: 1262.0, end: 1352.0, timed_on: Some(1368.0) };
        assert!(ending_fits(&e, 1381.0));
        assert!(ending_fits(&SkipWindow { timed_on: None, ..e }, 1381.0));
        assert!(!ending_fits(&e, 1420.0), "timed on a cut 52 s shorter: the song has likely moved");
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
        // titles mapping: season 2 numbered on from season 1 (11..20 are the entry's 1..10)
        conn.execute("INSERT INTO online_season_map VALUES(1, 'x:/a', 2, ?1, NULL)", [r#"[{"mal_id":2350,"first":11,"last":20,"offset":10}]"#]).unwrap();
        // count mapping only: a split of two entries
        conn.execute(
            "INSERT INTO online_season_map VALUES(2, 'x:/b', 1, NULL, ?1)",
            [r#"[{"mal_id":2210,"first":1,"last":10},{"mal_id":2211,"first":11,"last":20}]"#],
        )
        .unwrap();
        // a stale row (the folder now belongs to another title) is ignored
        conn.execute("INSERT INTO online_season_map VALUES(2, 'x:/old', 3, ?1, NULL)", [r#"[{"mal_id":5,"first":1,"last":12,"offset":0}]"#]).unwrap();
        assert_eq!(mal_episode(&conn, 1, 2, 12, true), Some((2350, 2)));
        assert_eq!(mal_episode(&conn, 1, 2, 26, true), None);
        assert_eq!(mal_episode(&conn, 2, 1, 5, true), Some((2210, 5)));
        assert_eq!(mal_episode(&conn, 2, 1, 13, true), Some((2211, 3)));
        assert_eq!(mal_episode(&conn, 2, 3, 1, true), None);
    }
}
