//! Filler and recap episodes.
//!
//! MyAnimeList marks some episodes of an entry `Filler` or `Recap` on its episode pages (the
//! same pages [`crate::online_titles`] reads names from when Kitsu has none). The episode
//! tracker leaves a missing episode that is filler or recap out of a season's missing ones (the
//! "N missing" badge, the Missing wall, the details page's "missing E9, E12–13"), and the details
//! page tags an owned one.
//!
//! The markers are stored per MAL entry and its own episode numbers (`online_episode_kinds`,
//! `online_kinds_state`), and placed on a title's local numbers through its count mapping when
//! read: the same parts, offsets and season shift the counts use, so a marker always lands on
//! the number the count compares against. Seasons without a count mapping have no markers.
//!
//! The background job (after posters, banners and episode titles) reads every counted entry
//! once; an airing one again as often as its names are looked at, an entry MyAnimeList lists no
//! episodes for after [`RETRY_SECS`]. A network error leaves what is stored as it was. Nothing
//! here rematches, renames or requeues a title.
//!
//! # Recuts
//!
//! A fan recut renumbers a show and names, in each file, the original episodes it covers:
//! `Starwell Courier - S02E05 [6,7].mkv`. When every regular file of a season ends with
//! such a list ([`recut_list`]: one to four digits a number, commas and ranges, right before the
//! extension; an 8-digit CRC never is one) and the lists climb from file to file (neighbours
//! may share the one original split between them: `[8-11]`, `[11,12]`), the season's owned
//! episodes, for counting only, are the union of the lists. The files keep their own numbers on
//! the page.

use crate::artfinder::ArtFinderError;
use crate::db::Db;
use crate::online_titles::{now_unix, CountEp, MetaSource, AIRING_RETRY_SECS, FAIL_LIMIT};
use crate::types::{Episode, EpisodeCount, SeasonMapping};
use once_cell::sync::Lazy;
use regex::Regex;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::Path;

pub const FILLER: &str = "filler";
pub const RECAP: &str = "recap";
/// An entry MyAnimeList listed no episodes for is asked again after this long.
pub const RETRY_SECS: i64 = 14 * 24 * 3600;

/// MAL id → the entry's episode → `filler` / `recap`.
pub(crate) type Marks = HashMap<i64, BTreeMap<i64, &'static str>>;

fn kind_of(s: &str) -> Option<&'static str> {
    match s {
        "filler" => Some(FILLER),
        "recap" => Some(RECAP),
        _ => None,
    }
}

fn read_marks(conn: &rusqlite::Connection, sql: &str, params: &[&dyn rusqlite::ToSql]) -> Marks {
    let mut out: Marks = HashMap::new();
    let Ok(mut stmt) = conn.prepare(sql) else { return out };
    let rows = stmt.query_map(params, |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?, r.get::<_, String>(2)?)));
    for (mal, ep, kind) in rows.into_iter().flatten().flatten() {
        if let Some(k) = kind_of(&kind) {
            out.entry(mal).or_default().insert(ep, k);
        }
    }
    out
}

/// Every stored marker (the Missing wall reads the whole library at once).
pub(crate) fn load_all(conn: &rusqlite::Connection) -> Marks {
    read_marks(conn, "SELECT mal_id, episode, kind FROM online_episode_kinds", &[])
}

/// The markers of a few entries.
pub(crate) fn load(conn: &rusqlite::Connection, ids: &[i64]) -> Marks {
    let mut out = Marks::new();
    for id in ids.iter().copied().collect::<BTreeSet<_>>() {
        out.extend(read_marks(conn, "SELECT mal_id, episode, kind FROM online_episode_kinds WHERE mal_id = ?1", &[&id]));
    }
    out
}

/// The MAL ids a count's parts (`online_season_map.count_parts`) name.
pub(crate) fn part_mal_ids(parts: &Value) -> Vec<i64> {
    parts.as_array().map(|a| a.iter().filter_map(|p| p["mal_id"].as_i64()).collect()).unwrap_or_default()
}

/// The parts of a whole-title (absolute) count: the one entry, numbered straight through.
pub(crate) fn absolute_parts(mal_id: Option<i64>, last: i64) -> Value {
    match mal_id {
        Some(m) => json!([{ "mal_id": m, "first": 1, "last": last }]),
        None => Value::Null,
    }
}

