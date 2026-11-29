//! Opening times from AniSkip (<https://aniskip.com>), for files without chapters: the player's
//! "Skip intro" falls back to them.
//!
//! An episode is looked up by its MyAnimeList id and its number within that entry, both from the
//! title's season mapping (`online_season_map`: the titles mapping's parts, else the count
//! mapping's). Answers are cached per (MAL id, episode) in `online_skip`, misses too, so an
//! episode is asked about at most once a month (a miss: every three days). The player decides
//! whether a window fits the file ([`fits`]); nothing here is trusted blindly.

use crate::library::Library;
use rusqlite::Connection;
use serde_json::Value;
use std::time::Duration;

const API: &str = "https://api.aniskip.com/v2/skip-times";
const FOUND_FRESH_SECS: i64 = 30 * 24 * 3600;
const MISS_FRESH_SECS: i64 = 3 * 24 * 3600;

/// An opening from AniSkip: seconds into the episode, and the length of the episode it was
/// timed on (`None`: not given).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct OnlineIntro {
    pub start: f64,
    pub end: f64,
    pub timed_on: Option<f64>,
}

/// Whether an AniSkip opening can be used on a file `duration` seconds long: the same rules as
/// a chapter opening (20–150 s, starting before 40 % of the episode), and timed on an episode
/// within a minute of this file's length.
pub fn fits(i: &OnlineIntro, duration: f64) -> bool {
    let len = i.end - i.start;
    duration >= 300.0
        && i.start >= 0.0
        && i.start < duration * 0.4
        && (20.0..=150.0).contains(&len)
        && i.end <= duration
        && i.timed_on.is_none_or(|t| t <= 0.0 || (t - duration).abs() <= 60.0)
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

/// The cached answer, if still fresh: `Some(None)` is a fresh miss.
fn cached(conn: &Connection, mal: i64, ep: i64) -> Option<Option<OnlineIntro>> {
    let (found, start, end, timed_on, at): (i64, Option<f64>, Option<f64>, Option<f64>, i64) = conn
        .query_row(
            "SELECT found, op_start, op_end, episode_length, fetched_at FROM online_skip WHERE mal_id = ?1 AND episode = ?2",
            rusqlite::params![mal, ep],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .ok()?;
    let fresh = now() - at < if found != 0 { FOUND_FRESH_SECS } else { MISS_FRESH_SECS };
    if !fresh {
        return None;
    }
    Some(match (found, start, end) {
        (1, Some(start), Some(end)) => Some(OnlineIntro { start, end, timed_on }),
        _ => None,
    })
}

/// The opening in an AniSkip answer (`results[]` with `skipType` "op").
pub(crate) fn parse(body: &Value) -> Option<OnlineIntro> {
    if !body["found"].as_bool().unwrap_or(false) {
        return None;
    }
    body["results"].as_array()?.iter().find_map(|r| {
        if r["skipType"].as_str() != Some("op") {
            return None;
        }
        Some(OnlineIntro {
            start: r["interval"]["startTime"].as_f64()?,
            end: r["interval"]["endTime"].as_f64()?,
            timed_on: r["episodeLength"].as_f64().filter(|l| *l > 0.0),
        })
    })
}

/// Ask AniSkip. `Err` for a network or server failure (nothing is cached then).
fn fetch(mal: i64, ep: i64, length: Option<f64>) -> Result<Option<OnlineIntro>, String> {
    let client = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(8))
        .user_agent("AnimeLibrary/2.0 (local library tool)")
        .build()
        .map_err(|e| e.to_string())?;
    let len = length.map(|l| format!("{l:.0}")).unwrap_or_else(|| "0".into());
    let url = format!("{API}/{mal}/{ep}?types[]=op&episodeLength={len}");
    let resp = client.get(&url).send().map_err(|e| e.to_string())?;
    let status = resp.status();
    // 404: AniSkip knows no times for the episode, an answer like any other
    if status.as_u16() == 404 {
        return Ok(None);
    }
    if !status.is_success() {
        return Err(format!("AniSkip answered {status}"));
    }
    let body: Value = resp.json().map_err(|e| e.to_string())?;
    Ok(parse(&body))
}

impl Library {
    /// The AniSkip opening of an episode, from the cache or (blocking, network) from AniSkip.
    /// `None`: no mapping, no known times, the online switch is off, or AniSkip is unreachable.
    /// The caller checks it against the file ([`fits`]).
    pub fn online_intro(&self, episode_id: i64) -> Option<OnlineIntro> {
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
            let _ = conn.execute(
                "INSERT OR REPLACE INTO online_skip(mal_id, episode, found, op_start, op_end, episode_length, fetched_at)
                 VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                rusqlite::params![mal, ep, got.is_some() as i64, got.map(|g| g.start), got.map(|g| g.end), got.and_then(|g| g.timed_on), now()],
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
    fn the_opening_is_read_from_an_answer() {
        let body = json!({"found": true, "results": [
            {"interval": {"startTime": 1417.1, "endTime": 1507.1}, "skipType": "ed", "episodeLength": 1510.1},
            {"interval": {"startTime": 3.2, "endTime": 93.2}, "skipType": "op", "episodeLength": 1559.9}
        ]});
        assert_eq!(parse(&body), Some(OnlineIntro { start: 3.2, end: 93.2, timed_on: Some(1559.9) }));
        assert_eq!(parse(&json!({"found": false, "results": []})), None);
    }

    #[test]
    fn an_opening_must_fit_the_file() {
        let i = OnlineIntro { start: 3.2, end: 93.2, timed_on: Some(1440.0) };
        assert!(fits(&i, 1430.0));
        assert!(!fits(&i, 1300.0), "timed on a different cut");
        assert!(fits(&OnlineIntro { timed_on: None, ..i }, 1300.0));
        assert!(!fits(&OnlineIntro { start: 700.0, end: 790.0, timed_on: None }, 1440.0), "too late for an opening");
        assert!(!fits(&OnlineIntro { start: 10.0, end: 20.0, timed_on: None }, 1440.0), "too short");
        assert!(!fits(&i, 200.0), "a short clip");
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