/// The markers on a count's local numbers. Each part covers local `first..=last`, which is its
/// entry's `entry_first…` (1 unless the season holds a stretch of the entry); a part whose files
/// each join several episodes (`bundle`) has no one-to-one numbers and gets none.
pub(crate) fn local_kinds(parts: &Value, marks: &Marks) -> BTreeMap<i64, String> {
    let mut out = BTreeMap::new();
    for p in parts.as_array().into_iter().flatten() {
        let (Some(mal), Some(first), Some(last)) = (p["mal_id"].as_i64(), p["first"].as_i64(), p["last"].as_i64()) else { continue };
        if p["bundle"].as_i64().is_some_and(|b| b > 1) || last < first {
            continue;
        }
        let Some(m) = marks.get(&mal) else { continue };
        let entry_first = p["entry_first"].as_i64().unwrap_or(1);
        for (&ep, &kind) in m.range(entry_first..=entry_first + (last - first)) {
            out.insert(first + ep - entry_first, kind.to_string());
        }
    }
    out
}

// ------------------------------------------------------------------------------- recuts --

/// The original episodes a recut file names at the end of its name, `… [6,7].mkv`,
/// `… [11-13].mkv`, `… [5].mkv`:ascending, without repeats. `None` for anything else,
/// an 8-digit CRC (`[34979618]`) among them.
pub(crate) fn recut_list(file: &str) -> Option<Vec<i64>> {
    static LIST: Lazy<Regex> = Lazy::new(|| Regex::new(r"\[\s*(\d{1,4}(?:\s*[-,]\s*\d{1,4})*)\s*\]\.[A-Za-z0-9]{2,4}$").unwrap());
    let inner = LIST.captures(file.trim())?.get(1)?.as_str();
    let mut out = BTreeSet::new();
    for item in inner.split(',') {
        let mut ends = item.split('-').map(|x| x.trim().parse::<i64>());
        let lo = ends.next()?.ok()?;
        let hi = match ends.next() {
            Some(h) => h.ok()?,
            None => lo,
        };
        // "1-2-3", "0", "9-4" or a run past a season's worth: not a list
        if ends.next().is_some() || lo < 1 || hi < lo || hi - lo > 50 {
            return None;
        }
        out.extend(lo..=hi);
    }
    Some(out.into_iter().collect())
}

/// A season's owned original episodes when it is a recut (see the module docs): at least two
/// regular files on disk, every one naming its originals, the lists climbing file by file (a
/// file may start on the episode its neighbour ends with, one original split between the two,
/// but brings at least one more). `None` for any other season.
pub(crate) fn recut_owned<'a>(season: impl Iterator<Item = &'a CountEp>) -> Option<BTreeSet<i64>> {
    let mut files: Vec<&CountEp> = season.filter(|e| e.live && e.regular).collect();
    if files.len() < 2 {
        return None;
    }
    files.sort_by(|a, b| a.number.total_cmp(&b.number));
    let mut out = BTreeSet::new();
    let mut last = 0;
    for e in files {
        let list = e.originals.as_deref()?;
        let (&lo, &hi) = (list.first()?, list.last()?);
        if lo < last || hi <= last {
            return None;
        }
        last = hi;
        out.extend(list.iter().copied());
    }
    Some(out)
}

// ---------------------------------------------------------------------------------- tags --

/// Tag each owned regular episode that MyAnimeList calls filler or recap
/// ([`Episode::episode_type`]): see [`kinds_of`]. `counted` are `episodes` as the tracker sees
/// them, in the same order.
pub(crate) fn tag(episodes: &mut [Episode], mappings: &[SeasonMapping], whole: Option<&EpisodeCount>, counted: &[CountEp]) {
    let seasons: Vec<(i64, &EpisodeCount)> = mappings.iter().filter_map(|m| m.count.as_ref().map(|c| (m.season, c))).collect();
    for (e, kind) in episodes.iter_mut().zip(kinds_of(&seasons, whole, counted)) {
        e.episode_type = kind;
    }
}

/// The filler / recap kind of each of `counted` (a title's rows, as its details page places
/// them), through its season's count (`seasons`: the counted ones) else the whole-title one. A
/// file holding several episodes (or, in a recut, several originals) has a kind only when all of
/// them are the same kind. The show page's tags ([`tag`]) and the episodes playback skips
/// ([`crate::library::filler_and_recap`]) both come from here.
pub(crate) fn kinds_of(seasons: &[(i64, &EpisodeCount)], whole: Option<&EpisodeCount>, counted: &[CountEp]) -> Vec<Option<String>> {
    let mut out = vec![None; counted.len()];
    let has_marks = seasons.iter().map(|(_, c)| *c).chain(whole).any(|c| !c.kinds.is_empty());
    if !has_marks {
        return out;
    }
    let season_set: BTreeSet<i64> = counted.iter().map(|e| e.season).collect();
    let recut: HashSet<i64> = season_set.into_iter().filter(|&s| recut_owned(counted.iter().filter(|e| e.season == s)).is_some()).collect();
    for (e, c) in out.iter_mut().zip(counted) {
        if !c.live || !c.regular {
            continue;
        }
        let count = seasons.iter().find(|(s, _)| *s == c.season).map(|(_, k)| *k).or(whole.filter(|_| c.season >= 1));
        let Some(count) = count.filter(|k| !k.kinds.is_empty()) else { continue };
        let numbers: Vec<i64> = if recut.contains(&c.season) {
            c.originals.clone().unwrap_or_default()
        } else {
            let Some(n) = crate::online_titles::whole(c.number) else { continue };
            match c.end.and_then(crate::online_titles::whole) {
                Some(x) if x > n && x - n < 10 => (n..=x).collect(),
                _ => vec![n],
            }
        };
        let mut kinds = numbers.iter().map(|n| count.kinds.get(n));
        let first = kinds.next().flatten();
        if first.is_some() && kinds.all(|k| k == first) {
            *e = first.cloned();
        }
    }
    out
}

// ---------------------------------------------------------------------------- the job --

/// One MAL entry the job wants markers for.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Want {
    pub mal_id: i64,
    /// Some season counted against it airs.
    pub airing: bool,
    /// The titles counted against it (told when its markers change).
    pub titles: Vec<i64>,
}

/// Every entry a title is counted against (its seasons' count parts, an absolute title's entry),
/// those of recently watched titles first.
fn wanted(conn: &rusqlite::Connection) -> Result<Vec<Want>, String> {
    let guard = "JOIN titles t ON t.id = s.title_id AND t.path_key = s.title_path_key";
    let played = "(SELECT MAX(last_played_at) FROM episodes e WHERE e.title_id = s.title_id)";
    let sql = format!(
        "SELECT s.title_id, s.count_parts, {played} FROM online_season_map s {guard}
         WHERE s.count_kind IN ('sequel', 'split') AND s.count_parts IS NOT NULL
         UNION ALL
         SELECT s.title_id, json_array(json_object('mal_id', s.count_mal_id,
                    'status', CASE WHEN s.count_airing = 1 THEN 'RELEASING' ELSE 'FINISHED' END)), {played}
         FROM online_title_state s {guard}
         WHERE s.count_kind = 'absolute' AND s.count_mal_id IS NOT NULL
         ORDER BY 3 DESC NULLS LAST, 1"
    );
    let mut stmt = conn.prepare(&sql).map_err(|e| e.to_string())?;
    let rows = stmt
        .query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))
        .map_err(|e| e.to_string())?;
    let mut out: Vec<Want> = Vec::new();
    let mut at: HashMap<i64, usize> = HashMap::new();
    for (title, parts) in rows.flatten() {
        let Ok(parts) = serde_json::from_str::<Value>(&parts) else { continue };
        for p in parts.as_array().into_iter().flatten() {
            let Some(mal) = p["mal_id"].as_i64() else { continue };
            let airing = p["status"].as_str() == Some("RELEASING");
            let i = *at.entry(mal).or_insert_with(|| {
                out.push(Want { mal_id: mal, airing: false, titles: Vec::new() });
                out.len() - 1
            });
            out[i].airing |= airing;
            if !out[i].titles.contains(&title) {
                out[i].titles.push(title);
            }
        }
    }
    Ok(out)
}

/// The next entry due for a look (none in `skip`) and how many are due.
pub(crate) fn next_due(conn: &rusqlite::Connection, now: i64, skip: &HashSet<i64>) -> Result<(Option<Want>, i64), String> {
    let mut state: HashMap<i64, (i64, bool, i64)> = HashMap::new();
    {
        let mut stmt = conn.prepare("SELECT mal_id, listed, airing, fetched_at FROM online_kinds_state").map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map([], |r| Ok((r.get::<_, i64>(0)?, (r.get::<_, i64>(1)?, r.get::<_, i64>(2)? != 0, r.get::<_, i64>(3)?))))
            .map_err(|e| e.to_string())?;
        state.extend(rows.flatten());
    }
    let due: Vec<Want> = wanted(conn)?
        .into_iter()
        .filter(|w| !skip.contains(&w.mal_id))
        .filter(|w| match state.get(&w.mal_id) {
            None => true,
            Some(&(listed, was_airing, at)) => {
                if listed == 0 {
                    now - at >= RETRY_SECS
                } else {
                    (was_airing || w.airing) && now - at >= AIRING_RETRY_SECS
                }
            }
        })
        .collect();
    let n = due.len() as i64;
    Ok((due.into_iter().next(), n))
}

/// Read one entry's markers and store them. `Ok(true)` when they changed; `Err(Ok(net))` for a
/// network error (nothing stored), `Err(Err(db))` for a storage one. An entry MyAnimeList lists
/// no episodes for keeps the markers it had.
pub(crate) fn fetch_one(db: &Db, src: &dyn MetaSource, want: &Want) -> Result<bool, Result<ArtFinderError, String>> {
    let list = src.mal_episodes(want.mal_id).map_err(Ok)?;
    let mut conn = db.conn().map_err(Err)?;
    let tx = conn.transaction().map_err(|e| Err(e.to_string()))?;
    let e = |e: rusqlite::Error| Err(e.to_string());
    let before = read_marks(&tx, "SELECT mal_id, episode, kind FROM online_episode_kinds WHERE mal_id = ?1", &[&want.mal_id]).remove(&want.mal_id).unwrap_or_default();
    let (listed, after) = match &list {
        Some(eps) => {
            let after: BTreeMap<i64, &'static str> = eps.iter().filter_map(|x| Some((x.number, x.kind?))).collect();
            tx.execute("DELETE FROM online_episode_kinds WHERE mal_id = ?1", [want.mal_id]).map_err(e)?;
            for (ep, kind) in &after {
                tx.execute("INSERT INTO online_episode_kinds(mal_id, episode, kind) VALUES(?1, ?2, ?3)", rusqlite::params![want.mal_id, ep, kind])
                    .map_err(e)?;
            }
            (eps.len() as i64, after)
        }
        None => (0, before.clone()),
    };
    tx.execute(
        "INSERT OR REPLACE INTO online_kinds_state(mal_id, listed, marked, airing, fetched_at) VALUES(?1, ?2, ?3, ?4, ?5)",
        rusqlite::params![want.mal_id, listed, after.len() as i64, want.airing as i64, now_unix()],
    )
    .map_err(e)?;
    tx.commit().map_err(|e| Err(e.to_string()))?;
    Ok(before != after)
}

/// What [`run_pass`] did.
#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct KindsRun {
    pub looked_at: usize,
    pub changed: usize,
    pub network_errors: usize,
    pub still_due: i64,
}

/// Read the markers of every due entry of the library in `data_dir` without opening a
/// [`crate::Library`] (no scanner, watcher, thumbnails, and no episode-title sweep or requeue):
/// the background job's work, driven directly, with its pacing (MyAnimeList's gap), failure
/// limit and circuit breaker. `max` bounds the run. Refuses protected directories and honours
/// the online switches. Blocking, network I/O.
pub fn run_pass(
    data_dir: &Path,
    max: usize,
    cancel: std::sync::Arc<std::sync::atomic::AtomicBool>,
    mut progress: impl FnMut(&str),
) -> crate::Result<KindsRun> {
    use std::sync::atomic::Ordering;
    if crate::is_protected_path(data_dir) {
        return Err(crate::Error::Protected(format!("{} belongs to another app", data_dir.display())));
    }
    let db = Db::new(data_dir.join("library.db"))?;
    if !db.get_setting_bool("art_fetch_enabled", true) || !db.get_setting_bool(crate::online_titles::SETTING_KEY, true) {
        return Err(crate::Error::Invalid("online art or episode titles are switched off".into()));
    }
    let finder = crate::artfinder::ArtFinder::new(data_dir.join("thumbs")).with_cancel(cancel.clone());
    let mut run = KindsRun::default();
    let mut skip: HashSet<i64> = HashSet::new();
    let mut failures: HashMap<i64, u32> = HashMap::new();
    let mut errors_in_row = 0;
    while run.looked_at < max && !cancel.load(Ordering::SeqCst) {
        let (next, due) = next_due(&db.conn()?, now_unix(), &skip)?;
        run.still_due = due;
        let Some(want) = next else { break };
        match fetch_one(&db, &finder, &want) {
            Ok(changed) => {
                errors_in_row = 0;
                run.looked_at += 1;
                run.changed += changed as usize;
                let marked: i64 = db
                    .conn()?
                    .query_row("SELECT marked FROM online_kinds_state WHERE mal_id = ?1", [want.mal_id], |r| r.get(0))
                    .unwrap_or(0);
                progress(&format!("MAL {} (titles {:?}): {marked} marked{}", want.mal_id, want.titles, if changed { ", changed" } else { "" }));
            }
            Err(Ok(e)) => {
                run.network_errors += 1;
                errors_in_row += 1;
                progress(&format!("MAL {}: network error {}", want.mal_id, e.0));
                let n = failures.entry(want.mal_id).or_insert(0);
                *n += 1;
                if *n >= FAIL_LIMIT {
                    skip.insert(want.mal_id);
                }
                if errors_in_row >= 3 {
                    errors_in_row = 0;
                    let end = std::time::Instant::now() + std::time::Duration::from_secs(120);
                    while std::time::Instant::now() < end && !cancel.load(Ordering::SeqCst) {
                        std::thread::sleep(std::time::Duration::from_millis(200));
                    }
                }
            }
            Err(Err(e)) => return Err(crate::Error::Storage(e)),
        }
    }
    Ok(run)
}
