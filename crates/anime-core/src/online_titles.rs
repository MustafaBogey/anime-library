//! Online episode titles and season mappings.
//!
//! Many release file names carry no episode title (`[Tinsel] Quillbarrow - S01E04.mkv`), so
//! [`crate::display_title`] falls back to `Episode 1`. This job maps each local season to an
//! AniList entry and takes the episode titles from Kitsu's episode list for that entry. A title
//! from the file name always wins: the online one only replaces a fallback, and OP/ED rows are
//! never titled.
//!
//! # Matching (strict: a wrong title is worse than `Episode 1`)
//!
//! The title's AniList match is the one its poster came from (`art_choice`, as for banners);
//! titles whose poster isn't AniList's are not mapped. An entry the user pinned ("Fix this show",
//! `titles.anilist_pin`) is the match instead, whatever the poster or the name. A match the files
//! plainly contradict (two-hour films against a three-minute short, a folder of OVAs against a
//! TV series) is no match: the search's other results are tried, then none (no synopsis is
//! better than another show's). Seasons are then mapped one of two ways:
//!
//! - **Absolute numbering** (Tolvane Circuit: one 412-episode entry, folders `Season 2 - Harbour Run`
//!   numbered 27–48): two or more regular seasons, of three or more numbered files each, whose
//!   numbers climb from season to season
//!   without overlapping, all within the entry's count. A stray number far from its season
//!   (a parser slip) is left out rather than letting it spoil the season; more than a few
//!   (5 %, at least 2) and the title is not treated as absolute.
//! - **Sequel chain** (separate AniList entries joined by `SEQUEL`): season 1 is the match,
//!   each later season the next series-format (`TV`, `TV_SHORT`, `ONA`) sequel, looking past
//!   one movie or OVA in between (Pellridge → a movie → Pellridge Returns). A season maps only when
//!   its whole-numbered files are exactly `1…n` (or carry on from the previous season's last
//!   number) and `n` is the entry's official episode count, or the sum of two consecutive
//!   entries (a split cour: one season AniList lists as two halves). While an entry airs, `n` may
//!   instead equal the episodes aired so far. Also: a number in twelve missing inside an extent
//!   that is exactly the entry's; a season a number short of its entry's end when the next
//!   season is the entry after; consecutive seasons that add up to one entry (each its stretch
//!   of it); an edition joining short episodes into full-length files (by running time); the
//!   entry plus the OVA / special AniList files straight after it; a movie / OVA the chain looks
//!   past, when the season's folder names it or it is next in line beside one; an OVA related
//!   to entries numbered straight through, placed between them by its year (else extras stay
//!   past the end). Ambiguous sequels, a missing season, gaps or a count mismatch refuse
//!   that season, and every later one unless it names an entry within reach and holds exactly
//!   its episodes (otherwise their alignment is unknown).
//! - **Specials** (season 0) only when it holds at least two files numbered `1…n`, exactly one
//!   related OVA / special / ONA entry has `n` episodes, and file-name titles confirm it.
//!
//! Every mapping is then checked against what Kitsu lists: Kitsu's count must agree with
//! AniList's, and where the season's files already carry titles, those must agree with Kitsu's
//! at the same numbers. Titles that line up better one or two episodes off, or mostly
//! disagree, refuse the season. Two entries whose Kitsu lists repeat each other's titles, word
//! for word or (by number) in other words (a Kitsu data error: a remake listed with its original's titles),
//! take MyAnimeList's lists instead, else give no titles. A season of two entries that Kitsu
//! lists as one is named from that list. Each decision is stored (`online_season_map`, with the
//! reason) and logged to `episode-titles.log` in the data folder.
//!
//! Titles are English (`en_us` / `en`), else romaji (`en_jp`), else none; placeholders
//! (`Episode 3`, `TBA`) are skipped.

use crate::artfinder::{ArtFinder, ArtFinderError, MediaInfo, MediaRelation, ProviderEpisode, ProviderList};
use crate::db::Db;
use once_cell::sync::Lazy;
use regex::Regex;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::Path;

/// The setting that turns the job on (default on; online art must be on too).
pub const SETTING_KEY: &str = "episode_titles_enabled";
/// Where titles come from, as `online_episode_titles.source` records it.
pub const SOURCE: &str = "kitsu";
/// A title with anything unmapped or untitled is looked at again after this long.
pub const RETRY_SECS: i64 = 14 * 24 * 3600;
/// An airing title is looked at again after this long (new episodes, new titles).
pub const AIRING_RETRY_SECS: i64 = 3 * 24 * 3600;
// a franchise may put three films between two of its TV seasons
const MAX_SEQUEL_HOPS: usize = 5;
const LOG_FILE: &str = "episode-titles.log";
const LOG_MAX_BYTES: u64 = 2 * 1024 * 1024;

/// What the job needs from the network (a seam for tests).
pub(crate) trait MetaSource {
    fn anilist_match(&self, name: &str, choice: i64) -> Result<Option<i64>, ArtFinderError>;
    fn media(&self, id: i64) -> Result<Option<MediaInfo>, ArtFinderError>;
    fn kitsu_episodes(&self, anilist_id: i64, mal_id: Option<i64>) -> Result<Option<ProviderList>, ArtFinderError>;
    /// The entries AniList's search finds for a name, in its order (only asked when the top hit
    /// can't be the show).
    fn search_entries(&self, _name: &str) -> Result<Vec<crate::types::MatchCandidate>, ArtFinderError> {
        Ok(Vec::new())
    }
    /// The AniList id of Kitsu's entry for a name, with Kitsu's title for it (only asked when
    /// AniList's search doesn't do).
    fn kitsu_anilist(&self, _name: &str) -> Result<Option<(i64, String)>, ArtFinderError> {
        Ok(None)
    }
    /// MyAnimeList's episode names for an entry (asked when Kitsu's list has none).
    fn mal_episodes(&self, _mal_id: i64) -> Result<Option<Vec<ProviderEpisode>>, ArtFinderError> {
        Ok(None)
    }
}

impl MetaSource for ArtFinder {
    fn anilist_match(&self, name: &str, choice: i64) -> Result<Option<i64>, ArtFinderError> {
        ArtFinder::anilist_match(self, name, choice)
    }
    fn media(&self, id: i64) -> Result<Option<MediaInfo>, ArtFinderError> {
        ArtFinder::media(self, id)
    }
    fn kitsu_episodes(&self, anilist_id: i64, mal_id: Option<i64>) -> Result<Option<ProviderList>, ArtFinderError> {
        ArtFinder::kitsu_episodes(self, anilist_id, mal_id)
    }
    fn search_entries(&self, name: &str) -> Result<Vec<crate::types::MatchCandidate>, ArtFinderError> {
        ArtFinder::search_entries(self, &crate::artfinder::searchable_name(name))
    }
    fn kitsu_anilist(&self, name: &str) -> Result<Option<(i64, String)>, ArtFinderError> {
        ArtFinder::kitsu_anilist_id(self, name)
    }
    fn mal_episodes(&self, mal_id: i64) -> Result<Option<Vec<ProviderEpisode>>, ArtFinderError> {
        ArtFinder::mal_episodes(self, mal_id)
    }
}

// ------------------------------------------------------------------------- local episodes --

/// One local episode as matching sees it.
#[derive(Debug, Clone)]
pub(crate) struct LocalEp {
    pub season: i64,
    pub number: f64,
    pub end: Option<f64>,
    pub oped: bool,
    /// The title its file name carries ([`crate::clean_title`]).
    pub file_title: Option<String>,
    /// The file's running time, when known.
    pub minutes: Option<f64>,
    /// Its path, lower-case (folder and file names say which arc a season is).
    pub path: String,
}

impl LocalEp {
    /// The whole number of a single-episode file (no range, no `13.5`, no `0`).
    fn single(&self) -> Option<i64> {
        let n = whole(self.number)?;
        match self.end.and_then(whole) {
            Some(e) if e > n => None,
            _ => Some(n),
        }
    }
}

pub(crate) fn whole(n: f64) -> Option<i64> {
    (n.fract() == 0.0 && (1.0..1.0e6).contains(&n)).then_some(n as i64)
}

/// The whole episode numbers a season's files hold (a two-episode file holds both).
fn season_numbers(eps: &[&LocalEp]) -> Vec<i64> {
    let mut v = Vec::new();
    for e in eps {
        let Some(n) = whole(e.number) else { continue };
        match e.end.and_then(whole) {
            Some(x) if x > n && x - n < 10 => v.extend(n..=x),
            _ => v.push(n),
        }
    }
    v.sort_unstable();
    v.dedup();
    v
}

/// A title's episodes from the database, with their file-name titles.
pub(crate) fn local_episodes(conn: &rusqlite::Connection, title_id: i64, series: &str) -> Result<Vec<LocalEp>, String> {
    let mut stmt = conn
        .prepare("SELECT season, episode_number, episode_end, kind, file_path, duration_ms FROM episodes WHERE title_id = ?1 AND season >= 0")
        .map_err(|e| e.to_string())?;
    let rows = stmt
        .query_map([title_id], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, f64>(1)?,
                r.get::<_, Option<f64>>(2)?,
                r.get::<_, Option<String>>(3)?,
                r.get::<_, String>(4)?,
                r.get::<_, Option<i64>>(5)?,
            ))
        })
        .map_err(|e| e.to_string())?;
    let mut out = Vec::new();
    for row in rows.flatten() {
        let (season, number, end, kind, path, duration_ms) = row;
        let file = Path::new(&path).file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
        let oped = kind.as_deref() == Some("oped");
        out.push(LocalEp {
            season,
            number,
            end,
            oped,
            file_title: if oped { None } else { crate::episode_title::clean_title(&file, series, number, kind.as_deref()) },
            minutes: duration_ms.filter(|d| *d > 0).map(|d| d as f64 / 60000.0),
            path: path.to_lowercase(),
        });
    }
    Ok(out)
}

// ----------------------------------------------------------------------------------- plans --

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    Sequel,
    Absolute,
    Specials,
}

impl Kind {
    fn as_str(self) -> &'static str {
        match self {
            Kind::Sequel => "sequel",
            Kind::Absolute => "absolute",
            Kind::Specials => "specials",
        }
    }
}

/// Local numbers `first..=last` of a season are the entry's episodes `n - offset`.
#[derive(Debug, Clone)]
pub(crate) struct Part {
    pub media: MediaInfo,
    pub first: i64,
    pub last: i64,
    pub offset: i64,
    /// AniList counts the season's episode 0 in this entry, its episode lists don't (see
    /// `sequel_plan`): Kitsu listing one episode fewer is expected.
    pub zero_counted: bool,
    /// The entry's episodes each file holds: more than one for an edition that joins short
    /// episodes into full-length ones (see `bundled`); file `k` is then episodes
    /// `(k - 1) * bundle + 1 ..= k * bundle`.
    pub bundle: i64,
}

impl Part {
    fn new(media: MediaInfo, first: i64, last: i64, offset: i64) -> Self {
        Part { media, first, last, offset, zero_counted: false, bundle: 1 }
    }
}

#[derive(Debug, Clone)]
pub(crate) struct SeasonPlan {
    pub season: i64,
    pub kind: Kind,
    pub parts: Vec<Part>,
    /// Numbers left out of an absolute season (far from the season's own range).
    pub outliers: Vec<i64>,
}

impl SeasonPlan {
    fn sequel(season: i64, parts: Vec<Part>) -> Self {
        SeasonPlan { season, kind: Kind::Sequel, parts, outliers: Vec::new() }
    }

    /// The part and the number within it (the provider's episode, or the bundle's file) a
    /// local number maps to.
    fn locate(&self, n: i64) -> Option<(&Part, i64)> {
        if self.outliers.contains(&n) {
            return None;
        }
        self.parts.iter().find(|p| n >= p.first && n <= p.last).map(|p| (p, n - p.offset))
    }
}

#[derive(Debug, Clone)]
pub(crate) enum Decision {
    Mapped(SeasonPlan),
    Refused { season: i64, reason: String },
}

fn is_series(format: Option<&str>) -> bool {
    matches!(format, Some("TV" | "TV_SHORT" | "ONA"))
}

fn releasing(m: &MediaInfo) -> bool {
    m.status.as_deref() == Some("RELEASING")
}

/// True when `c` local episodes stand for the whole entry: its official count, or while it
/// airs, exactly the episodes aired so far.
fn fits(m: &MediaInfo, c: i64) -> bool {
    m.episodes == Some(c) || (releasing(m) && m.next_airing_episode.is_some_and(|n| n - 1 == c && c > 0))
}

/// The episodes an entry has to offer: its count, or while it airs, those aired so far.
fn known_count(m: &MediaInfo) -> Option<i64> {
    m.episodes.or_else(|| if releasing(m) { m.next_airing_episode.map(|n| n - 1) } else { None })
}

/// The fewest numbered files a season needs before its numbers can show absolute numbering.
const MIN_ABSOLUTE_SEASON: usize = 3;

fn median(v: &[i64]) -> f64 {
    let n = v.len();
    if n % 2 == 1 { v[n / 2] as f64 } else { (v[n / 2 - 1] + v[n / 2]) as f64 / 2.0 }
}

/// Absolute numbering across two or more regular seasons, all in `root` (see the module docs).
pub(crate) fn absolute_plan(seasons: &BTreeMap<i64, Vec<i64>>, root: &MediaInfo) -> Option<Vec<SeasonPlan>> {
    let list: Vec<(i64, &Vec<i64>)> = seasons.iter().filter(|(_, v)| !v.is_empty()).map(|(s, v)| (*s, v)).collect();
    // a season of one or two files says nothing about numbering (a movie filed as S1E1)
    if list.len() < 2 || list.iter().any(|(_, v)| v.len() < MIN_ABSOLUTE_SEASON) {
        return None;
    }
    let limit = known_count(root)?;
    let med: Vec<f64> = list.iter().map(|(_, v)| median(v)).collect();
    if med.windows(2).any(|w| w[1] <= w[0]) {
        return None;
    }
    let total: usize = list.iter().map(|(_, v)| v.len()).sum();
    let mut plans = Vec::new();
    let mut outlier_count = 0usize;
    let mut prev_max = 0i64;
    for (i, (season, nums)) in list.iter().enumerate() {
        let lo = if i > 0 { med[i - 1] } else { f64::NEG_INFINITY };
        let hi = if i + 1 < list.len() { med[i + 1] } else { f64::INFINITY };
        let (core, outliers): (Vec<i64>, Vec<i64>) = nums.iter().partition(|&&n| (n as f64) > lo && (n as f64) < hi);
        let (Some(&first), Some(&last)) = (core.first(), core.last()) else { return None };
        if first <= prev_max || last > limit {
            return None;
        }
        prev_max = last;
        outlier_count += outliers.len();
        plans.push(SeasonPlan {
            season: *season,
            kind: Kind::Absolute,
            parts: vec![Part::new(root.clone(), first, last, 0)],
            outliers,
        });
    }
    if outlier_count > (total / 20).max(2) {
        return None;
    }
    Some(plans)
}

/// AniList entries fetched while following a sequel chain, lazily.
struct Chain<'a> {
    src: &'a dyn MetaSource,
    /// Season entries in order (`entries[0]` is the match).
    entries: Vec<MediaInfo>,
    /// Every entry fetched, stepped-over movies included (for specials).
    seen: Vec<MediaInfo>,
    /// The movies / OVAs looked past on the way to each entry (`skips[i]` before `entries[i]`).
    skips: Vec<Vec<MediaInfo>>,
    /// What it looked past after the last entry before it ended (a run of OVAs with no series
    /// after them).
    tail: Vec<MediaInfo>,
    end: Option<String>,
}

impl<'a> Chain<'a> {
    fn new(src: &'a dyn MetaSource, root: MediaInfo) -> Self {
        Chain { src, entries: vec![root.clone()], seen: vec![root], skips: vec![Vec::new()], tail: Vec::new(), end: None }
    }

    fn root(&self) -> MediaInfo {
        self.entries[0].clone()
    }

    /// What the chain looked past on the way to entry `i` (fetched already).
    fn skipped_before(&self, i: usize) -> &[MediaInfo] {
        self.skips.get(i).map(Vec::as_slice).unwrap_or(&[])
    }

    /// What the chain looked past on the way to entry `i`, or after its last entry when it ends
    /// at `i` (fetching as needed).
    fn looked_past(&mut self, i: usize) -> Result<Vec<MediaInfo>, ArtFinderError> {
        let _ = self.get(i)?;
        Ok(if i < self.entries.len() {
            self.skips[i].clone()
        } else if i == self.entries.len() {
            self.tail.clone()
        } else {
            Vec::new()
        })
    }

    /// The `i`-th season entry, fetching sequels as needed; `Err(why)` when the chain ends.
    fn get(&mut self, i: usize) -> Result<Result<MediaInfo, String>, ArtFinderError> {
        while self.entries.len() <= i {
            if let Some(why) = &self.end {
                return Ok(Err(why.clone()));
            }
            let last = self.entries.last().cloned().expect("root");
            let before = self.seen.len();
            match self.next_season(&last)? {
                Ok(m) => {
                    // everything fetched on the way but the entry itself was looked past
                    let stepped = self.seen[before..self.seen.len().saturating_sub(1)].to_vec();
                    self.entries.push(m);
                    self.skips.push(stepped);
                }
                Err(why) => {
                    self.tail = self.seen[before..].to_vec();
                    self.end = Some(why);
                }
            }
        }
        Ok(Ok(self.entries[i].clone()))
    }

    fn fetch(&mut self, id: i64) -> Result<Result<MediaInfo, String>, ArtFinderError> {
        if self.seen.iter().any(|m| m.id == id) {
            return Ok(Err(format!("AniList's sequels loop back to {id}")));
        }
        match self.src.media(id)? {
            Some(m) => {
                self.seen.push(m.clone());
                Ok(Ok(m))
            }
            None => Ok(Err(format!("AniList entry {id} not found"))),
        }
    }

    /// The series-format sequel after `from`, looking past one movie / OVA at a time.
    fn next_season(&mut self, from: &MediaInfo) -> Result<Result<MediaInfo, String>, ArtFinderError> {
        let mut cur = from.clone();
        for _ in 0..MAX_SEQUEL_HOPS {
            let sequels: Vec<&MediaRelation> =
                cur.relations.iter().filter(|r| r.relation == "SEQUEL" && r.media_type.as_deref() != Some("MANGA")).collect();
            let series: Vec<i64> = sequels.iter().filter(|r| is_series(r.format.as_deref())).map(|r| r.id).collect();
            match (series.len(), sequels.len()) {
                (1, _) => return self.fetch(series[0]),
                (0, 0) => return Ok(Err(format!("AniList lists no sequel after “{}”", cur.title))),
                (0, 1) => {
                    let id = sequels[0].id;
                    match self.fetch(id)? {
                        Ok(m) => cur = m,
                        Err(why) => return Ok(Err(why)),
                    }
                }
                (0, n) => return Ok(Err(format!("{n} sequels after “{}”, none a series", cur.title))),
                (n, _) => return Ok(Err(format!("{n} series sequels after “{}”: ambiguous", cur.title))),
            }
        }
        Ok(Err(format!("no series sequel within {MAX_SEQUEL_HOPS} steps after “{}”", from.title)))
    }
}

fn span(a: i64, b: i64) -> String {
    if a == b { a.to_string() } else { format!("{a}–{b}") }
}

/// Words of an entry's titles that its franchise's first entry doesn't have ('lighthouse' in
/// 'Corvane Tidebook: Lighthouse Keepers'), found in a season's paths: the season is that arc.
fn names_arc(e: &MediaInfo, root: &MediaInfo, paths: &str) -> bool {
    let root_words: Vec<String> = [Some(root.title.as_str()), root.romaji.as_deref()].into_iter().flatten().flat_map(name_words).collect();
    [Some(e.title.as_str()), e.romaji.as_deref()]
        .into_iter()
        .flatten()
        .flat_map(name_words)
        .filter(|w| !root_words.contains(w) && w.parse::<i64>().is_err())
        .any(|w| paths.contains(&w))
}

/// Numbers a season may miss and still be told by its extent (Fennick Row's 1–26 without
/// 11): one in twelve (a short season's gap could be anything).
fn few_missing(extent: i64, have: i64) -> bool {
    extent > have && extent - have <= extent / 12
}

/// Numbered `1…n` with none missing.
fn complete(nums: &[i64]) -> bool {
    nums.first() == Some(&1) && nums.last() == Some(&(nums.len() as i64))
}

/// A season a number or two short of a finished entry's end (Ambrel Yard's 1–20 of 21, the 21st
/// filed with the specials): numbered from 1 and ending inside it.
fn short_of(m: &MediaInfo, nums: &[i64]) -> bool {
    let (Some(n), Some(&lo), Some(&hi)) = (m.episodes, nums.first(), nums.last()) else { return false };
    !releasing(m) && lo == 1 && hi < n && few_missing(n, nums.len() as i64)
}

/// A season that is the entry, give or take a number or two missing.
fn near_fit(m: &MediaInfo, nums: &[i64]) -> bool {
    let (Some(&lo), Some(&hi)) = (nums.first(), nums.last()) else { return false };
    let c = nums.len() as i64;
    lo == 1 && fits(m, hi) && (hi == c || few_missing(hi, c)) || short_of(m, nums)
}

/// Consecutive seasons from `from` on, each numbered `1…n` (three files or more), that add up
/// to exactly `total`: one entry a release split into seasons (Rookhaven's 188 as 46 + 47 +
/// 47 + 48). Two seasons or more: `(season, files)` each.
fn shared_run(seasons: &BTreeMap<i64, Vec<i64>>, from: i64, total: i64) -> Option<Vec<(i64, i64)>> {
    let mut run = Vec::new();
    let mut sum = 0i64;
    for (&s, nums) in seasons.range(from..) {
        let c = nums.len() as i64;
        if s != from + run.len() as i64 || c < 3 || !complete(nums) {
            return None;
        }
        run.push((s, c));
        sum += c;
        if sum >= total {
            break;
        }
    }
    (sum == total && run.len() >= 2).then_some(run)
}

/// The entry's episodes each file holds when a season is an edition that joins its short
/// episodes into full-length ones (Pinmarsh Diaries' 72 five-minute shorts as 12 of 30 minutes): the
/// files divide the count evenly, and run that many episodes long.
fn bundled(m: &MediaInfo, nums: &[i64], minutes: Option<f64>) -> Option<i64> {
    let (n, d, mins) = (m.episodes?, m.duration?, minutes?);
    let c = nums.len() as i64;
    if !complete(nums) || releasing(m) || c < 2 || n <= c || n % c != 0 {
        return None;
    }
    let k = n / c;
    let want = (k * d) as f64;
    ((mins - want).abs() <= 0.25 * want).then_some(k)
}

/// A movie / OVA the chain looked past before entry `p` (from the `lp`-th on: earlier seasons
/// were the ones before it) that a season of `nums` is: it holds exactly its episodes, and its
/// folder names it, or it is the next in line and the season before or after it is the one
/// before or after (Velmora Keep's three numbered OVAs, which AniList chains after a TV season).
/// Its index among the looked-past.
#[allow(clippy::too_many_arguments)]
fn looked_past_season(
    chain: &mut Chain,
    p: usize,
    lp: usize,
    nums: &[i64],
    next: Option<&Vec<i64>>,
    paths: &str,
    after_one: bool,
) -> Result<Option<(usize, MediaInfo)>, ArtFinderError> {
    let c = nums.len() as i64;
    if c < 2 || !complete(nums) {
        return Ok(None);
    }
    let root = chain.root();
    let past = chain.looked_past(p)?;
    for (k, m) in past.iter().enumerate().skip(lp) {
        if !fits(m, c) {
            continue;
        }
        if names_arc(m, &root, paths) {
            return Ok(Some((k, m.clone())));
        }
        let before = k == lp && after_one;
        let after = k == lp && next.zip(past.get(k + 1)).is_some_and(|(nx, m2)| nx.len() >= 2 && complete(nx) && fits(m2, nx.len() as i64));
        if before || after {
            return Ok(Some((k, m.clone())));
        }
    }
    Ok(None)
}

/// After a season that didn't map: an entry within reach (the chain's next few, or what it
/// looked past on the way) that a season numbered `1…n` names and holds exactly. It is that
/// entry, whatever came before. The entry, and where the chain carries on after it (`p`, `lp`).
fn identified(chain: &mut Chain, p: usize, lp: usize, nums: &[i64], paths: &str) -> Result<Option<(MediaInfo, usize, usize)>, ArtFinderError> {
    let c = nums.len() as i64;
    if c < 2 || !complete(nums) {
        return Ok(None);
    }
    let root = chain.root();
    for i in p..p + 4 {
        let past = chain.looked_past(i)?;
        for (k, m) in past.iter().enumerate().skip(if i == p { lp } else { 0 }) {
            if fits(m, c) && names_arc(m, &root, paths) {
                return Ok(Some((m.clone(), i, k + 1)));
            }
        }
        let Ok(e) = chain.get(i)? else { break };
        if i > 0 && fits(&e, c) && names_arc(&e, &root, paths) {
            return Ok(Some((e, i + 1, 0)));
        }
    }
    Ok(None)
}

/// How many of the movies / OVAs looked past before entry `p` earlier seasons were (`lp`: the
/// entry it counts for, and how many).
fn past_used(lp: (usize, usize), p: usize) -> usize {
    if lp.0 == p { lp.1 } else { 0 }
}

/// OVAs and specials AniList relates to `parts`' entries that hold `n` episodes.
fn related_extras(parts: &[Part], n: i64) -> Vec<i64> {
    let mut out = Vec::new();
    for r in parts.iter().flat_map(|p| p.media.relations.iter()) {
        let kind = !matches!(r.relation.as_str(), "CHARACTER" | "ALTERNATIVE" | "ADAPTATION" | "SOURCE");
        let fmt = matches!(r.format.as_deref(), Some("OVA" | "SPECIAL"));
        if kind && fmt && r.media_type.as_deref() == Some("ANIME") && r.episodes == Some(n) && !out.contains(&r.id) && !parts.iter().any(|p| p.media.id == r.id) {
            out.push(r.id);
        }
    }
    out
}

/// One or two files past a plan's entries (`plan.outliers`, kept as bonus episodes past the
/// end) may be an OVA or special AniList relates to the entries, of just that many episodes,
/// numbered in among them (Calderwick's 'Low Tide' OVA between its second and third seasons).
/// Its year places it: between two entries (released after the one, before the other), or
/// after the last (a year past it at least). Anything less certain leaves the extras past the
/// end, as before (a release's '1x11 Special' after AniList's 10 is the common case).
fn place_extras(chain: &mut Chain, plan: &mut SeasonPlan) -> Result<(), ArtFinderError> {
    let extra = plan.outliers.len() as i64;
    let cands = related_extras(&plan.parts, extra);
    if cands.len() != 1 {
        return Ok(());
    }
    let Some(special) = chain.src.media(cands[0])? else { return Ok(()) };
    let years: Vec<Option<i64>> = plan.parts.iter().map(|p| p.media.year).collect();
    let between = (0..plan.parts.len().saturating_sub(1)).find(|&i| matches!((years[i], special.year, years[i + 1]), (Some(a), Some(s), Some(b)) if a < s && s < b));
    let after_all = matches!((years.last().copied().flatten(), special.year), (Some(a), Some(s)) if s > a + 1);
    let at = match (between, after_all) {
        (Some(i), _) => i + 1,
        (None, true) => plan.parts.len(),
        (None, false) => return Ok(()),
    };
    let first = if at == 0 { plan.parts[0].first } else { plan.parts[at - 1].last + 1 };
    for p in plan.parts.iter_mut().skip(at) {
        p.first += extra;
        p.last += extra;
        p.offset += extra;
    }
    plan.parts.insert(at, Part::new(special, first, first + extra - 1, first - 1));
    plan.outliers.clear();
    Ok(())
}

/// Sequel-chain alignment of the regular seasons (see the module docs). `zeros`: the seasons
/// that hold an episode 0. `minutes`: each season's median running time. `pinned`: the root
/// is the user's pin.
fn sequel_plan(
    seasons: &BTreeMap<i64, Vec<i64>>,
    paths: &BTreeMap<i64, String>,
    zeros: &HashSet<i64>,
    minutes: &BTreeMap<i64, f64>,
    pinned: bool,
    chain: &mut Chain,
) -> Result<Vec<Decision>, ArtFinderError> {
    let mut out = Vec::new();
    let mut stopped: Option<String> = None;
    let mut expected = 1i64;
    // a season held by several entries may make the next folder be numbered after all of them
    // (Nettlecap's 1–41 as season 1, then 'S4'): seasons up to `expected + stretch` follow on
    let mut stretch = 0i64;
    let mut p = 0usize;
    // of the movies / OVAs looked past before entry `lp.0`, how many earlier seasons were
    let mut lp = (0usize, 0usize);
    // the season before was one of them (the next in line may follow on its count)
    let mut in_line = false;
    let mut consumed = 0i64;
    // later seasons already planned (shares of one entry)
    let mut pending: BTreeMap<i64, SeasonPlan> = BTreeMap::new();
    let root = chain.root();
    let no_paths = String::new();
    for (&season, nums) in seasons {
        if let Some(plan) = pending.remove(&season) {
            out.push(Decision::Mapped(plan));
            expected = season + 1;
            continue;
        }
        let ps = paths.get(&season).unwrap_or(&no_paths);
        if let Some(why) = stopped.clone() {
            match identified(chain, p, past_used(lp, p), nums, ps)? {
                Some((m, np, nlp)) => {
                    out.push(Decision::Mapped(SeasonPlan::sequel(season, vec![Part::new(m, 1, nums.len() as i64, 0)])));
                    (p, lp, consumed, in_line, stopped, expected, stretch) = (np, (np, nlp), 0, false, None, season + 1, 0);
                }
                None => out.push(Decision::Refused { season, reason: format!("an earlier season didn't map ({why})") }),
            }
            continue;
        }
        let refuse = |reason: String, out: &mut Vec<Decision>| {
            out.push(Decision::Refused { season, reason: reason.clone() });
            Some(reason)
        };
        if season < expected || season > expected + stretch {
            stopped = refuse(format!("season {expected} is not in the library, so later seasons can't be aligned"), &mut out);
            continue;
        }
        expected = season + 1;
        stretch = 0;
        let after_one = std::mem::take(&mut in_line);
        let c = nums.len() as i64;
        if c == 0 {
            stopped = refuse("no whole-numbered episodes".into(), &mut out);
            continue;
        }
        let (lo, hi) = (nums[0], nums[nums.len() - 1]);
        let next = seasons.range(season + 1..).next().map(|(_, v)| v);
        // the library's last season may have gaps (nothing after it to put out of line); any
        // other a number or two, when its extent is an entry's exactly (see below)
        let last_season = next.is_none();
        let mut gaps = false;
        let base = if lo == 1 && hi == c {
            0
        } else if consumed > 0 && lo == consumed + 1 && hi == consumed + c {
            consumed
        } else if lo == 1 && (last_season || few_missing(hi, c)) {
            gaps = true;
            0
        } else if consumed > 0 && lo == consumed + 1 && (last_season || few_missing(hi - consumed, c)) {
            gaps = true;
            consumed
        } else {
            stopped = refuse(format!("episodes {} are not 1–{c} with no gaps ({c} files)", span(lo, hi)), &mut out);
            continue;
        };
        let extent = hi - base;
        let e0 = match chain.get(p)? {
            Ok(m) => m,
            Err(why) => {
                // the chain ran out past a run of OVAs: the season may be one of them
                if let Some((k, m)) = looked_past_season(chain, p, past_used(lp, p), nums, next, ps, after_one)? {
                    out.push(Decision::Mapped(SeasonPlan::sequel(season, vec![Part::new(m, 1, c, 0)])));
                    (lp, in_line) = ((p, k + 1), true);
                    continue;
                }
                stopped = refuse(why, &mut out);
                continue;
            }
        };
        // the last season, not all downloaded (Gildmere's 1–14 without 6, of 17): its numbers
        // are the entry's when they start at its start, end inside it and hold more than half.
        // Only where the entry is known to be the show's: the user pinned it, or earlier seasons
        // mapped along the chain (a name's match may be a remake one count away), and no later
        // entry is the arc the season's folder names (it would take the one between's titles)
        let mut partial = (pinned || consumed > 0)
            && last_season
            && !releasing(&e0)
            && e0.episodes.is_some_and(|n| hi - base < n && c * 2 > n && (gaps || c < n));
        if partial {
            for k in 1..=2usize {
                let Ok(e) = chain.get(p + k)? else { break };
                if names_arc(&e, &root, ps) {
                    partial = false;
                    break;
                }
            }
        }
        // the entry's count: every number, or (Fennick Row) all but one in twelve inside the
        // extent (more missing, even in the last season, is for the partial rule above)
        let tight = !gaps || few_missing(extent, c);
        if tight && fits(&e0, extent) {
            out.push(Decision::Mapped(SeasonPlan::sequel(season, vec![Part::new(e0, base + 1, base + extent, base)])));
            p += 1;
            consumed += extent;
            continue;
        }
        // a split cour: two consecutive entries that together hold the season. AniList may count
        // a season's episode 0 in its first entry (Saffrook's second season: 0–10 as 11, then 9), where
        // the episode lists number 1–10: the first entry holds one fewer of the season's 1…
        let e1 = chain.get(p + 1)?.ok();
        if let (Some(a), Some(e1)) = (e0.episodes, e1) {
            let zero = base == 0 && zeros.contains(&season) && e1.episodes == Some(extent - a + 1);
            let a = if zero { a - 1 } else { a };
            if tight && a > 0 && e1.episodes == Some(extent - a) {
                let mut first = Part::new(e0, base + 1, base + a, base);
                first.zero_counted = zero;
                out.push(Decision::Mapped(SeasonPlan::sequel(season, vec![first, Part::new(e1, base + a + 1, base + extent, base + a)])));
                p += 2;
                consumed += extent;
                continue;
            }
        }
        // the entry and the special AniList files straight after it (Isoren's 10 and its
        // two-episode specials as one season of 12)
        if let Some(a) = e0.episodes.filter(|a| tight && *a > 0 && *a < extent) {
            let after = chain.looked_past(p + 1)?;
            if let Some(m) = after.first().filter(|m| matches!(m.format.as_deref(), Some("OVA" | "SPECIAL")) && m.episodes == Some(extent - a)) {
                let m = m.clone();
                out.push(Decision::Mapped(SeasonPlan::sequel(season, vec![Part::new(e0, base + 1, base + a, base), Part::new(m, base + a + 1, base + extent, base + a)])));
                (p, lp) = (p + 1, (p + 1, 1));
                consumed += extent;
                continue;
            }
        }
        if gaps || partial {
            if partial {
                out.push(Decision::Mapped(SeasonPlan::sequel(season, vec![Part::new(e0, base + 1, hi, base)])));
                p += 1;
                consumed += hi - base;
            } else {
                stopped = refuse(format!("episodes {} are not 1–{c} with no gaps ({c} files)", span(lo, hi)), &mut out);
            }
            continue;
        }
        // an edition that joins the entry's short episodes, several to a file. Before shares of
        // one entry: two such seasons of 12 files over two 24-episode entries also add up to the
        // first entry's count, but their files' length says each is a whole entry (as the count
        // mapping takes them)
        if let Some(k) = bundled(&e0, nums, minutes.get(&season).copied()) {
            let mut part = Part::new(e0, base + 1, base + c, base);
            part.bundle = k;
            out.push(Decision::Mapped(SeasonPlan::sequel(season, vec![part])));
            p += 1;
            consumed += c;
            continue;
        }
        // seasons that share one entry: each its own stretch of the entry's numbers. The season
        // after the first could also be the next entry when it holds that one's count: unclear
        if let Some(n) = e0.episodes.filter(|n| base == 0 && *n > c && !releasing(&e0)) {
            if let Some(run) = shared_run(seasons, season, n) {
                let next_fits = chain.get(p + 1)?.is_ok_and(|e1| fits(&e1, run[1].1));
                if !next_fits {
                    let mut from = 0i64;
                    for &(s, k) in &run {
                        let plan = SeasonPlan::sequel(s, vec![Part::new(e0.clone(), 1, k, -from)]);
                        if s == season {
                            out.push(Decision::Mapped(plan));
                        } else {
                            pending.insert(s, plan);
                        }
                        from += k;
                    }
                    p += 1;
                    consumed = n;
                    continue;
                }
            }
        }
        // a season numbered straight through three or more entries (Nettlecap's 1–41 over
        // three seasons): consecutive entries that add up to it, the last one airing (fewer files
        // than aired is fine) or followed by one or two extras past a finished end
        {
            let mut parts: Vec<Part> = Vec::new();
            let mut cum = 0i64;
            let mut fitted: Option<(usize, Vec<i64>)> = None;
            for k in 0..8usize {
                let Ok(e) = chain.get(p + k)? else { break };
                let Some(n) = known_count(&e).filter(|n| *n > 0) else { break };
                let airing = releasing(&e);
                parts.push(Part::new(e, base + cum + 1, base + (cum + n).min(c), base + cum));
                // the last entry may be airing, or (three entries in) not all downloaded yet: at
                // least half of it (Tamsin Gearworks' 1–45 against 12 + 12 + 13 + 11)
                let partial_last = parts.len() >= 3 && (c - cum) * 2 >= n;
                if cum + n == c || (cum + n > c && (airing || partial_last)) {
                    fitted = Some((parts.len(), Vec::new()));
                    break;
                }
                if cum + n > c {
                    // past the files: the entries before it, when they leave one or two extras
                    if parts.len() >= 3 && (1..=2).contains(&(c - cum)) {
                        parts.pop();
                        fitted = Some((parts.len(), ((base + cum + 1)..=(base + c)).collect()));
                    }
                    break;
                }
                cum += n;
            }
            if let Some((used, outliers)) = fitted.filter(|(used, _)| *used >= 3) {
                parts.truncate(used);
                let mut plan = SeasonPlan { season, kind: Kind::Sequel, parts, outliers };
                if !plan.outliers.is_empty() {
                    place_extras(chain, &mut plan)?;
                }
                out.push(Decision::Mapped(plan));
                p += used;
                consumed += c;
                stretch = used as i64 - 1;
                continue;
            }
        }
        // the next entry is an arc this season isn't (a TV recut of a film between two seasons):
        // a later entry that fits and whose own name is in the season's paths
        {
            let mut skipped = None;
            for k in 1..=2usize {
                let Ok(e) = chain.get(p + k)? else { break };
                if fits(&e, c) && names_arc(&e, &root, ps) {
                    skipped = Some((k, e));
                    break;
                }
            }
            if let Some((k, e)) = skipped {
                out.push(Decision::Mapped(SeasonPlan::sequel(season, vec![Part::new(e, base + 1, base + c, base)])));
                p += k + 1;
                consumed += c;
                continue;
            }
        }
        // a movie / OVA the chain looked past before the entry (Quillbarrow's three-episode
        // 'Glass Heron' between two of its TV seasons)
        if let Some((k, m)) = looked_past_season(chain, p, past_used(lp, p), nums, next, ps, after_one)? {
            out.push(Decision::Mapped(SeasonPlan::sequel(season, vec![Part::new(m, 1, c, 0)])));
            (lp, in_line) = ((p, k + 1), true);
            consumed += c;
            continue;
        }
        // one or two extra episodes past a finished entry's end ('- 11' after AniList's 10): an
        // unaired / bonus episode; the entry's own episodes map, the extras keep their names
        if let Some(a) = e0.episodes.filter(|a| *a >= 6 && (1..=2).contains(&(c - *a)) && !releasing(&e0)) {
            let mut plan = SeasonPlan::sequel(season, vec![Part::new(e0, base + 1, base + a, base)]);
            plan.outliers = ((base + a + 1)..=(base + c)).collect();
            place_extras(chain, &mut plan)?;
            out.push(Decision::Mapped(plan));
            p += 1;
            consumed += c;
            continue;
        }
        // a number or two short of a finished entry's end, with seasons after it (Ambrel Yard's
        // 1–20 of 21): its numbers are the entry's, when the next season is the entry after it
        // (a remake a count away, or a side story AniList doesn't chain, isn't followed so)
        if c >= 6 && !last_season && short_of(&e0, nums) && next.zip(chain.get(p + 1)?.ok()).is_some_and(|(nx, e1)| near_fit(&e1, nx)) {
            out.push(Decision::Mapped(SeasonPlan::sequel(season, vec![Part::new(e0, base + 1, base + c, base)])));
            p += 1;
            consumed += c;
            continue;
        }
        let have = match (e0.episodes, releasing(&e0)) {
            (Some(n), _) => format!("{n}"),
            (None, true) => "an unknown number of (airing)".into(),
            (None, false) => "no".into(),
        };
        stopped = refuse(files_vs_entry(c, &e0.title, &have), &mut out);
    }
    Ok(out)
}

/// The refusal of a season whose file count the entry's doesn't fit (read back by
/// [`refused_count`]). Only a season without gaps gets this far: its files were the numbers
/// right after the earlier seasons', `files` of them in a row.
fn files_vs_entry(files: i64, entry: &str, have: &str) -> String {
    format!("{files} files, but AniList's “{entry}” has {have} episodes")
}

/// For a season mapping refused for its file count alone ([`files_vs_entry`]'s reason; not a
/// season refused because an earlier one was, which quotes it): how many files it held, in a
/// row, when it was looked at.
pub(crate) fn refused_count(kind: &str, reason: Option<&str>) -> Option<i64> {
    let (n, rest) = reason.filter(|_| kind == "refused")?.split_once(" files, but AniList's “")?;
    n.parse::<i64>().ok().filter(|n| *n > 0 && rest.ends_with(" episodes"))
}

/// Season 0, when one related OVA / special / ONA entry matches (see the module docs).
fn specials_plan(eps: &[&LocalEp], seen: &[MediaInfo], season_entries: &HashSet<i64>) -> Result<SeasonPlan, String> {
    let nums = season_numbers(eps);
    let c = nums.len() as i64;
    if c < 2 {
        return Err(format!("{c} special file(s): too few to match with certainty"));
    }
    if nums[0] != 1 || nums[nums.len() - 1] != c {
        return Err(format!("specials numbered {} are not 1–{c}", span(nums[0], nums[nums.len() - 1])));
    }
    let mut cands: Vec<&MediaRelation> = Vec::new();
    for m in seen {
        for r in &m.relations {
            let rel = matches!(r.relation.as_str(), "SIDE_STORY" | "SEQUEL" | "PREQUEL");
            let fmt = matches!(r.format.as_deref(), Some("OVA" | "SPECIAL" | "ONA"));
            if rel && fmt && r.media_type.as_deref() == Some("ANIME") && !season_entries.contains(&r.id) && !cands.iter().any(|x| x.id == r.id) {
                cands.push(r);
            }
        }
    }
    let hits: Vec<&&MediaRelation> = cands.iter().filter(|r| r.episodes == Some(c)).collect();
    match hits.len() {
        1 => {
            let r = hits[0];
            Ok(SeasonPlan {
                season: 0,
                kind: Kind::Specials,
                parts: vec![Part {
                    media: MediaInfo {
                        id: r.id,
                        id_mal: r.id_mal,
                        episodes: r.episodes,
                        format: r.format.clone(),
                        status: r.status.clone(),
                        next_airing_episode: None,
                        duration: None,
                        title: r.title.clone(),
                        romaji: None,
                        relations: Vec::new(),
                        description: None,
                        genres: Vec::new(),
                        average_score: None,
                        year: None,
                        studio: None,
                    },
                    first: 1,
                    last: c,
                    offset: 0,
                    zero_counted: false,
                    bundle: 1,
                }],
                outliers: Vec::new(),
            })
        }
        0 => Err(format!("no related OVA / special has {c} episodes ({} candidates)", cands.len())),
        n => Err(format!("{n} related OVAs / specials have {c} episodes: ambiguous")),
    }
}

// ---------------------------------------------------------------------- provider titles --

static JUNK: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?i)^(?:(?:episode|ep\.?|eps?|#|第)\s*\d+(?:\s*[話回])?|tba|tbd|tbc|untitled|n/?a|\?+|\d+)$").unwrap()
});
static WS: Lazy<Regex> = Lazy::new(|| Regex::new(r"\s+").unwrap());

fn usable(t: Option<&str>) -> Option<String> {
    let t = WS.replace_all(t?.trim(), " ").into_owned();
    if t.is_empty() || t.chars().count() > 200 || JUNK.is_match(&t) {
        return None;
    }
    Some(t)
}

/// The title to show: English, else romaji, else none.
fn chosen(e: &ProviderEpisode) -> Option<String> {
    usable(e.english.as_deref()).or_else(|| usable(e.romaji.as_deref()))
}

const STOP: &[&str] = &["the", "a", "an", "of", "and", "to", "in", "on", "at", "is", "no", "wa", "ga", "wo", "o", "ni", "de", "e", "vs"];

fn words(s: &str) -> HashSet<String> {
    s.split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(|w| w.to_lowercase())
        .filter(|w| !STOP.contains(&w.as_str()))
        .collect()
}

fn key(s: &str) -> String {
    s.chars().filter(|c| c.is_alphanumeric()).flat_map(|c| c.to_lowercase()).collect()
}

/// Two titles for the same episode: equal on letters and digits, or most of the shorter
/// one's words in the other (translations differ in small words).
pub(crate) fn agrees(a: &str, b: &str) -> bool {
    let (ka, kb) = (key(a), key(b));
    if !ka.is_empty() && ka == kb {
        return true;
    }
    let (wa, wb) = (words(a), words(b));
    if wa.is_empty() || wb.is_empty() {
        return false;
    }
    let shared = wa.intersection(&wb).count();
    shared >= 1 && shared as f64 >= 0.6 * wa.len().min(wb.len()) as f64
}

type Lists = HashMap<i64, Option<ProviderList>>;

/// The provider episode a local number maps to (none for a bundle: a file is several).
fn provider_ep<'a>(lists: &'a Lists, plan: &SeasonPlan, n: i64) -> Option<&'a ProviderEpisode> {
    let (part, ep) = plan.locate(n).filter(|(p, _)| p.bundle <= 1)?;
    lists.get(&part.media.id)?.as_ref()?.episodes.iter().find(|e| e.number == ep)
}

/// The name of a part's `k`-th file: its episode's, or a bundle's names joined.
fn name_in(list: &ProviderList, part: &Part, k: i64) -> Option<String> {
    let one = |n: i64| list.episodes.iter().find(|x| x.number == n).and_then(chosen);
    if part.bundle <= 1 {
        return one(k);
    }
    let names: Option<Vec<String>> = ((k - 1) * part.bundle + 1..=k * part.bundle).map(one).collect();
    names.map(|v| v.join(" / "))
}

/// A season of several entries that Kitsu lists as one (Sable Wicket's 7 + 52 as one list of
/// 59): the first entry's list, when it counts the whole season, names the season by its own
/// numbers (MyAnimeList filling names it lacks). The plan to name by, and its list.
fn whole_list(src: &dyn MetaSource, plan: &SeasonPlan, raw: &Lists) -> Result<Option<(SeasonPlan, Lists)>, ArtFinderError> {
    if plan.parts.len() < 2 || plan.parts.iter().any(|p| p.bundle != 1 || p.zero_counted) || !plan.outliers.is_empty() {
        return Ok(None);
    }
    let first = &plan.parts[0];
    let (Some(Some(list)), Some(total)) = (raw.get(&first.media.id), plan.parts.iter().map(|p| p.media.episodes).sum::<Option<i64>>()) else {
        return Ok(None);
    };
    let last = plan.parts[plan.parts.len() - 1].last;
    let part = Part::new(MediaInfo { episodes: Some(total), ..first.media.clone() }, first.first, last, first.offset);
    if list.episode_count != Some(total) || list_problem(&part, Some(list)).is_some() {
        return Ok(None);
    }
    let named = with_mal_names(src, &part, &part_episodes(&part).collect(), Some(list.clone()))?;
    let id = part.media.id;
    Ok(Some((SeasonPlan { parts: vec![part], ..plan.clone() }, HashMap::from([(id, named)]))))
}

fn ep_agrees(file: &str, e: &ProviderEpisode) -> bool {
    [e.english.as_deref(), e.romaji.as_deref()].into_iter().flatten().any(|t| agrees(file, t))
}

/// How a season's file-name titles compare with the provider's.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct TitleCheck {
    /// Files with a title whose provider episode has one too.
    pub checked: usize,
    pub agree: usize,
    /// The best other alignment (`d`: file `n` against provider `n + d`) and its agreements.
    pub shift: Option<(i64, usize)>,
}

fn check_titles(plan: &SeasonPlan, eps: &[&LocalEp], lists: &Lists) -> TitleCheck {
    let mut c = TitleCheck::default();
    let mut shifted: BTreeMap<i64, usize> = BTreeMap::new();
    for e in eps {
        let (Some(n), Some(ft)) = (e.single(), e.file_title.as_deref()) else { continue };
        if let Some(pe) = provider_ep(lists, plan, n).filter(|pe| pe.english.is_some() || pe.romaji.is_some()) {
            c.checked += 1;
            if ep_agrees(ft, pe) {
                c.agree += 1;
            }
        }
        for d in [-2i64, -1, 1, 2] {
            if provider_ep(lists, plan, n + d).is_some_and(|pe| ep_agrees(ft, pe)) {
                *shifted.entry(d).or_default() += 1;
            }
        }
    }
    c.shift = shifted.into_iter().max_by_key(|&(d, k)| (k, -d.abs()));
    c
}

/// Why a mapped season's titles must not be used, from the file-name check.
fn veto(check: &TitleCheck, specials: bool) -> Option<String> {
    if let Some((d, k)) = check.shift {
        if k >= 2 && k > check.agree {
            return Some(format!("file-name titles line up {d:+} episodes off ({k} vs {} as numbered)", check.agree));
        }
    }
    if specials {
        if check.agree == 0 {
            return Some(format!("no file-name title confirms the specials ({} checked)", check.checked));
        }
        if check.agree < check.checked {
            return Some(format!("file-name titles disagree on specials ({} of {} agree)", check.agree, check.checked));
        }
    } else if check.checked >= 3 && check.agree * 4 < check.checked {
        return Some(format!("file-name titles mostly disagree ({} of {} agree)", check.agree, check.checked));
    }
    None
}

/// Kitsu's list for an entry, or MyAnimeList's for the same entry where Kitsu's names none of
/// its episodes, misses some names, or counts them otherwise (Kitsu stopped naming episodes
/// around 2022, and splits some seasons into parts): a missing name is filled in by number,
/// and a list that doesn't fit is replaced whole. MyAnimeList out of reach leaves Kitsu's.
/// `wanted`: the entry's episodes every part that uses it takes (seasons that share one entry
/// each take a stretch of it), see [`part_episodes`].
fn with_mal_names(src: &dyn MetaSource, part: &Part, wanted: &BTreeSet<i64>, kitsu: Option<ProviderList>) -> Result<Option<ProviderList>, ArtFinderError> {
    let fits = kitsu.as_ref().is_some_and(|k| list_problem(part, Some(k)).is_none());
    // every episode of the entry the parts use has a named row (a list may leave rows out)
    let named = kitsu.as_ref().is_some_and(|k| {
        k.episodes.iter().all(|e| chosen(e).is_some()) && wanted.iter().all(|&n| k.episodes.iter().any(|e| e.number == n && chosen(e).is_some()))
    });
    let Some(mal) = part.media.id_mal.filter(|_| !(fits && named)) else { return Ok(kitsu) };
    let from_mal = match src.mal_episodes(mal) {
        Ok(Some(m)) => m,
        Ok(None) => return Ok(kitsu),
        Err(e) if e.0 == "cancelled" => return Err(e),
        Err(_) => return Ok(kitsu),
    };
    match kitsu {
        Some(mut k) if fits => {
            for e in k.episodes.iter_mut().filter(|e| chosen(e).is_none()) {
                if let Some(m) = from_mal.iter().find(|m| m.number == e.number) {
                    e.english = m.english.clone();
                    e.romaji = m.romaji.clone();
                }
            }
            // the rows Kitsu left out
            for &n in wanted {
                if !k.episodes.iter().any(|e| e.number == n) {
                    if let Some(m) = from_mal.iter().find(|m| m.number == n) {
                        k.episodes.push(m.clone());
                    }
                }
            }
            k.episodes.sort_by_key(|e| e.number);
            Ok(Some(k))
        }
        _ => Ok(Some(ProviderList { kitsu_id: format!("mal:{mal}"), episode_count: None, episodes: from_mal })),
    }
}

/// The entry's episodes a part uses (a bundle's file is several), as far as the entry has them.
fn part_episodes(part: &Part) -> std::ops::RangeInclusive<i64> {
    let b = part.bundle.max(1);
    let lo = ((part.first - part.offset - 1) * b + 1).max(1);
    let hi = (part.last - part.offset) * b;
    lo..=known_count(&part.media).map_or(hi, |n| hi.min(n))
}

/// Why Kitsu's list can't supply a part's titles, if it can't.
fn list_problem(part: &Part, list: Option<&ProviderList>) -> Option<String> {
    let Some(list) = list else {
        return Some(format!("Kitsu has no entry for AniList {}", part.media.id));
    };
    let max = list.episodes.iter().map(|e| e.number).max().unwrap_or(0);
    // the first part of a season whose episode 0 AniList counts (see `sequel_plan`): Kitsu lists
    // the episodes after it, one fewer
    let zero_left_out = |k: i64, n: i64| part.zero_counted && k == n - 1 && max <= k;
    match (known_count(&part.media), list.episode_count) {
        (Some(n), Some(k)) if k != n && !(releasing(&part.media) && k >= n) && !zero_left_out(k, n) => {
            Some(format!("Kitsu's entry has {k} episodes, AniList's {n}"))
        }
        (Some(n), _) if max > n && !releasing(&part.media) => Some(format!("Kitsu lists episode {max}, AniList has {n}")),
        _ if list.episodes.is_empty() => Some("Kitsu lists no episodes".into()),
        _ => None,
    }
}

/// How many numbers two entries' lists give agreeing names at: two words or more in common
/// that tell episodes apart (not numbers, roman ones too, nor a word in most of a list's names:
/// 'Kettle 3' and 'Kettle II 3' don't agree, nor 'Kettle Song I' and 'Market Day I').
fn same_numbers_agree(lists: &Lists, a: i64, b: i64) -> usize {
    static ROMAN: Lazy<Regex> = Lazy::new(|| Regex::new(r"^[ivxlc]+$").unwrap());
    let (Some(Some(la)), Some(Some(lb))) = (lists.get(&a), lists.get(&b)) else { return 0 };
    let telling = |l: &ProviderList| {
        let names: Vec<HashSet<String>> = l.episodes.iter().filter_map(chosen).map(|t| words(&t)).collect();
        let mut seen: HashMap<String, usize> = HashMap::new();
        for w in names.iter().flatten() {
            *seen.entry(w.clone()).or_default() += 1;
        }
        let common: HashSet<String> = seen.into_iter().filter(|(_, k)| k * 2 > names.len()).map(|(w, _)| w).collect();
        move |t: &str| -> HashSet<String> {
            words(t).into_iter().filter(|w| !common.contains(w) && w.parse::<i64>().is_err() && !ROMAN.is_match(w)).collect()
        }
    };
    let (ta, tb) = (telling(la), telling(lb));
    la.episodes
        .iter()
        .filter_map(|x| Some((chosen(x)?, chosen(lb.episodes.iter().find(|y| y.number == x.number)?)?)))
        .filter(|(x, y)| {
            let (wa, wb) = (ta(x), tb(y));
            let shared = wa.intersection(&wb).count();
            shared >= 2 && shared as f64 >= 0.6 * wa.len().min(wb.len()) as f64
        })
        .count()
}

/// Entries whose Kitsu lists repeat another entry's titles (Kitsu has listed a remake's
/// titles under its original): at least 3 shared titles and a quarter of the shorter
/// list. Which list is right can't be told, so neither entry gives titles. Entry → why.
fn copied_lists(lists: &Lists) -> HashMap<i64, String> {
    let sets: Vec<(i64, &str, HashSet<String>)> = lists
        .iter()
        .filter_map(|(id, l)| l.as_ref().map(|l| (*id, l)))
        .map(|(id, l)| (id, l.kitsu_id.as_str(), l.episodes.iter().filter_map(chosen).map(|t| key(&t)).filter(|k| !k.is_empty()).collect()))
        .collect();
    let mut out = HashMap::new();
    for (i, (a, ka, sa)) in sets.iter().enumerate() {
        for (b, kb, sb) in sets.iter().skip(i + 1) {
            if ka == kb {
                continue;
            }
            // the same titles, or (half, not a quarter: words agree more loosely) the same
            // episodes in other words at the same numbers
            let shared = sa.intersection(sb).count();
            let reworded = same_numbers_agree(lists, *a, *b);
            let fewer = sa.len().min(sb.len());
            if (shared >= 3 && shared * 4 >= fewer) || (reworded >= 3 && reworded * 2 >= fewer) {
                let shared = shared.max(reworded);
                let why = format!("Kitsu lists the same {shared} titles for two entries (kitsu {ka} and {kb})");
                out.insert(*a, why.clone());
                out.insert(*b, why);
            }
        }
    }
    out
}

// ------------------------------------------------------------------------- episode counts --
//
// A second, count-only mapping for the episode tracker ("4 of 12 episodes · 8 missing"). Titles
// keep their strict rules above; a season counts against an AniList entry when the chain to it
// is unambiguous and every whole episode number it holds lies within the entry's range, so an
// incomplete season still counts and the chain carries on past it. Episode 0 and fractional
// numbers (recaps, prologues) are extras: they neither break the fit nor count as owned.

/// Bump when the count rules change: every title's counts are worked out again (AniList only).
/// 6: the pass also keeps each AniList entry's synopsis, genres, score, year and studio
/// (`online_about`, see [`crate::about`]).
pub const COUNTS_VERSION: i64 = 6;

/// One season's count mapping (`online_season_map.count_*`).
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct CountRow {
    pub season: i64,
    /// `sequel` (one entry), `split` (two consecutive entries), `absolute` (counted for the
    /// whole title), `refused`.
    pub kind: &'static str,
    pub reason: Option<String>,
    pub anilist_id: Option<i64>,
    pub mal_id: Option<i64>,
    pub official: Option<i64>,
    /// Episodes aired so far, while airing.
    pub aired: Option<i64>,
    pub airing: bool,
    /// The entry's episode `k` is local number `offset + k`.
    pub offset: Option<i64>,
    pub parts: Value,
}

impl CountRow {
    fn refused(season: i64, reason: String) -> Self {
        CountRow {
            season,
            kind: "refused",
            reason: Some(reason),
            anilist_id: None,
            mal_id: None,
            official: None,
            aired: None,
            airing: false,
            offset: None,
            parts: Value::Null,
        }
    }
}

/// The title-level count of an absolute title (`online_title_state.count_*`).
#[derive(Debug, Clone, PartialEq, Default)]
pub(crate) struct TitleCountRow {
    /// `absolute`, `refused`, or `None` (not an absolute title: counted per season).
    pub kind: Option<&'static str>,
    pub reason: Option<String>,
    pub anilist_id: Option<i64>,
    pub mal_id: Option<i64>,
    pub official: Option<i64>,
    pub aired: Option<i64>,
    pub airing: bool,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub(crate) struct Counts {
    pub seasons: Vec<CountRow>,
    pub title: TitleCountRow,
    /// The title's AniList match (its root entry), when there is one: whose synopsis the
    /// title shows (`online_title_state.about_anilist_id`).
    pub root: Option<i64>,
    /// Every AniList entry the look fetched (the root, the sequel chain and what it looked
    /// past): their synopses are kept (`online_about`) at no extra request.
    pub fetched: Vec<MediaInfo>,
}

impl Counts {
    /// What the look learnt about the title's AniList entries, beside its counts.
    fn with_about(mut self, root: &MediaInfo, chain: &Chain) -> Self {
        self.root = Some(root.id);
        self.fetched = chain.seen.clone();
        self
    }
}

fn aired_of(m: &MediaInfo) -> Option<i64> {
    if releasing(m) { m.next_airing_episode.map(|n| (n - 1).max(0)) } else { None }
}

fn counted(season: i64, kind: &'static str, entries: &[&MediaInfo], offset: i64) -> CountRow {
    let official: Option<i64> = entries.iter().map(|m| m.episodes).sum();
    let airing = entries.iter().any(|m| releasing(m));
    // aired within the season: the earlier entries whole, the airing one so far
    let aired = if airing {
        let last = entries[entries.len() - 1];
        let before: Option<i64> = entries[..entries.len() - 1].iter().map(|m| m.episodes).sum();
        match (before, aired_of(last)) {
            (Some(b), Some(a)) => Some(b + a),
            _ => None,
        }
    } else {
        None
    };
    let mut first = offset + 1;
    let parts = entries
        .iter()
        .map(|m| {
            let n = known_count(m).unwrap_or(0);
            let p = json!({ "anilist_id": m.id, "mal_id": m.id_mal, "title": m.title, "episodes": m.episodes, "status": m.status, "first": first, "last": first + n - 1 });
            first += n;
            p
        })
        .collect();
    CountRow {
        season,
        kind,
        reason: None,
        anilist_id: Some(entries[0].id),
        mal_id: entries[0].id_mal,
        official,
        aired,
        airing,
        offset: Some(offset),
        parts: Value::Array(parts),
    }
}

/// A count of `files` episodes for a season that holds them out of an entry of more: a share of
/// one entry (`entry_first`: where in it the season starts) or an edition that bundles its
/// episodes (`bundle` of them a file).
fn counted_part(season: i64, m: &MediaInfo, files: i64, entry_first: i64, bundle: i64) -> CountRow {
    let mut row = counted(season, "sequel", &[m], 0);
    row.official = Some(files);
    row.parts[0]["last"] = json!(files);
    row.parts[0]["entry_first"] = json!(entry_first);
    if bundle > 1 {
        row.parts[0]["bundle"] = json!(bundle);
    }
    row
}

/// The count mapping of a title's regular seasons (see the section docs). `absolute` is the
/// titles mapping's absolute plan, when it found one. `pinned`: the root is the user's pin.
fn count_plan(
    regular: &BTreeMap<i64, Vec<i64>>,
    paths: &BTreeMap<i64, String>,
    minutes: &BTreeMap<i64, f64>,
    absolute: Option<&[SeasonPlan]>,
    pinned: bool,
    chain: &mut Chain,
) -> Result<Counts, ArtFinderError> {
    let root = chain.root();
    if let Some(plans) = absolute {
        let seasons = regular
            .keys()
            .map(|&s| CountRow { kind: "absolute", reason: Some("counted for the whole title".into()), ..CountRow::refused(s, String::new()) })
            .collect();
        let strays: usize = plans.iter().map(|p| p.outliers.len()).sum();
        let title = if strays > 0 {
            TitleCountRow {
                kind: Some("refused"),
                reason: Some(format!("{strays} episode numbers sit outside their season's run, so the owned numbers can't be trusted")),
                ..Default::default()
            }
        } else {
            TitleCountRow {
                kind: Some("absolute"),
                reason: None,
                anilist_id: Some(root.id),
                mal_id: root.id_mal,
                official: root.episodes,
                aired: aired_of(&root),
                airing: releasing(&root),
            }
        };
        return Ok(Counts { seasons, title, ..Default::default() });
    }
    let keys: Vec<i64> = regular.keys().copied().collect();
    // a match that is itself a later season (a folder named for the franchise found "Second
    // Season"): season 1 can't be placed. A prequel made after it (an arc told later, as
    // Brambleway's 'Ashen Pass' before the first series) is no earlier season
    if let Some(prev) = root.relations.iter().find(|r| r.relation == "PREQUEL" && is_series(r.format.as_deref())) {
        let made_later = match root.year {
            Some(y) => chain.src.media(prev.id)?.and_then(|m| m.year).is_some_and(|py| py > y),
            None => false,
        };
        if !made_later {
            let why = format!("the AniList match “{}” is a later season (after “{}”), so season 1 can't be placed", root.title, prev.title);
            return Ok(Counts { seasons: keys.iter().map(|&s| CountRow::refused(s, why.clone())).collect(), ..Default::default() });
        }
    }
    let mut rows = Vec::new();
    let mut stopped: Option<String> = None;
    let mut expected = 1i64;
    let mut p = 0usize;
    // of the movies / OVAs looked past before entry `lp.0`, how many earlier seasons were
    let mut lp = (0usize, 0usize);
    let mut in_line = false;
    // the official episodes of the entries counted so far (continued numbering starts after)
    let mut consumed: Option<i64> = Some(0);
    // later seasons already counted (shares of one entry)
    let mut pending: BTreeMap<i64, CountRow> = BTreeMap::new();
    let no_paths = String::new();
    for (i, &season) in keys.iter().enumerate() {
        if let Some(row) = pending.remove(&season) {
            rows.push(row);
            expected = season + 1;
            continue;
        }
        let nums = &regular[&season];
        let ps = paths.get(&season).unwrap_or(&no_paths);
        if let Some(why) = stopped.clone() {
            match identified(chain, p, past_used(lp, p), nums, ps)? {
                Some((m, np, nlp)) => {
                    rows.push(counted(season, "sequel", &[&m], 0));
                    (p, lp, in_line, consumed, stopped, expected) = (np, (np, nlp), false, None, None, season + 1);
                }
                None => rows.push(CountRow::refused(season, format!("an earlier season couldn't be counted ({why})"))),
            }
            continue;
        }
        let stop = |why: String, rows: &mut Vec<CountRow>| {
            rows.push(CountRow::refused(season, why.clone()));
            Some(why)
        };
        if season != expected {
            stopped = stop(format!("season {expected} is not in the library, so later seasons can't be aligned"), &mut rows);
            continue;
        }
        expected += 1;
        let after_one = std::mem::take(&mut in_line);
        let next = keys.get(i + 1).and_then(|k| regular.get(k)).filter(|v| !v.is_empty());
        let (Some(&lo), Some(&hi)) = (nums.first(), nums.last()) else {
            stopped = stop("no whole-numbered episodes".into(), &mut rows);
            continue;
        };
        if nums.len() < 2 {
            stopped = stop("a single numbered file is too little to count (a movie, a compilation, a stray file?)".into(), &mut rows);
            continue;
        }
        let c = nums.len() as i64;
        let e0 = match chain.get(p)? {
            Ok(m) => m,
            Err(why) => {
                // the chain ran out past a run of OVAs: the season may be one of them
                if let Some((k, m)) = looked_past_season(chain, p, past_used(lp, p), nums, next, ps, after_one)? {
                    rows.push(counted(season, "sequel", &[&m], 0));
                    (lp, in_line) = ((p, k + 1), true);
                    continue;
                }
                stopped = stop(why, &mut rows);
                continue;
            }
        };
        let Some(lim0) = known_count(&e0) else {
            stopped = stop(format!("AniList has no episode count for “{}”", e0.title), &mut rows);
            continue;
        };
        // several episodes in one file (an edition that joins them: each file is that many of
        // the entry's, two to a file as well as more), as the titles mapping tells it
        if let Some(k) = bundled(&e0, nums, minutes.get(&season).copied()) {
            rows.push(counted_part(season, &e0, c, 1, k));
            p += 1;
            consumed = consumed.map(|x| x + c);
            continue;
        }
        // files that run far longer than the entry's episodes are something else: movies filed
        // under a TV match
        if let (Some(&m), Some(d)) = (minutes.get(&season), e0.duration) {
            if m > 2.0 * d as f64 {
                stopped = stop(format!("the files run about {} min, “{}”'s episodes {d} min (movies?)", m.round(), e0.title), &mut rows);
                continue;
            }
        }
        // the season may be a movie / OVA the chain looked past (named, or in line); one that
        // merely holds its numbers too makes it unclear which it is
        if !(complete(nums) && fits(&e0, c)) {
            if let Some((k, m)) = looked_past_season(chain, p, past_used(lp, p), nums, next, ps, after_one)? {
                rows.push(counted(season, "sequel", &[&m], 0));
                (lp, in_line) = ((p, k + 1), true);
                continue;
            }
        }
        if let Some(m) = chain.skipped_before(p).iter().skip(past_used(lp, p)).find(|m| known_count(m).is_some_and(|k| hi <= k)) {
            stopped = stop(format!("episodes {} fit “{}” too, which AniList puts before “{}”", span(lo, hi), m.title, e0.title), &mut rows);
            continue;
        }
        let cons = consumed.unwrap_or(0);
        // a season starts at its beginning: 1, or where the last one's entry ended. Or its first
        // episode or so is missing (2–10 of 10): only where the entry is known to be the show's
        // (the user pinned it, or earlier seasons counted along the chain), the season runs on
        // unbroken to the entry's very end, and no more is missing than the extent rule allows
        let known = pinned || cons > 0;
        let late = known && lo > 1 && hi == lim0 && hi - lo + 1 == c && few_missing(hi, c);
        let rel = (lo == 1 || late) && hi <= lim0;
        let cont = consumed.is_some_and(|c| c > 0) && lo == cons + 1 && hi <= cons + lim0;
        // numbers that carry on inside the same entry in the next season: absolute numbering,
        // not this entry's season
        if rel {
            if let Some(next) = next {
                if next[0] > hi && next[next.len() - 1] <= lim0 {
                    stopped = stop(format!("season {}'s numbers carry on inside “{}” (absolute numbering?)", keys[i + 1], e0.title), &mut rows);
                    continue;
                }
            }
        }
        // (row, entries used, an OVA / special after the last one used too)
        let row = match (rel, cont) {
            (true, true) => {
                stopped = stop(format!("episodes {} fit “{}” both as numbered and as carried on from the last season", span(lo, hi), e0.title), &mut rows);
                continue;
            }
            (true, false) => Some((counted(season, "sequel", &[&e0], 0), 1, false)),
            (false, true) => Some((counted(season, "sequel", &[&e0], cons), 1, false)),
            (false, false) => {
                // a split cour: numbering that clearly spans two series entries, one straight
                // after the other (nothing looked past between them)
                let e1 = chain.get(p + 1)?.ok().filter(|m| is_series(e0.format.as_deref()) && is_series(m.format.as_deref()));
                let e1 = e1.filter(|_| chain.skipped_before(p + 1).is_empty());
                let split = match (e0.episodes, e1.as_ref().and_then(|m| known_count(m).map(|l| (m, l)))) {
                    (Some(a), Some((e1, l1))) => {
                        // the season holds at least half of each entry (and two past the
                        // boundary): one stray number past the first entry is no split cour
                        let spans = |base: i64| {
                            let within = lo == base + 1 && hi <= base + a + l1;
                            let first = nums.iter().filter(|&&n| n > base && n <= base + a).count() as i64;
                            let second = nums.iter().filter(|&&n| n > base + a && n <= base + a + l1).count() as i64;
                            within && first * 2 >= a && second >= 2 && second * 2 >= l1
                        };
                        match (spans(0), cons > 0 && spans(cons)) {
                            (true, false) => Some((counted(season, "split", &[&e0, e1], 0), 2, false)),
                            (false, true) => Some((counted(season, "split", &[&e0, e1], cons), 2, false)),
                            _ => None,
                        }
                    }
                    _ => None,
                };
                // the entry and the special AniList files straight after it, the season ending
                // with the special's last episode
                let base = if lo == 1 { 0 } else { cons };
                match (split, e0.episodes) {
                    (Some(s), _) => Some(s),
                    (None, Some(a)) if lo == base + 1 && hi > base + a => {
                        let after = chain.looked_past(p + 1)?;
                        let special = after.first().filter(|m| matches!(m.format.as_deref(), Some("OVA" | "SPECIAL")) && m.episodes == Some(hi - base - a));
                        special.map(|m| (counted(season, "split", &[&e0, m], base), 1, true))
                    }
                    _ => None,
                }
            }
        };
        let Some((row, used, with_special)) = row else {
            stopped = stop(format!("episodes {} don't fit “{}” ({lim0} episodes)", span(lo, hi), e0.title), &mut rows);
            continue;
        };
        // an incomplete season whose next season would fit in the rest of the same entry: the
        // release may split one AniList entry into seasons (Rookhaven's 188 as S01 1-46, S02 …)
        if used == 1 && !with_special {
            let base = row.offset.unwrap_or(0);
            let rest = lim0 - (hi - base);
            if rest > 0 {
                // seasons numbered 1…n each that add up to the entry exactly: they share it,
                // unless the season after this one is the next entry's count too (unclear)
                if let Some(run) = shared_run(regular, season, lim0).filter(|_| base == 0) {
                    if !chain.get(p + 1)?.is_ok_and(|e1| fits(&e1, run[1].1)) {
                        let mut from = 0i64;
                        for &(s, k) in &run {
                            let r = counted_part(s, &e0, k, from + 1, 1);
                            if s == season {
                                rows.push(r);
                            } else {
                                pending.insert(s, r);
                            }
                            from += k;
                        }
                        p += 1;
                        consumed = Some(lim0);
                        continue;
                    }
                }
                if let Some(next) = next {
                    if next[0] == 1 && next[next.len() - 1] <= rest {
                        stopped = stop(
                            format!("season {} could be the rest of “{}” ({rest} episodes left), not the next entry", keys[i + 1], e0.title),
                            &mut rows,
                        );
                        continue;
                    }
                    // the next season is this entry, by its name and its count (Hollin Ferry's two-part
                    // finale before its three-episode 'Afterlight'): this one is something else
                    let nps = keys.get(i + 1).and_then(|k| paths.get(k)).unwrap_or(&no_paths);
                    if complete(next) && fits(&e0, next.len() as i64) && names_arc(&e0, &root, nps) {
                        stopped = stop(format!("season {} is “{}” by its name and count", keys[i + 1], e0.title), &mut rows);
                        continue;
                    }
                }
            }
        }
        consumed = match (consumed, row.official) {
            (Some(c), Some(o)) => Some(c + o),
            _ => None,
        };
        p += used;
        if with_special {
            lp = (p, 1);
        }
        rows.push(row);
    }
    Ok(Counts { seasons: rows, ..Default::default() })
}

/// What the library holds, as matching weighs an entry against it.
struct Shape {
    /// Season 1's whole-numbered episodes.
    first: i64,
    /// Regular seasons.
    seasons: usize,
    /// The regular files' median running time (minutes), where known and the files are much of
    /// a length (a folder of a movie and an OVA has none to speak of).
    minutes: Option<f64>,
    /// Files that aren't OP/ED, specials too.
    files: i64,
    /// What the folder's name says its files are (`OVA`, `MOVIE`), when it says.
    says: Option<&'static str>,
}

fn shape(local: &[LocalEp], name: &str) -> Shape {
    let regular = regular_numbers(local);
    let mut mins: Vec<f64> = local.iter().filter(|e| !e.oped && e.season >= 1).filter_map(|e| e.minutes).collect();
    mins.sort_by(|a, b| a.total_cmp(b));
    let lower = name.to_lowercase();
    let says_word = |ws: &[&str]| lower.split(|c: char| !c.is_alphanumeric()).any(|w| ws.contains(&w));
    let says = if says_word(&["ova", "ovas", "oav", "oad", "oads"]) {
        Some("OVA")
    } else if says_word(&["movie", "movies", "film", "films", "gekijouban"]) {
        Some("MOVIE")
    } else {
        None
    };
    Shape {
        first: regular.get(&1).map_or(0, |v| v.len() as i64),
        seasons: regular.len(),
        minutes: (!mins.is_empty() && mins[mins.len() - 1] <= 1.6 * mins[0]).then(|| mins[mins.len() / 2]),
        files: local.iter().filter(|e| !e.oped).count() as i64,
        says,
    }
}

/// Why an entry plainly isn't the folder's files, if it plainly isn't: they run far longer or
/// shorter than its episodes (two-hour films against a three-minute short), or a folder of
/// specials alone says OVA or movies and the entry is a TV series.
fn contradicts(m: &MediaInfo, s: &Shape) -> Option<String> {
    if let (Some(mins), Some(d)) = (s.minutes, m.duration) {
        let d = d as f64;
        let (long, short) = if mins > d { (mins, d) } else { (d, mins) };
        if long >= 45.0 && long > 2.5 * short {
            return Some(format!("the files run about {} min, “{}”'s episodes {d} min", mins.round(), m.title));
        }
    }
    let format = m.format.as_deref().unwrap_or("?");
    match (s.says, format) {
        (Some("OVA"), "TV" | "TV_SHORT" | "MOVIE") | (Some("MOVIE"), "TV" | "TV_SHORT") if s.seasons == 0 => {
            Some(format!("the folder's name says {}, “{}” is {format}", s.says.unwrap_or_default(), m.title))
        }
        _ => None,
    }
}

/// A TV series (an ONA of more than two episodes counts; one airing with no count yet too).
fn series_entry(format: Option<&str>, episodes: Option<i64>) -> bool {
    match format {
        Some("TV") | Some("TV_SHORT") => true,
        Some("ONA") => episodes.is_none_or(|e| e > 2),
        _ => false,
    }
}

/// The name's top hit can't be the show: a film, OVA or special, or a third of season 1's count,
/// for a season 1 of six or more files (Mossglen Relay's film for its 26 episodes).
fn clearly_wrong(m: &MediaInfo, s: &Shape) -> bool {
    s.first >= 6 && (!series_entry(m.format.as_deref(), m.episodes) || m.episodes.is_some_and(|e| e * 3 < s.first))
}

/// An entry whose count agrees with season 1's: within one (two from a dozen files, or a sixth),
/// a series for three files or more; one airing without a count yet (`airing`) agrees with any
/// series-sized season 1. A music video never does.
fn count_agrees(format: Option<&str>, episodes: Option<i64>, airing: bool, s: &Shape) -> bool {
    let n = s.first;
    match episodes {
        _ if n == 0 || format == Some("MUSIC") => false,
        None if !airing => false,
        Some(e) => (e - n).abs() <= if n < 12 { 1 } else { 2.max(n / 6) } && (n <= 2 || series_entry(format, Some(e))),
        None => n > 2 && series_entry(format, None),
    }
}

/// An entry of what the folder's name says its files are (OVAs, movies), with as many episodes as
/// files.
fn says_and_counts(format: Option<&str>, episodes: Option<i64>, s: &Shape) -> bool {
    let kind = match s.says {
        Some("OVA") => matches!(format, Some("OVA" | "SPECIAL" | "ONA")),
        Some("MOVIE") => format == Some("MOVIE"),
        _ => false,
    };
    kind && episodes == Some(s.files)
}

/// The words of a name worth comparing: lower-case, letters and digits, four or more of them.
fn name_words(s: &str) -> Vec<String> {
    const COMMON: &[&str] = &["season", "part", "movie", "series", "anime", "special", "complete", "collection", "with", "that", "this", "from"];
    s.to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| w.chars().count() >= 4 && !COMMON.contains(w))
        .map(String::from)
        .collect()
}

/// A folder name and an entry's title share a real word, give or take a typo ('Vantorel' and
/// 'Vantorrel', 'quilbarow' and 'Quillbarrow'; spaces aside, 'Smiths' in 'Smith's'). Search engines
/// guess freely; a guess with nothing in common with the folder (Kitsu's 'Petal Hymn' for
/// 'Orvane 3') is no match.
fn shares_word(name: &str, titles: &[&str]) -> bool {
    fn near(a: &str, b: &str) -> bool {
        let (a, b): (Vec<char>, Vec<char>) = (a.chars().collect(), b.chars().collect());
        let allowed = if a.len().max(b.len()) <= 8 { 1 } else { 2 };
        if a.len().abs_diff(b.len()) > allowed {
            return false;
        }
        let mut prev: Vec<usize> = (0..=b.len()).collect();
        for i in 1..=a.len() {
            let mut cur = vec![i; b.len() + 1];
            for j in 1..=b.len() {
                cur[j] = (prev[j] + 1).min(cur[j - 1] + 1).min(prev[j - 1] + usize::from(a[i - 1] != b[j - 1]));
            }
            prev = cur;
        }
        prev[b.len()] <= allowed
    }
    let words = name_words(name);
    titles.iter().any(|t| {
        let squashed: String = t.to_lowercase().chars().filter(|c| c.is_alphanumeric()).collect();
        let theirs = name_words(t);
        words.iter().any(|w| squashed.contains(w.as_str()) || theirs.iter().any(|x| near(w, x)))
            || theirs.iter().any(|x| name.to_lowercase().contains(x.as_str()))
    })
}

/// With more than one season in the library, an entry found by name may be a later one
/// (Kitsu's 'Harrowgate Second Bell' for a folder of its First Bell and Second Bell): back to the first. A
/// prequel made after it (an arc told later) is no earlier season. The earliest entry on the way
/// back that `ok` accepts (the seasons between may be any length; the one chosen must pass the
/// checks the found entry passed), else `m` itself.
fn first_season(src: &dyn MetaSource, m: MediaInfo, s: &Shape, ok: &dyn Fn(&MediaInfo) -> bool) -> Result<MediaInfo, ArtFinderError> {
    if s.seasons < 2 {
        return Ok(m);
    }
    let mut chain = vec![m];
    for _ in 0..4 {
        let cur = chain.last().expect("the chain starts with m");
        let prev = cur
            .relations
            .iter()
            .find(|r| r.relation == "PREQUEL" && r.media_type.as_deref() != Some("MANGA") && series_entry(r.format.as_deref(), r.episodes))
            .map(|r| r.id);
        match prev {
            Some(id) => match src.media(id)? {
                Some(p) if p.year.zip(cur.year).is_some_and(|(p, c)| p > c) => break,
                Some(p) => chain.push(p),
                None => break,
            },
            None => break,
        }
    }
    let at = chain.iter().rposition(ok).unwrap_or(0);
    Ok(chain.swap_remove(at))
}

/// An entry that may stand for season 1: released, not contradicted by the files, and with a
/// count that agrees with season 1 (or with what the folder says its files are).
fn fits_first(m: &MediaInfo, s: &Shape) -> bool {
    m.status.as_deref() != Some("NOT_YET_RELEASED")
        && contradicts(m, s).is_none()
        && (count_agrees(m.format.as_deref(), m.episodes, releasing(m), s) || says_and_counts(m.format.as_deref(), m.episodes, s))
}

/// A better fit than the name's top hit (`not`) among the search's results, in AniList's order:
/// an entry whose count agrees with season 1 (or of what the folder says its files are, as many
/// as them), that shares a word with the name and that the files don't contradict. A name with
/// a bracketed other title ('Mirelle's Almanac (The Clockwork Gardener)', which AniList's search finds
/// nothing for) is searched again without it, then as it.
fn better_fit(src: &dyn MetaSource, name: &str, not: i64, s: &Shape) -> Result<Option<MediaInfo>, ArtFinderError> {
    let mut queries = vec![name.to_string()];
    if let (Some(a), Some(b)) = (name.find('('), name.rfind(')')) {
        if a < b {
            for q in [format!("{} {}", &name[..a], &name[b + 1..]), name[a + 1..b].to_string()] {
                let q = q.split_whitespace().collect::<Vec<_>>().join(" ");
                if q.chars().count() >= 3 && !queries.contains(&q) {
                    queries.push(q);
                }
            }
        }
    }
    let mut fetched = 0;
    for q in &queries {
        for c in src.search_entries(q)? {
            let agrees = count_agrees(c.format.as_deref(), c.episodes, false, s) || says_and_counts(c.format.as_deref(), c.episodes, s);
            if c.anilist_id == not || c.episodes.is_none() || !agrees || !shares_word(name, &[c.title.as_str(), c.romaji.as_deref().unwrap_or_default()]) {
                continue;
            }
            fetched += 1;
            let released = |m: &MediaInfo| m.status.as_deref() != Some("NOT_YET_RELEASED");
            if let Some(found) = src.media(c.anilist_id)?.filter(|m| released(m) && contradicts(m, s).is_none()) {
                // never back to the hit that was turned down, nor to one that wouldn't do
                return Ok(Some(first_season(src, found, s, &|m| m.id != not && fits_first(m, s))?));
            }
            if fetched >= 3 {
                return Ok(None);
            }
        }
    }
    Ok(None)
}

/// The root entry, and the matched entry when it is not the name's plain search hit (see [`root_of`]).
type Root = (MediaInfo, Option<i64>);
/// Why there is no root: the outcome (`miss`, `no_anilist`, …) and the reason shown.
type Refusal = (&'static str, String);

/// The AniList match and its root entry, or why there is none (`Err(Ok(reason))`). A pinned
/// entry (`titles.anilist_pin`, "Fix this show") is the match, whatever the name searches to
/// and wherever the poster came from. The second value is the entry when the match is not the
/// name's plain search hit (a better fit among the results, or Kitsu's, or AniList's for a
/// poster from elsewhere): the art follows it. A hit the files plainly contradict (see
/// [`contradicts`]) is no match: no synopsis is better than another show's.
fn root_of(
    src: &dyn MetaSource,
    name: &str,
    art_source: Option<&str>,
    art_choice: i64,
    pin: Option<i64>,
    local: &[LocalEp],
) -> Result<Result<Root, Refusal>, ArtFinderError> {
    if let Some(id) = pin {
        return match src.media(id)? {
            Some(m) => Ok(Ok((m, None))),
            None => Ok(Err(("miss", format!("the pinned AniList entry {id} was not found")))),
        };
    }
    let anilist_art = art_source == Some("anilist");
    // the cover switcher's choice (before "Fix this show") is the user's: as it was
    if anilist_art && art_choice > 0 {
        let Some(root_id) = src.anilist_match(name, art_choice)? else {
            return Ok(Err(("miss", "AniList has no match for the name".into())));
        };
        return match src.media(root_id)? {
            Some(m) => Ok(Ok((m, None))),
            None => Ok(Err(("miss", format!("AniList entry {root_id} not found")))),
        };
    }
    let s = shape(local, name);
    let top = match src.anilist_match(name, 0)? {
        Some(id) => src.media(id)?,
        None => None,
    };
    // why the top hit plainly can't be the files, if it can't (one merely `clearly_wrong` may
    // still be: a season numbered straight through several entries)
    let unfit = top.as_ref().and_then(|m| contradicts(m, &s));
    if let Some(m) = &top {
        // a poster from elsewhere means the name once found nothing: its hit must fit the files
        let trusted = unfit.is_none() && if anilist_art { !clearly_wrong(m, &s) } else { count_agrees(m.format.as_deref(), m.episodes, releasing(m), &s) };
        if trusted {
            // a later season, for a library that holds the ones before (a franchise's folder
            // found 'Second Season'; a search that now ranks the third season first): back to
            // the earliest on the way back that fits season 1 (a short prologue before the first
            // season that does fit is passed over, not a reason to stay where the search landed)
            let later = m.relations.iter().any(|r| r.relation == "PREQUEL" && r.media_type.as_deref() != Some("MANGA") && series_entry(r.format.as_deref(), r.episodes));
            if s.seasons >= 2 && (later || !count_agrees(m.format.as_deref(), m.episodes, releasing(m), &s)) {
                let fits_one = |e: &MediaInfo| count_agrees(e.format.as_deref(), e.episodes, releasing(e), &s) && contradicts(e, &s).is_none();
                let back = first_season(src, m.clone(), &s, &fits_one)?;
                if back.id != m.id && fits_one(&back) {
                    let id = back.id;
                    return Ok(Ok((back, Some(id))));
                }
            }
            return Ok(Ok((m.clone(), (!anilist_art).then_some(m.id))));
        }
    }
    // the name's top hit doesn't do, or there is none (a bracketed other title can hide it)
    if let Some(root) = better_fit(src, name, top.as_ref().map_or(-1, |m| m.id), &s)? {
        let id = root.id;
        return Ok(Ok((root, Some(id))));
    }
    // Kitsu forgives spellings AniList doesn't; its guess must fit the files too
    if top.is_none() || !anilist_art || unfit.is_some() || top.as_ref().is_some_and(|m| clearly_wrong(m, &s)) {
        if let Some((id, kitsu_title)) = src.kitsu_anilist(name)? {
            let found = src.media(id)?.filter(|m| {
                count_agrees(m.format.as_deref(), m.episodes, releasing(m), &s)
                    && shares_word(name, &[kitsu_title.as_str(), m.title.as_str()])
                    && contradicts(m, &s).is_none()
            });
            if let Some(found) = found {
                let turned_down = top.as_ref().filter(|_| unfit.is_some()).map(|m| m.id);
                let root = first_season(src, found, &s, &|m| Some(m.id) != turned_down && fits_first(m, &s))?;
                let id = root.id;
                return Ok(Ok((root, Some(id))));
            }
        }
    }
    match (top, unfit) {
        (Some(m), None) if anilist_art => Ok(Ok((m, None))),
        (Some(_), Some(why)) if anilist_art => Ok(Err(("miss", format!("AniList's match for the name doesn't fit the files: {why}")))),
        _ if !anilist_art => Ok(Err(("no_anilist", "the poster isn't from AniList, and no AniList entry the name finds fits the files".into()))),
        _ => Ok(Err(("miss", "AniList has no match for the name".into()))),
    }
}

/// Each regular season's median file running time (minutes), where known.
fn season_minutes(local: &[LocalEp]) -> BTreeMap<i64, f64> {
    let mut by: BTreeMap<i64, Vec<f64>> = BTreeMap::new();
    for e in local.iter().filter(|e| !e.oped && e.season >= 1) {
        if let Some(m) = e.minutes {
            by.entry(e.season).or_default().push(m);
        }
    }
    by.into_iter()
        .map(|(s, mut v)| {
            v.sort_by(|a, b| a.total_cmp(b));
            let n = v.len();
            (s, if n % 2 == 1 { v[n / 2] } else { (v[n / 2 - 1] + v[n / 2]) / 2.0 })
        })
        .collect()
}

/// Each regular season's file paths, one per line (folder and file names say which arc a season is).
fn season_paths(local: &[LocalEp]) -> BTreeMap<i64, String> {
    let mut paths: BTreeMap<i64, String> = BTreeMap::new();
    for e in local.iter().filter(|e| !e.oped && e.season >= 1) {
        let p = paths.entry(e.season).or_default();
        p.push_str(&e.path);
        p.push('\n');
    }
    paths
}

fn regular_numbers(local: &[LocalEp]) -> BTreeMap<i64, Vec<i64>> {
    let mut by: BTreeMap<i64, Vec<&LocalEp>> = BTreeMap::new();
    for e in local.iter().filter(|e| !e.oped && e.season >= 1) {
        by.entry(e.season).or_default().push(e);
    }
    // a tab of its own for a second specials folder ('Movies' beside 'Specials': the scanner
    // gives it the next season's number) is no season of the show
    let specials_folder = |e: &&LocalEp| {
        Path::new(&e.path).parent().and_then(|d| d.file_name()).is_some_and(|d| crate::parser::season_from_folder(&d.to_string_lossy()) == Some(0))
    };
    // (a title of nothing but such folders keeps them: a film collection's 'Movies')
    if by.values().any(|eps| !eps.iter().all(specials_folder)) {
        by.retain(|_, eps| !eps.iter().all(specials_folder));
    }
    by.iter().map(|(s, eps)| (*s, season_numbers(eps))).collect()
}

/// Counts alone (for titles whose titles mapping predates them): AniList only, no Kitsu.
pub(crate) fn evaluate_counts(
    src: &dyn MetaSource,
    name: &str,
    art_source: Option<&str>,
    art_choice: i64,
    pin: Option<i64>,
    local: &[LocalEp],
) -> Result<Counts, ArtFinderError> {
    let regular = regular_numbers(local);
    let root = match root_of(src, name, art_source, art_choice, pin, local)? {
        Ok((m, _)) => m,
        Err((_, reason)) => {
            return Ok(Counts { seasons: regular.keys().map(|&s| CountRow::refused(s, reason.clone())).collect(), ..Default::default() });
        }
    };
    let abs = absolute_plan(&regular, &root);
    let mut chain = Chain::new(src, root.clone());
    Ok(count_plan(&regular, &season_paths(local), &season_minutes(local), abs.as_deref(), pin.is_some(), &mut chain)?.with_about(&root, &chain))
}

// ------------------------------------------------------------------------- season shift --

/// Episodes `first..` of local season `season` are season `season + 1`'s, numbered
/// `n - offset`. A folder of one release numbered straight through two seasons, beside another
/// release's file marked with the second season: a cooking show's `- 11` … `- 19` and
/// `S02E10`, which AniList's 10-episode first season shows to be season 2's 1 … 9.
#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize, serde::Deserialize)]
pub(crate) struct SeasonShift {
    pub season: i64,
    pub first: i64,
    pub offset: i64,
}

impl SeasonShift {
    /// Where an episode is shown: (season, number, end).
    pub fn apply(&self, season: i64, number: f64, end: Option<f64>, oped: bool) -> (i64, f64, Option<f64>) {
        if oped || season != self.season || number < self.first as f64 {
            return (season, number, end);
        }
        let o = self.offset as f64;
        (season + 1, number - o, end.map(|e| e - o))
    }

    fn local(&self, e: &LocalEp) -> LocalEp {
        let (season, number, end) = self.apply(e.season, e.number, e.end, e.oped);
        LocalEp { season, number, end, ..e.clone() }
    }
}

/// The shift a title's count mapping calls for, if any (see [`SeasonShift`]): a season counted
/// as a split of two AniList entries, the next local season holding only numbers the moved
/// files don't (and none past the second entry's count), and not mapped to some other entry.
/// Cour splits with no next season, or with a real one (a rowing drama's own season 2, from 1),
/// stay as they are.
pub(crate) fn season_shift(counts: &Counts, local: &[LocalEp]) -> Option<SeasonShift> {
    let regular = regular_numbers(local);
    for c in counts.seasons.iter().filter(|c| c.kind == "split") {
        let Some([_, second]) = c.parts.as_array().map(Vec::as_slice) else { continue };
        let (Some(first), Some(id)) = (second["first"].as_i64(), second["anilist_id"].as_i64()) else { continue };
        let (Some(mine), Some(next)) = (regular.get(&c.season), regular.get(&(c.season + 1))) else { continue };
        let elsewhere = counts.seasons.iter().any(|x| x.season == c.season + 1 && x.kind != "refused" && x.anilist_id != Some(id));
        let offset = first - 1;
        let moved: Vec<i64> = mine.iter().filter(|&&n| n >= first).map(|n| n - offset).collect();
        // a two-episode file across the split (12-13) can't be shown in either season alone
        let straddles = local
            .iter()
            .any(|e| !e.oped && e.season == c.season && e.number < first as f64 && e.end.is_some_and(|x| x >= first as f64));
        if elsewhere || straddles || offset < 1 || moved.is_empty() || moved.iter().any(|n| next.contains(n)) {
            continue;
        }
        if second["episodes"].as_i64().is_some_and(|total| moved.iter().chain(next).any(|&n| n > total)) {
            continue;
        }
        return Some(SeasonShift { season: c.season, first, offset });
    }
    None
}

/// A title's episodes as matching should see them, shifted.
pub(crate) fn shifted(local: &[LocalEp], shift: &SeasonShift) -> Vec<LocalEp> {
    local.iter().map(|e| shift.local(e)).collect()
}

/// The stored shift of a title (`online_title_state.season_shift`), if any.
pub(crate) fn season_shift_for(conn: &rusqlite::Connection, title_id: i64) -> Option<SeasonShift> {
    let raw: Option<String> = conn
        .query_row(
            "SELECT s.season_shift FROM online_title_state s JOIN titles t ON t.id = s.title_id AND t.path_key = s.title_path_key
             WHERE s.title_id = ?1",
            [title_id],
            |r| r.get(0),
        )
        .ok()
        .flatten();
    serde_json::from_str(&raw?).ok()
}

/// Every title's stored shift ([`season_shift_for`], all at once).
pub(crate) fn all_season_shifts(conn: &rusqlite::Connection) -> HashMap<i64, SeasonShift> {
    let Ok(mut stmt) = conn.prepare(
        "SELECT s.title_id, s.season_shift FROM online_title_state s JOIN titles t ON t.id = s.title_id AND t.path_key = s.title_path_key
         WHERE s.season_shift IS NOT NULL",
    ) else {
        return HashMap::new();
    };
    let rows = stmt.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)));
    rows.into_iter()
        .flatten()
        .flatten()
        .filter_map(|(id, raw)| Some((id, serde_json::from_str(&raw).ok()?)))
        .collect()
}

// ------------------------------------------------------------------------------ evaluate --

/// One `online_season_map` row.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct SeasonRow {
    pub season: i64,
    pub kind: &'static str,
    pub reason: Option<String>,
    pub anilist_id: Option<i64>,
    pub mal_id: Option<i64>,
    pub episodes_official: Option<i64>,
    pub airing: bool,
    pub next_episode: Option<i64>,
    pub number_offset: Option<i64>,
    pub parts: Value,
    pub titles_source: Option<&'static str>,
    pub titles_note: Option<String>,
}

impl SeasonRow {
    fn refused(season: i64, reason: String) -> Self {
        SeasonRow {
            season,
            kind: "refused",
            reason: Some(reason),
            anilist_id: None,
            mal_id: None,
            episodes_official: None,
            airing: false,
            next_episode: None,
            number_offset: None,
            parts: Value::Null,
            titles_source: None,
            titles_note: None,
        }
    }
}

/// One `online_episode_titles` row.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct TitleRow {
    pub season: i64,
    pub number: i64,
    pub title: String,
    pub source_ref: String,
}

#[derive(Debug, Clone)]
pub(crate) struct Evaluation {
    pub seasons: Vec<SeasonRow>,
    pub titles: Vec<TitleRow>,
    /// `mapped` (every season), `partial`, `refused`, `miss` (no AniList match), `no_anilist`.
    pub outcome: &'static str,
    /// Unix seconds of the next look, `None` for "only when the episodes change".
    pub retry_after: Option<i64>,
    pub log: Value,
    /// The count-only mapping (episode tracker).
    pub counts: Counts,
}

fn parts_json(plan: &SeasonPlan) -> Value {
    Value::Array(
        plan.parts
            .iter()
            .map(|p| {
                json!({
                    "anilist_id": p.media.id, "mal_id": p.media.id_mal, "title": p.media.title,
                    "episodes": p.media.episodes, "status": p.media.status, "next_episode": p.media.next_airing_episode,
                    "first": p.first, "last": p.last, "offset": p.offset,
                    "bundle": (p.bundle > 1).then_some(p.bundle),
                })
            })
            .collect(),
    )
}

/// Map a title's seasons and collect its titles. Network errors pass through (nothing is
/// recorded for them).
pub(crate) fn evaluate(
    src: &dyn MetaSource,
    name: &str,
    art_source: Option<&str>,
    art_choice: i64,
    pin: Option<i64>,
    local: &[LocalEp],
    now: i64,
) -> Result<Evaluation, ArtFinderError> {
    // seasons with anything but OP/ED in them
    let mut by_season: BTreeMap<i64, Vec<&LocalEp>> = BTreeMap::new();
    for e in local.iter().filter(|e| !e.oped) {
        by_season.entry(e.season).or_default().push(e);
    }
    let regular = regular_numbers(local);
    let (root, auto_root) = match root_of(src, name, art_source, art_choice, pin, local)? {
        Ok(found) => found,
        Err((outcome, reason)) => {
            return Ok(Evaluation {
                seasons: by_season.keys().map(|&s| SeasonRow::refused(s, reason.clone())).collect(),
                titles: Vec::new(),
                outcome,
                // a poster from elsewhere: the art changing changes the signature
                retry_after: if outcome == "no_anilist" { None } else { Some(now + RETRY_SECS) },
                log: json!({ "outcome": outcome, "reason": reason }),
                counts: Counts { seasons: regular.keys().map(|&s| CountRow::refused(s, reason.clone())).collect(), ..Default::default() },
            });
        }
    };
    let mut chain = Chain::new(src, root.clone());
    let abs = absolute_plan(&regular, &root);
    let paths = season_paths(local);
    let minutes = season_minutes(local);
    let mut decisions: Vec<Decision> = match abs.clone() {
        Some(plans) => plans.into_iter().map(Decision::Mapped).collect(),
        None => {
            let zeros: HashSet<i64> = local.iter().filter(|e| !e.oped && e.season >= 1 && e.number == 0.0 && e.end.is_none()).map(|e| e.season).collect();
            sequel_plan(&regular, &paths, &zeros, &minutes, pin.is_some(), &mut chain)?
        }
    };
    let counts = count_plan(&regular, &paths, &minutes, abs.as_deref(), pin.is_some(), &mut chain)?.with_about(&root, &chain);
    if let Some(eps) = by_season.get(&0) {
        let season_ids: HashSet<i64> = decisions
            .iter()
            .filter_map(|d| if let Decision::Mapped(p) = d { Some(p.parts.iter().map(|x| x.media.id)) } else { None })
            .flatten()
            .chain(chain.entries.iter().map(|m| m.id))
            .collect();
        decisions.insert(
            0,
            match specials_plan(eps, &chain.seen, &season_ids) {
                Ok(p) => Decision::Mapped(p),
                Err(reason) => Decision::Refused { season: 0, reason },
            },
        );
    }
    // every season gets a decision (an absolute plan skips seasons without whole numbers)
    for &s in by_season.keys() {
        let has = decisions.iter().any(|d| match d {
            Decision::Mapped(p) => p.season == s,
            Decision::Refused { season, .. } => *season == s,
        });
        if !has {
            decisions.push(Decision::Refused { season: s, reason: "no whole-numbered episodes".into() });
        }
    }
    decisions.sort_by_key(|d| match d {
        Decision::Mapped(p) => p.season,
        Decision::Refused { season, .. } => *season,
    });
    // Kitsu's lists for every entry a season maps to (`raw`: as Kitsu has them, before
    // MyAnimeList's names)
    let mut lists: Lists = HashMap::new();
    let mut raw: Lists = HashMap::new();
    let mut mal_of: HashMap<i64, i64> = HashMap::new();
    let mapped_parts = || decisions.iter().filter_map(|d| if let Decision::Mapped(p) = d { Some(p.parts.iter()) } else { None }).flatten();
    // each entry's episodes over every part that uses it (seasons sharing one entry)
    let mut wanted: HashMap<i64, BTreeSet<i64>> = HashMap::new();
    for part in mapped_parts() {
        wanted.entry(part.media.id).or_default().extend(part_episodes(part));
    }
    for part in mapped_parts() {
        if let Some(m) = part.media.id_mal {
            mal_of.insert(part.media.id, m);
        }
        if let std::collections::hash_map::Entry::Vacant(slot) = lists.entry(part.media.id) {
            let l = src.kitsu_episodes(part.media.id, part.media.id_mal)?;
            raw.insert(part.media.id, l.clone());
            slot.insert(with_mal_names(src, part, &wanted[&part.media.id], l)?);
        }
    }
    // lists that repeat each other may be Kitsu's error alone (a second season
    // listed with the first's names in other words): MyAnimeList's for the same entries
    // instead, where it has them
    let mut copied = copied_lists(&lists);
    if !copied.is_empty() {
        let mut ids: Vec<i64> = copied.keys().copied().collect();
        ids.sort_unstable();
        for id in ids {
            let Some(&mal) = mal_of.get(&id) else { continue };
            if lists.get(&id).and_then(|l| l.as_ref()).is_some_and(|l| l.kitsu_id.starts_with("mal:")) {
                continue;
            }
            match src.mal_episodes(mal) {
                Ok(Some(eps)) if !eps.is_empty() => {
                    lists.insert(id, Some(ProviderList { kitsu_id: format!("mal:{mal}"), episode_count: None, episodes: eps }));
                }
                Err(e) if e.0 == "cancelled" => return Err(e),
                _ => {}
            }
        }
        copied = copied_lists(&lists);
    }
    let mut seasons = Vec::new();
    let mut titles = Vec::new();
    let mut log_seasons = Vec::new();
    let mut airing_any = false;
    let mut retry = false;
    for d in decisions {
        let plan = match d {
            Decision::Refused { season, reason } => {
                log_seasons.push(json!({ "season": season, "kind": "refused", "reason": reason }));
                seasons.push(SeasonRow::refused(season, reason));
                retry = true;
                continue;
            }
            Decision::Mapped(plan) => plan,
        };
        let eps = &by_season[&plan.season];
        let mut problem =
            plan.parts.iter().find_map(|p| copied.get(&p.media.id).cloned().or_else(|| list_problem(p, lists.get(&p.media.id).and_then(|l| l.as_ref()))));
        // Kitsu may list a season's entries as one: that list names the season instead
        let whole = if problem.is_some() { whole_list(src, &plan, &raw)? } else { None };
        if whole.is_some() {
            problem = None;
        }
        let (names, nlists) = match &whole {
            Some((wp, wl)) => (wp, wl),
            None => (&plan, &lists),
        };
        let check = if problem.is_none() { check_titles(names, eps, nlists) } else { TitleCheck::default() };
        let mut log = json!({
            "season": plan.season, "kind": plan.kind.as_str(), "parts": parts_json(&plan),
            "check": { "checked": check.checked, "agree": check.agree, "shift": check.shift.map(|(d, k)| json!([d, k])) },
        });
        if !plan.outliers.is_empty() {
            log["outliers"] = json!(plan.outliers);
        }
        if let Some(reason) = veto(&check, plan.kind == Kind::Specials) {
            log["kind"] = json!("refused");
            log["reason"] = json!(reason);
            log["was"] = json!(plan.kind.as_str());
            log_seasons.push(log);
            seasons.push(SeasonRow::refused(plan.season, reason));
            retry = true;
            continue;
        }
        let mut filled = 0usize;
        // owned episodes the mapping places but no list names: looked at again later
        let mut unnamed = 0usize;
        if problem.is_none() {
            for e in eps.iter() {
                let Some(n) = e.single() else { continue };
                let Some((part, k)) = names.locate(n) else { continue };
                let Some(list) = nlists.get(&part.media.id).and_then(|l| l.as_ref()) else { continue };
                let Some(title) = name_in(list, part, k) else {
                    unnamed += 1;
                    continue;
                };
                let ep = if part.bundle > 1 { format!("{}-{}", (k - 1) * part.bundle + 1, k * part.bundle) } else { k.to_string() };
                let source_ref = if list.kitsu_id.starts_with("mal:") { format!("{}#{ep}", list.kitsu_id) } else { format!("kitsu:{}#{ep}", list.kitsu_id) };
                titles.push(TitleRow { season: plan.season, number: n, title, source_ref });
                filled += 1;
            }
        }
        let airing = plan.parts.iter().any(|p| releasing(&p.media));
        airing_any |= airing;
        let official: Option<i64> = plan.parts.iter().map(|p| p.media.episodes).sum();
        let note = problem.clone().or_else(|| (filled == 0).then(|| "Kitsu has no usable titles for these episodes".to_string()));
        retry |= note.is_some() || unnamed > 0;
        log["titles"] = json!(filled);
        if unnamed > 0 {
            log["unnamed"] = json!(unnamed);
        }
        if let Some(n) = &note {
            log["titles_note"] = json!(n);
        }
        log_seasons.push(log);
        seasons.push(SeasonRow {
            season: plan.season,
            kind: plan.kind.as_str(),
            reason: None,
            anilist_id: Some(plan.parts[0].media.id),
            mal_id: plan.parts[0].media.id_mal,
            episodes_official: official,
            airing,
            next_episode: plan.parts.last().and_then(|p| p.media.next_airing_episode),
            number_offset: Some(plan.parts[0].offset),
            parts: parts_json(&plan),
            titles_source: (filled > 0).then_some(SOURCE),
            titles_note: note,
        });
    }
    let mapped = seasons.iter().filter(|s| s.kind != "refused").count();
    let outcome = match mapped {
        0 => "refused",
        m if m == seasons.len() => "mapped",
        _ => "partial",
    };
    let retry_after = if airing_any {
        Some(now + AIRING_RETRY_SECS)
    } else if retry {
        Some(now + RETRY_SECS)
    } else {
        None
    };
    let counts_log: Vec<Value> = counts
        .seasons
        .iter()
        .map(|c| json!({ "season": c.season, "kind": c.kind, "reason": c.reason, "official": c.official, "aired": c.aired, "offset": c.offset, "anilist_id": c.anilist_id }))
        .collect();
    let log = json!({
        "outcome": outcome, "anilist_id": root.id, "anilist_title": root.title, "auto_root": auto_root, "seasons": log_seasons, "titles": titles.len(),
        "counts": counts_log, "title_count": { "kind": counts.title.kind, "reason": counts.title.reason, "official": counts.title.official },
    });
    Ok(Evaluation { seasons, titles, outcome, retry_after, log, counts })
}

// --------------------------------------------------------------------------- the queue --

/// A title due for a look.
#[derive(Debug, Clone)]
pub(crate) struct Job {
    pub title_id: i64,
    pub name: String,
    pub path_key: String,
    pub art_source: Option<String>,
    pub art_choice: i64,
    /// The pinned AniList entry ("Fix this show"), which overrides the name match.
    pub pin: Option<i64>,
    /// What the decision depends on locally: the poster's match (or the pin) and the episode set.
    pub sig: String,
    /// Only the counts are out of date ([`COUNTS_VERSION`]): AniList only, titles untouched.
    pub counts_only: bool,
}

pub(crate) fn now_unix() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

/// The next title to look at (recently watched first) and how many are due. Titles whose
/// poster lookup hasn't finished wait for it.
pub(crate) fn next_due(conn: &rusqlite::Connection, now: i64) -> Result<(Option<Job>, i64), String> {
    let all = all_due(conn, now)?;
    let due = all.len() as i64;
    Ok((all.into_iter().next(), due))
}

/// Every title due for a look, in queue order.
fn all_due(conn: &rusqlite::Connection, now: i64) -> Result<Vec<Job>, String> {
    let mut stmt = conn
        .prepare(
            "SELECT t.id, t.name, t.path_key, t.art_source, t.art_choice,
                    (SELECT COUNT(*) || ':' || TOTAL(e.season * 100003.0 + e.episode_number * 7.0 + COALESCE(e.episode_end, 0))
                            || ':' || SUM(CASE WHEN e.kind = 'oped' THEN 1 ELSE 0 END)
                     FROM episodes e WHERE e.title_id = t.id),
                    s.title_path_key, s.episodes_sig, s.retry_at, s.counts_version, t.anilist_pin
             FROM titles t LEFT JOIN online_title_state s ON s.title_id = t.id
             WHERE (t.art_source IS NOT NULL AND t.art_source != '') OR t.anilist_pin IS NOT NULL
             -- a title requeued on its own (a pin, see `requeue_one`) goes first, then those
             -- requeued with the rest (the settings button, a one-time sweep)
             ORDER BY (s.retry_at < 0) DESC, (s.retry_at = 0) DESC,
                      (SELECT MAX(last_played_at) FROM episodes WHERE title_id = t.id) DESC NULLS LAST, t.id",
        )
        .map_err(|e| e.to_string())?;
    let rows = stmt
        .query_map([], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, Option<String>>(3)?,
                r.get::<_, i64>(4)?,
                r.get::<_, Option<String>>(5)?,
                r.get::<_, Option<String>>(6)?,
                r.get::<_, Option<String>>(7)?,
                r.get::<_, Option<i64>>(8)?,
                r.get::<_, Option<i64>>(9)?,
                r.get::<_, Option<i64>>(10)?,
            ))
        })
        .map_err(|e| e.to_string())?;
    let mut out = Vec::new();
    for row in rows.flatten() {
        let (id, name, path_key, art_source, art_choice, eps, s_path, s_sig, retry_at, counts_version, pin) = row;
        // a pin replaces the poster's match in the signature: pinning, unpinning or pinning
        // another entry makes the title due at once, and the cover switcher's choice no longer
        // counts while it is pinned
        let sig = match pin {
            Some(p) => format!("pin:{p}|{}", eps.unwrap_or_default()),
            None => format!("{}|{}|{}", art_source.as_deref().unwrap_or(""), art_choice, eps.unwrap_or_default()),
        };
        let is_due = s_path.as_deref() != Some(path_key.as_str()) || s_sig.as_deref() != Some(sig.as_str()) || retry_at.is_some_and(|t| t <= now);
        let counts_due = counts_version.is_none_or(|v| v < COUNTS_VERSION);
        if is_due || counts_due {
            out.push(Job { title_id: id, name, path_key, art_source, art_choice, pin, sig, counts_only: !is_due });
        }
    }
    Ok(out)
}

/// Replace a title's rows with an evaluation's, in one transaction.
pub(crate) fn store(db: &Db, job: &Job, ev: &Evaluation, shift: Option<&SeasonShift>) -> Result<(), String> {
    let mut conn = db.conn()?;
    let tx = conn.transaction().map_err(|e| e.to_string())?;
    let at = crate::db::now_iso();
    let e = |e: rusqlite::Error| e.to_string();
    tx.execute("DELETE FROM online_episode_titles WHERE title_id = ?1", [job.title_id]).map_err(e)?;
    tx.execute("DELETE FROM online_season_map WHERE title_id = ?1", [job.title_id]).map_err(e)?;
    for t in &ev.titles {
        tx.execute(
            "INSERT OR REPLACE INTO online_episode_titles(title_id, title_path_key, season, episode_number, title, source, source_ref, fetched_at)
             VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            rusqlite::params![job.title_id, job.path_key, t.season, t.number, t.title, SOURCE, t.source_ref, at],
        )
        .map_err(e)?;
    }
    for s in &ev.seasons {
        tx.execute(
            "INSERT OR REPLACE INTO online_season_map(title_id, title_path_key, season, kind, reason, anilist_id, mal_id,
                episodes_official, airing, next_episode, number_offset, parts, titles_source, titles_note, fetched_at)
             VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15)",
            rusqlite::params![
                job.title_id,
                job.path_key,
                s.season,
                s.kind,
                s.reason,
                s.anilist_id,
                s.mal_id,
                s.episodes_official,
                s.airing as i64,
                s.next_episode,
                s.number_offset,
                if s.parts.is_null() { None } else { Some(s.parts.to_string()) },
                s.titles_source,
                s.titles_note,
                at
            ],
        )
        .map_err(e)?;
    }
    tx.execute(
        "INSERT OR REPLACE INTO online_title_state(title_id, title_path_key, episodes_sig, outcome, titles_filled, decisions, checked_at, retry_at)
         VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        rusqlite::params![job.title_id, job.path_key, job.sig, ev.outcome, ev.titles.len() as i64, ev.log.to_string(), at, ev.retry_after],
    )
    .map_err(e)?;
    write_counts(&tx, job, &ev.counts, &at)?;
    tx.execute(
        "UPDATE online_title_state SET season_shift = ?2 WHERE title_id = ?1",
        rusqlite::params![job.title_id, shift.map(|s| json!(s).to_string())],
    )
    .map_err(e)?;
    tx.commit().map_err(|e| e.to_string())
}

/// Write a title's count mapping into its season rows and state row (both must exist; a
/// season without a row, OP/ED only, has nothing to count).
fn write_counts(tx: &rusqlite::Connection, job: &Job, counts: &Counts, at: &str) -> Result<(), String> {
    let e = |e: rusqlite::Error| e.to_string();
    tx.execute(
        "UPDATE online_season_map SET count_kind = NULL, count_reason = NULL, count_anilist_id = NULL, count_mal_id = NULL,
            count_official = NULL, count_aired = NULL, count_airing = NULL, count_offset = NULL, count_parts = NULL
         WHERE title_id = ?1",
        [job.title_id],
    )
    .map_err(e)?;
    for c in &counts.seasons {
        tx.execute(
            "INSERT INTO online_season_map(title_id, title_path_key, season, kind, reason, fetched_at)
             VALUES(?1, ?2, ?3, 'refused', 'not looked at for titles yet', ?4)
             ON CONFLICT(title_id, season) DO NOTHING",
            rusqlite::params![job.title_id, job.path_key, c.season, at],
        )
        .map_err(e)?;
        tx.execute(
            "UPDATE online_season_map SET count_kind = ?3, count_reason = ?4, count_anilist_id = ?5, count_mal_id = ?6,
                count_official = ?7, count_aired = ?8, count_airing = ?9, count_offset = ?10, count_parts = ?11
             WHERE title_id = ?1 AND season = ?2",
            rusqlite::params![
                job.title_id,
                c.season,
                c.kind,
                c.reason,
                c.anilist_id,
                c.mal_id,
                c.official,
                c.aired,
                c.airing as i64,
                c.offset,
                if c.parts.is_null() { None } else { Some(c.parts.to_string()) }
            ],
        )
        .map_err(e)?;
    }
    let t = &counts.title;
    tx.execute(
        "UPDATE online_title_state SET counts_version = ?2, count_kind = ?3, count_reason = ?4, count_anilist_id = ?5,
            count_mal_id = ?6, count_official = ?7, count_aired = ?8, count_airing = ?9, about_anilist_id = ?10
         WHERE title_id = ?1",
        rusqlite::params![job.title_id, COUNTS_VERSION, t.kind, t.reason, t.anilist_id, t.mal_id, t.official, t.aired, t.airing as i64, counts.root],
    )
    .map_err(e)?;
    crate::about::store(tx, &counts.fetched, at)
}

/// Store counts alone (a counts-only look); the titles mapping stays as it was.
pub(crate) fn store_counts(db: &Db, job: &Job, counts: &Counts) -> Result<(), String> {
    let mut conn = db.conn()?;
    let tx = conn.transaction().map_err(|e| e.to_string())?;
    write_counts(&tx, job, counts, &crate::db::now_iso())?;
    tx.commit().map_err(|e| e.to_string())
}

/// Network errors on one title, in a row, after which it is set aside ([`set_aside`]).
pub const FAIL_LIMIT: u32 = 3;
/// How long a title that kept failing waits before its next try.
pub const SET_ASIDE_SECS: i64 = 24 * 3600;

/// Record that a title kept failing (outcome `error`), so it stops holding up the queue: it
/// is tried again after [`SET_ASIDE_SECS`]. What it had stored before stays.
pub(crate) fn set_aside(db: &Db, job: &Job, why: &str) -> Result<(), String> {
    let conn = db.conn()?;
    // an upsert: what the title had (its counts too) stays; the retry a day later is a full
    // look, which works the counts out again
    conn.execute(
        "INSERT INTO online_title_state(title_id, title_path_key, episodes_sig, outcome, titles_filled, decisions, checked_at, retry_at, counts_version)
         VALUES(?1, ?2, ?3, 'error', 0, ?4, ?5, ?6, ?7)
         ON CONFLICT(title_id) DO UPDATE SET title_path_key = excluded.title_path_key, episodes_sig = excluded.episodes_sig,
            outcome = 'error', decisions = excluded.decisions, checked_at = excluded.checked_at, retry_at = excluded.retry_at,
            counts_version = excluded.counts_version",
        rusqlite::params![
            job.title_id,
            job.path_key,
            job.sig,
            json!({ "outcome": "error", "reason": why }).to_string(),
            crate::db::now_iso(),
            now_unix() + SET_ASIDE_SECS,
            COUNTS_VERSION
        ],
    )
    .map(|_| ())
    .map_err(|e| e.to_string())
}

/// Append an evaluation to `episode-titles.log` (JSON lines, beside the database; the
/// previous 2 MB kept as `.old`).
pub(crate) fn log_decision(db: &Db, job: &Job, ev: &Evaluation) {
    use std::io::Write;
    let Some(dir) = db.path.parent() else { return };
    let path = dir.join(LOG_FILE);
    if std::fs::metadata(&path).is_ok_and(|m| m.len() > LOG_MAX_BYTES) {
        let _ = std::fs::rename(&path, dir.join(format!("{LOG_FILE}.old")));
    }
    let mut line = ev.log.clone();
    line["at"] = json!(crate::db::now_iso());
    line["title_id"] = json!(job.title_id);
    line["name"] = json!(job.name);
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&path) {
        let _ = writeln!(f, "{line}");
    }
}

/// Look at one title: evaluate, store, log. `Ok(titles filled)`; `Err(Ok(net))` for a network
/// error (nothing stored), `Err(Err(db))` for a storage one.
pub(crate) fn run_one(db: &Db, src: &dyn MetaSource, job: &Job) -> Result<usize, Result<ArtFinderError, String>> {
    let conn = db.conn().map_err(Err)?;
    let local = local_episodes(&conn, job.title_id, &job.name).map_err(Err)?;
    drop(conn);
    let had_shift = {
        let conn = db.conn().map_err(Err)?;
        season_shift_for(&conn, job.title_id).is_some()
    };
    if job.counts_only {
        let counts = evaluate_counts(src, &job.name, job.art_source.as_deref(), job.art_choice, job.pin, &local).map_err(Ok)?;
        // a shift (found or gone) moves the seasons the titles were mapped for: a full look
        if season_shift(&counts, &local).is_none() && !had_shift {
            store_counts(db, job, &counts).map_err(Err)?;
            return Ok(0);
        }
    }
    let mut ev = evaluate(src, &job.name, job.art_source.as_deref(), job.art_choice, job.pin, &local, now_unix()).map_err(Ok)?;
    let shift = season_shift(&ev.counts, &local);
    if let Some(shift) = &shift {
        // matched again as the seasons will be shown
        ev = evaluate(src, &job.name, job.art_source.as_deref(), job.art_choice, job.pin, &shifted(&local, shift), now_unix()).map_err(Ok)?;
        ev.log["season_shift"] = json!(shift);
    }
    store(db, job, &ev, shift.as_ref()).map_err(Err)?;
    note_auto_match(db, job, ev.log["auto_root"].as_i64()).map_err(Err)?;
    log_decision(db, job, &ev);
    Ok(ev.titles.len())
}

/// Remember the entry matching chose over the name's plain hit (`titles.anilist_auto`). When it
/// changes (and nothing the user chose stands: no pin, no cover-switcher pick) the poster and
/// banner are fetched again, from that entry (see `backfill.rs`).
fn note_auto_match(db: &Db, job: &Job, auto: Option<i64>) -> Result<(), String> {
    let conn = db.conn()?;
    let row = conn
        .query_row("SELECT anilist_auto, anilist_pin, art_choice FROM titles WHERE id = ?1 AND path_key = ?2", rusqlite::params![job.title_id, job.path_key], |r| {
            Ok((r.get::<_, Option<i64>>(0)?, r.get::<_, Option<i64>>(1)?, r.get::<_, i64>(2)?))
        })
        .ok();
    // the folder went away (or became another title) meanwhile: nothing to note
    let Some((was, pin, choice)) = row else { return Ok(()) };
    if was == auto {
        return Ok(());
    }
    conn.execute("UPDATE titles SET anilist_auto = ?1 WHERE id = ?2", rusqlite::params![auto, job.title_id]).map_err(|e| e.to_string())?;
    if auto.is_some() && pin.is_none() && choice == 0 {
        conn.execute("UPDATE titles SET art_source = NULL, banner_source = NULL WHERE id = ?1", [job.title_id]).map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// What [`run_queue`] did.
#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct QueueRun {
    pub looked_at: usize,
    pub titles_filled: usize,
    pub network_errors: usize,
    pub still_due: i64,
}

/// Work through the episode-title queue of the library in `data_dir` without opening a
/// [`crate::Library`] (no scanner, watcher or thumbnails): for tools and audits. `first` are
/// title ids to take before the rest; `max_titles` bounds the run; `progress` hears each
/// title's name and outcome. Uses the same pacing and strict rules as the background job and
/// honours its settings. Refuses protected directories. Blocking, network I/O.
pub fn run_queue(
    data_dir: &Path,
    first: &[i64],
    max_titles: usize,
    cancel: std::sync::Arc<std::sync::atomic::AtomicBool>,
    mut progress: impl FnMut(&str),
) -> crate::Result<QueueRun> {
    if crate::is_protected_path(data_dir) {
        return Err(crate::Error::Protected(format!("{} belongs to another app", data_dir.display())));
    }
    let db = Db::new(data_dir.join("library.db"))?;
    if !db.get_setting_bool("art_fetch_enabled", true) || !db.get_setting_bool(SETTING_KEY, true) {
        return Err(crate::Error::Invalid("online art or episode titles are switched off".into()));
    }
    let finder = ArtFinder::new(data_dir.join("thumbs")).with_cancel(cancel.clone());
    sweep(&db.conn()?);
    let mut run = QueueRun::default();
    let mut errors_in_row = 0;
    let mut failures: HashMap<i64, u32> = HashMap::new();
    let mut wanted: Vec<i64> = first.to_vec();
    while run.looked_at < max_titles && !cancel.load(std::sync::atomic::Ordering::SeqCst) {
        let conn = db.conn()?;
        let (next, due) = next_due(&conn, now_unix())?;
        run.still_due = due;
        // a wanted title first, if it is due
        let job = loop {
            let Some(&id) = wanted.first() else { break next };
            wanted.remove(0);
            if let Some(j) = due_job(&conn, id, now_unix())? {
                break Some(j);
            }
        };
        drop(conn);
        let Some(job) = job else { break };
        match run_one(&db, &finder, &job) {
            Ok(n) => {
                errors_in_row = 0;
                run.looked_at += 1;
                run.titles_filled += n;
                let outcome: String = db
                    .conn()?
                    .query_row("SELECT outcome FROM online_title_state WHERE title_id = ?1", [job.title_id], |r| r.get(0))
                    .unwrap_or_default();
                progress(&format!("{} [{}]: {outcome}, {n} titles", job.name, job.title_id));
            }
            Err(Ok(e)) => {
                run.network_errors += 1;
                errors_in_row += 1;
                progress(&format!("{} [{}]: network error {}", job.name, job.title_id, e.0));
                let n = failures.entry(job.title_id).or_insert(0);
                *n += 1;
                if *n >= FAIL_LIMIT {
                    failures.remove(&job.title_id);
                    set_aside(&db, &job, &e.0).map_err(crate::Error::Storage)?;
                    progress(&format!("{} [{}]: set aside for a day", job.name, job.title_id));
                }
                // the background job's circuit breaker: three in a row cool down two minutes
                if errors_in_row >= 3 {
                    errors_in_row = 0;
                    let end = std::time::Instant::now() + std::time::Duration::from_secs(120);
                    while std::time::Instant::now() < end && !cancel.load(std::sync::atomic::Ordering::SeqCst) {
                        std::thread::sleep(std::time::Duration::from_millis(200));
                    }
                }
            }
            Err(Err(e)) => return Err(crate::Error::Storage(e)),
        }
    }
    Ok(run)
}

/// The job for one title, if it is due (the queue's own rules).
fn due_job(conn: &rusqlite::Connection, title_id: i64, now: i64) -> Result<Option<Job>, String> {
    Ok(all_due(conn, now)?.into_iter().find(|j| j.title_id == title_id))
}

/// The setting that records the one-time requeue after absolute numbering got stricter.
const ABSOLUTE_REPAIR_KEY: &str = "episode_titles_absolute_repair_v1";
/// Once: titles not fully mapped are looked at again with better-fit and Kitsu matching.
const BETTER_MATCH_KEY: &str = "episode_titles_better_match_v1";
/// Once: every title is looked at again under the second round of rules (seasons sharing an
/// entry, joined editions, OVAs the chain looks past, extras placed by year, matches the files
/// contradict), mapped ones too: their names may change.
const ROUND_TWO_KEY: &str = "episode_titles_round_two_v1";

/// Forget rows of titles that no longer exist; once each, requeue titles mapped as absolute
/// before absolute numbering needed three files a season (a movie filed as S1E1 passed), those
/// not fully mapped (better-fit matching), and every title (the second round of rules).
pub(crate) fn sweep(conn: &rusqlite::Connection) {
    for t in ["online_episode_titles", "online_season_map", "online_title_state"] {
        let _ = conn.execute(&format!("DELETE FROM {t} WHERE title_id NOT IN (SELECT id FROM titles)"), []);
    }
    crate::about::sweep(conn);
    let done = conn.query_row("SELECT 1 FROM settings WHERE key = ?1", [ABSOLUTE_REPAIR_KEY], |_| Ok(())).is_ok();
    if !done {
        let requeued = conn.execute(
            "UPDATE online_title_state SET retry_at = 0
             WHERE title_id IN (SELECT title_id FROM online_season_map WHERE kind = 'absolute')",
            [],
        );
        if requeued.is_ok() {
            let _ = conn.execute("INSERT OR REPLACE INTO settings(key, value) VALUES(?1, 'true')", [ABSOLUTE_REPAIR_KEY]);
        }
    }
    let done = conn.query_row("SELECT 1 FROM settings WHERE key = ?1", [BETTER_MATCH_KEY], |_| Ok(())).is_ok();
    if !done && conn.execute("UPDATE online_title_state SET retry_at = 0 WHERE outcome != 'mapped'", []).is_ok() {
        let _ = conn.execute("INSERT OR REPLACE INTO settings(key, value) VALUES(?1, 'true')", [BETTER_MATCH_KEY]);
    }
    let done = conn.query_row("SELECT 1 FROM settings WHERE key = ?1", [ROUND_TWO_KEY], |_| Ok(())).is_ok();
    if !done && conn.execute("UPDATE online_title_state SET retry_at = 0", []).is_ok() {
        let _ = conn.execute("INSERT OR REPLACE INTO settings(key, value) VALUES(?1, 'true')", [ROUND_TWO_KEY]);
    }
}

/// Requeue every title (the settings button): their next look happens now.
pub(crate) fn requeue_all(conn: &rusqlite::Connection) -> Result<(), String> {
    conn.execute("UPDATE online_title_state SET retry_at = 0", []).map(|_| ()).map_err(|e| e.to_string())
}

/// Requeue one title (a pin set or undone): its next look happens now, ahead of the rest of the
/// queue (see [`all_due`]'s order). A title never looked at is due already.
pub(crate) fn requeue_one(conn: &rusqlite::Connection, title_id: i64) -> Result<(), String> {
    conn.execute("UPDATE online_title_state SET retry_at = -1 WHERE title_id = ?1", [title_id])
        .map(|_| ())
        .map_err(|e| e.to_string())
}

/// Requeue the title of an episode whose stored length was corrected (see the duration repair in
/// `thumbs.rs`): matching and counts weigh the files' running time, which the job's signature
/// doesn't hold, so nothing else would make it due. Its next look happens in queue order (one
/// requeued on its own, a pin, stays ahead). A title never looked at is due already.
pub(crate) fn requeue_for_lengths(conn: &rusqlite::Connection, episode_id: i64) -> Result<(), String> {
    conn.execute(
        "UPDATE online_title_state SET retry_at = 0
         WHERE title_id = (SELECT title_id FROM episodes WHERE id = ?1) AND coalesce(retry_at, 1) > 0",
        [episode_id],
    )
    .map(|_| ())
    .map_err(|e| e.to_string())
}

/// The title's current AniList match as the job last recorded it: the entry its synopsis comes
/// from, else the root its last full look logged (a match whose seasons were all refused is
/// still the match: the very case "Fix this show" is for), else its first counted or mapped
/// regular season's (only rows of this very title).
pub(crate) fn recorded_match(conn: &rusqlite::Connection, title_id: i64) -> Option<i64> {
    let guard = "JOIN titles t ON t.id = s.title_id AND t.path_key = s.title_path_key";
    let (about, decisions): (Option<i64>, Option<String>) = conn
        .query_row(
            &format!("SELECT s.about_anilist_id, s.decisions FROM online_title_state s {guard} WHERE s.title_id = ?1"),
            [title_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap_or((None, None));
    let logged = || decisions.as_deref().and_then(|d| serde_json::from_str::<Value>(d).ok()).and_then(|d| d["anilist_id"].as_i64());
    about.or_else(logged).or_else(|| {
        conn.query_row(
            &format!(
                "SELECT COALESCE(s.count_anilist_id, CASE WHEN s.kind != 'refused' THEN s.anilist_id END) FROM online_season_map s {guard}
                 WHERE s.title_id = ?1 AND s.season >= 1 AND COALESCE(s.count_anilist_id, CASE WHEN s.kind != 'refused' THEN s.anilist_id END) IS NOT NULL
                 ORDER BY s.season LIMIT 1"
            ),
            [title_id],
            |r| r.get(0),
        )
        .ok()
    })
}

// ---------------------------------------------------------------------------- display --

/// A title's online episode titles by `(season, number)` (only rows of this very title).
pub(crate) fn titles_for(conn: &rusqlite::Connection, title_id: i64) -> HashMap<(i64, i64), String> {
    let mut out = HashMap::new();
    let Ok(mut stmt) = conn.prepare(
        "SELECT o.season, o.episode_number, o.title FROM online_episode_titles o
         JOIN titles t ON t.id = o.title_id AND t.path_key = o.title_path_key WHERE o.title_id = ?1",
    ) else {
        return out;
    };
    if let Ok(rows) = stmt.query_map([title_id], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?, r.get::<_, String>(2)?))) {
        for (s, n, t) in rows.flatten() {
            out.insert((s, n), t);
        }
    }
    out
}

/// The online title for one episode, if any (single-episode files only).
pub(crate) fn lookup(map: &HashMap<(i64, i64), String>, season: i64, number: f64, end: Option<f64>) -> Option<&str> {
    if end.is_some_and(|e| e > number) {
        return None;
    }
    map.get(&(season, whole(number)?)).map(String::as_str)
}

/// The online title for one episode straight from the database.
pub(crate) fn title_for(conn: &rusqlite::Connection, title_id: i64, season: i64, number: f64, end: Option<f64>) -> Option<String> {
    if end.is_some_and(|e| e > number) {
        return None;
    }
    let n = whole(number)?;
    conn.query_row(
        "SELECT o.title FROM online_episode_titles o JOIN titles t ON t.id = o.title_id AND t.path_key = o.title_path_key
         WHERE o.title_id = ?1 AND o.season = ?2 AND o.episode_number = ?3",
        rusqlite::params![title_id, season, n],
        |r| r.get(0),
    )
    .ok()
}

/// A count from its stored fields, owned and missing still to come ([`finish_count`]).
fn count_of(kind: Option<String>, anilist_id: Option<i64>, mal_id: Option<i64>, official: Option<i64>, aired: Option<i64>, airing: bool, offset: i64) -> Option<crate::types::EpisodeCount> {
    let kind = kind.filter(|k| matches!(k.as_str(), "sequel" | "split" | "absolute"))?;
    let span = official.or(aired)?;
    Some(crate::types::EpisodeCount {
        kind,
        anilist_id: anilist_id?,
        mal_id,
        official,
        aired,
        airing,
        first: offset + 1,
        last: offset + span,
        owned: 0,
        expected: 0,
        missing: 0,
        missing_numbers: Vec::new(),
        kinds: BTreeMap::new(),
        skipped: 0,
        skipped_numbers: Vec::new(),
    })
}

/// A count with its filler / recap markers placed on its local numbers (see
/// [`crate::episode_kinds`]).
fn with_kinds(mut c: crate::types::EpisodeCount, parts: &Value, marks: &crate::episode_kinds::Marks) -> crate::types::EpisodeCount {
    c.kinds = crate::episode_kinds::local_kinds(parts, marks);
    c
}

fn parts_of(raw: Option<String>) -> Value {
    raw.and_then(|p| serde_json::from_str(&p).ok()).unwrap_or(Value::Null)
}

/// A title's season mappings (see [`crate::SeasonMapping`]). Counts come without owned and
/// missing: see [`finish_counts`].
pub(crate) fn season_mappings(conn: &rusqlite::Connection, title_id: i64) -> Vec<crate::types::SeasonMapping> {
    let Ok(mut stmt) = conn.prepare(
        "SELECT m.season, m.kind, m.reason, m.anilist_id, m.mal_id, m.episodes_official, m.airing, m.next_episode,
                m.number_offset, m.parts, m.titles_source, m.titles_note,
                m.count_kind, m.count_reason, m.count_anilist_id, m.count_mal_id, m.count_official, m.count_aired,
                m.count_airing, m.count_offset, m.count_parts
         FROM online_season_map m JOIN titles t ON t.id = m.title_id AND t.path_key = m.title_path_key
         WHERE m.title_id = ?1 ORDER BY m.season",
    ) else {
        return Vec::new();
    };
    // the markers of every entry the title's counts name
    let ids: Vec<i64> = conn
        .prepare("SELECT count_parts FROM online_season_map WHERE title_id = ?1 AND count_parts IS NOT NULL")
        .and_then(|mut s| {
            let v: Vec<String> = s.query_map([title_id], |r| r.get(0))?.flatten().collect();
            Ok(v)
        })
        .unwrap_or_default()
        .into_iter()
        .flat_map(|p| crate::episode_kinds::part_mal_ids(&parts_of(Some(p))))
        .collect();
    let marks = crate::episode_kinds::load(conn, &ids);
    let rows = stmt.query_map([title_id], |r| {
        let parts: Option<String> = r.get(9)?;
        let parts: Vec<crate::types::SeasonPart> = parts
            .and_then(|p| serde_json::from_str::<Vec<Value>>(&p).ok())
            .unwrap_or_default()
            .iter()
            .filter_map(|p| {
                Some(crate::types::SeasonPart {
                    anilist_id: p["anilist_id"].as_i64()?,
                    mal_id: p["mal_id"].as_i64(),
                    title: p["title"].as_str().unwrap_or_default().to_string(),
                    episodes: p["episodes"].as_i64(),
                    airing: p["status"].as_str() == Some("RELEASING"),
                    first: p["first"].as_i64()?,
                    last: p["last"].as_i64()?,
                    offset: p["offset"].as_i64()?,
                })
            })
            .collect();
        let count_kind: Option<String> = r.get(12)?;
        let count = count_of(
            count_kind.clone(),
            r.get(14)?,
            r.get(15)?,
            r.get(16)?,
            r.get(17)?,
            r.get::<_, Option<i64>>(18)?.unwrap_or(0) != 0,
            r.get::<_, Option<i64>>(19)?.unwrap_or(0),
        )
        .filter(|c| c.kind != "absolute")
        .map(|c| with_kinds(c, &parts_of(r.get(20).ok().flatten()), &marks));
        let count_reason: Option<String> = r.get(13)?;
        Ok(crate::types::SeasonMapping {
            season: r.get(0)?,
            kind: r.get(1)?,
            reason: r.get(2)?,
            anilist_id: r.get(3)?,
            mal_id: r.get(4)?,
            episodes_official: r.get(5)?,
            airing: r.get::<_, i64>(6)? != 0,
            next_episode: r.get(7)?,
            number_offset: r.get(8)?,
            parts,
            titles_source: r.get(10)?,
            titles_note: r.get(11)?,
            count_reason: if count.is_some() { None } else { count_reason.or_else(|| count_kind.is_none().then(|| "not counted yet".to_string())) },
            count,
            about: None,
        })
    });
    let Ok(rows) = rows else { return Vec::new() };
    let mut out: Vec<crate::types::SeasonMapping> = rows.flatten().collect();
    // the season's own entry: the titles mapping's, else the count's (a refused season has none)
    for m in out.iter_mut() {
        let id = m.anilist_id.filter(|_| m.kind != "refused").or(m.count.as_ref().map(|c| c.anilist_id));
        m.about = id.and_then(|id| crate::about::about_of(conn, id));
    }
    out
}

/// An absolute title's whole-title count (without owned and missing).
pub(crate) fn title_count(conn: &rusqlite::Connection, title_id: i64) -> Option<crate::types::EpisodeCount> {
    conn.query_row(
        "SELECT s.count_kind, s.count_anilist_id, s.count_mal_id, s.count_official, s.count_aired, s.count_airing
         FROM online_title_state s JOIN titles t ON t.id = s.title_id AND t.path_key = s.title_path_key WHERE s.title_id = ?1",
        [title_id],
        |r| Ok(count_of(r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get::<_, Option<i64>>(5)?.unwrap_or(0) != 0, 0)),
    )
    .ok()
    .flatten()
    .filter(|c| c.kind == "absolute")
    .map(|c| {
        let parts = crate::episode_kinds::absolute_parts(c.mal_id, c.last);
        let marks = crate::episode_kinds::load(conn, &crate::episode_kinds::part_mal_ids(&parts));
        with_kinds(c, &parts, &marks)
    })
}

/// What the episode tracker needs of an episode: where it sits and whether it counts at all.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct CountEp {
    pub season: i64,
    pub number: f64,
    pub end: Option<f64>,
    /// On disk and not OP/ED.
    pub live: bool,
    /// A regular episode (no special / OP/ED kind).
    pub regular: bool,
    /// The original episodes its file name lists, recut-style (see
    /// [`crate::episode_kinds::recut_list`]).
    pub originals: Option<Vec<i64>>,
    /// Its file name says "Remaster" (see [`says_remaster`]).
    pub remaster: bool,
}

impl CountEp {
    pub(crate) fn new(season: i64, number: f64, end: Option<f64>, missing: bool, kind: Option<&str>) -> Self {
        CountEp { season, number, end, live: !missing && kind != Some("oped"), regular: kind.is_none(), originals: None, remaster: false }
    }

    /// With the original episodes its file name lists, if it lists any.
    pub(crate) fn with_file(mut self, path: &str) -> Self {
        let name = path.rsplit(['/', '\\']).next().unwrap_or(path);
        self.originals = crate::episode_kinds::recut_list(name);
        self.remaster = says_remaster(name);
        self
    }
}

/// A word of `name` is "Remaster" or "Remastered", in any case ("HD Remaster Bonus Reel",
/// "[Remastered]"; not "Remasterpiece").
pub(crate) fn says_remaster(name: &str) -> bool {
    name.split(|ch: char| !ch.is_alphanumeric()).any(|w| w.eq_ignore_ascii_case("remaster") || w.eq_ignore_ascii_case("remastered"))
}

/// The length of a season that may be a remaster's shorter cut of the series (an HD Remaster
/// that re-cut a long series a few episodes shorter, where AniList, MAL and Kitsu only know the
/// original): its own mapping was refused for the file count (`refused`, the count recorded then,
/// see [`refused_count`]) and the title's folder or one of its file names says "Remaster".
/// [`finish_count`] then ends the count there. Never for a season with recut files (`… [6,7].mkv`,
/// see [`crate::episode_kinds::recut_list`]): its files and episode numbers don't count alike.
pub(crate) fn remaster_cut(refused: Option<i64>, folder: &str, season: i64, episodes: &[CountEp]) -> Option<i64> {
    let folder_name = folder.rsplit(['/', '\\']).find(|s| !s.is_empty()).unwrap_or_default();
    let recut = episodes.iter().any(|e| e.season == season && e.originals.is_some());
    refused.filter(|_| !recut && (says_remaster(folder_name) || episodes.iter().any(|e| e.remaster)))
}

impl From<&crate::types::Episode> for CountEp {
    fn from(e: &crate::types::Episode) -> Self {
        CountEp::new(e.season, e.episode_number, e.episode_end, e.missing, e.kind.as_deref()).with_file(&e.file_name)
    }
}

/// The whole numbers a set of episodes holds on disk: OP/ED and missing files left out, a
/// two-episode file counting both, episode 0 and `13.5` not at all.
pub(crate) fn owned_numbers<'a>(eps: impl Iterator<Item = &'a CountEp>) -> std::collections::BTreeSet<i64> {
    let mut out = std::collections::BTreeSet::new();
    for e in eps.filter(|e| e.live) {
        let Some(n) = whole(e.number) else { continue };
        match e.end.and_then(whole) {
            Some(x) if x > n && x - n < 10 => out.extend(n..=x),
            _ => {
                out.insert(n);
            }
        }
    }
    out
}

/// Fill in owned, expected and missing from the numbers on disk. `has_zero`: the season holds
/// an episode 0. Some entries count it (AniList numbers some seasons from 0), and a season
/// numbered 0…n−1 looks one short of 1…n with only its last number missing: then the episode 0
/// is that one. Anywhere else an episode 0 stays an extra (a prologue beside 1–5 of 10).
///
/// `cut`: the season may be a remaster's shorter cut of this many episodes ([`remaster_cut`]):
/// there should be that many, so the original's tail past them is not missing. Any of them gone
/// since (the first, the last, one between) still is.
pub(crate) fn finish_count(c: &mut crate::types::EpisodeCount, owned: &std::collections::BTreeSet<i64>, has_zero: bool, cut: Option<i64>) {
    c.owned = owned.range(c.first..=c.last).count() as i64;
    // bounded: a reply claiming two billion episodes would walk them all on every details load
    c.expected = if c.airing { c.aired.or(c.official) } else { c.official.or(c.aired) }.unwrap_or(0).clamp(0, 10_000);
    let cut = cut.filter(|_| !c.airing);
    if let Some(n) = cut {
        c.expected = c.expected.min(n);
    }
    let upto = c.first.saturating_add(c.expected - 1).min(c.last);
    c.missing_numbers = if upto >= c.first { (c.first..=upto).filter(|n| !owned.contains(n)).collect() } else { Vec::new() };
    // the one missing number is `upto`: the episode 0 stands in for it (not in a remaster's
    // cut, whose length was counted without it)
    if has_zero && cut.is_none() && c.first == 1 && c.missing_numbers == [upto] {
        c.owned += 1;
        c.missing_numbers.clear();
    }
    // a missing filler or recap episode is no gap (see `episode_kinds.rs`)
    let (skipped, missing): (Vec<i64>, Vec<i64>) = c.missing_numbers.iter().partition(|n| c.kinds.contains_key(n));
    c.missing_numbers = missing;
    c.skipped_numbers = skipped;
    c.missing = c.missing_numbers.len() as i64;
    c.skipped = c.skipped_numbers.len() as i64;
}

/// The whole numbers a season holds for counting: a recut's originals (see
/// [`crate::episode_kinds::recut_owned`]), else its files' own numbers ([`owned_numbers`]).
fn season_owned(episodes: &[CountEp], season: i64) -> std::collections::BTreeSet<i64> {
    let of = || episodes.iter().filter(move |e| e.season == season);
    crate::episode_kinds::recut_owned(of()).unwrap_or_else(|| owned_numbers(of()))
}

/// The season holds an episode 0 on disk (not OP/ED, not missing).
fn holds_zero<'a>(mut eps: impl Iterator<Item = &'a CountEp>) -> bool {
    eps.any(|e| e.live && e.number == 0.0)
}

/// Owned and missing for every count of a title (in `folder`), from its episodes.
pub(crate) fn finish_counts(
    mappings: &mut [crate::types::SeasonMapping],
    title: &mut Option<crate::types::EpisodeCount>,
    folder: &str,
    episodes: &[CountEp],
) {
    for m in mappings.iter_mut() {
        let cut = remaster_cut(refused_count(&m.kind, m.reason.as_deref()), folder, m.season, episodes);
        if let Some(c) = &mut m.count {
            finish_season(c, m.season, episodes, cut);
        }
    }
    if let Some(c) = title {
        finish_whole(c, episodes);
    }
}

fn finish_season(c: &mut crate::types::EpisodeCount, season: i64, episodes: &[CountEp], cut: Option<i64>) {
    let owned = season_owned(episodes, season);
    finish_count(c, &owned, holds_zero(episodes.iter().filter(|e| e.season == season)), cut);
}

fn finish_whole(c: &mut crate::types::EpisodeCount, episodes: &[CountEp]) {
    let seasons: std::collections::BTreeSet<i64> = episodes.iter().map(|e| e.season).filter(|&s| s >= 1).collect();
    let owned = seasons.into_iter().flat_map(|s| season_owned(episodes, s)).collect();
    finish_count(c, &owned, holds_zero(episodes.iter().filter(|e| e.season >= 1)), None);
}

/// One title's counts ([`all_counts`], [`title_counts`]), owned and missing still to come.
#[derive(Debug, Default)]
pub(crate) struct TitleCounts {
    /// The counted seasons: (season, its count, the file count its own mapping was refused for,
    /// see [`refused_count`]).
    pub seasons: Vec<(i64, crate::types::EpisodeCount, Option<i64>)>,
    /// The whole-title count of an absolute title.
    pub whole: Option<crate::types::EpisodeCount>,
    /// The title's folder (see [`remaster_cut`]).
    pub folder: String,
}

/// Every title's counts at once, without the rest of its mappings (the Missing wall's source).
/// The same rows and filters [`season_mappings`] and [`title_count`] read, in two queries.
pub(crate) fn all_counts(conn: &rusqlite::Connection) -> HashMap<i64, TitleCounts> {
    counts_where(conn, None)
}

/// One title's counts, as [`all_counts`] reads them (with no synopsis or titles work).
pub(crate) fn title_counts(conn: &rusqlite::Connection, title_id: i64) -> TitleCounts {
    counts_where(conn, Some(title_id)).remove(&title_id).unwrap_or_default()
}

fn counts_where(conn: &rusqlite::Connection, title: Option<i64>) -> HashMap<i64, TitleCounts> {
    // one title: its own rows (by the tables' title keys) and its own entries' markers
    let only = |col: &str| title.map(|_| format!(" AND {col} = ?1")).unwrap_or_default();
    let params: Vec<i64> = title.into_iter().collect();
    let mut seasons = Vec::new();
    if let Ok(mut stmt) = conn.prepare(&format!(
        "SELECT m.title_id, m.season, m.count_kind, m.count_anilist_id, m.count_mal_id, m.count_official, m.count_aired,
                m.count_airing, m.count_offset, m.count_parts, m.kind, m.reason, t.folder_path
         FROM online_season_map m JOIN titles t ON t.id = m.title_id AND t.path_key = m.title_path_key
         WHERE m.count_kind IS NOT NULL{} ORDER BY m.title_id, m.season",
        only("m.title_id")
    )) {
        let rows = stmt.query_map(rusqlite::params_from_iter(&params), |r| {
            let c = count_of(
                r.get(2)?,
                r.get(3)?,
                r.get(4)?,
                r.get(5)?,
                r.get(6)?,
                r.get::<_, Option<i64>>(7)?.unwrap_or(0) != 0,
                r.get::<_, Option<i64>>(8)?.unwrap_or(0),
            );
            let refused = refused_count(&r.get::<_, String>(10)?, r.get::<_, Option<String>>(11)?.as_deref());
            Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?, c, parts_of(r.get(9).ok().flatten()), refused, r.get::<_, String>(12)?))
        });
        seasons.extend(rows.into_iter().flatten().flatten());
    }
    let mut wholes = Vec::new();
    if let Ok(mut stmt) = conn.prepare(&format!(
        "SELECT s.title_id, s.count_kind, s.count_anilist_id, s.count_mal_id, s.count_official, s.count_aired, s.count_airing
         FROM online_title_state s JOIN titles t ON t.id = s.title_id AND t.path_key = s.title_path_key
         WHERE s.count_kind = 'absolute'{}",
        only("s.title_id")
    )) {
        let rows = stmt.query_map(rusqlite::params_from_iter(&params), |r| {
            let c = count_of(r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get::<_, Option<i64>>(6)?.unwrap_or(0) != 0, 0);
            Ok((r.get::<_, i64>(0)?, c))
        });
        wholes.extend(rows.into_iter().flatten().flatten());
    }
    let marks = match title {
        None => crate::episode_kinds::load_all(conn),
        Some(_) => {
            let ids: Vec<i64> = seasons
                .iter()
                .flat_map(|s| crate::episode_kinds::part_mal_ids(&s.3))
                .chain(wholes.iter().filter_map(|(_, c)| c.as_ref().and_then(|c| c.mal_id)))
                .collect();
            crate::episode_kinds::load(conn, &ids)
        }
    };
    let mut out: HashMap<i64, TitleCounts> = HashMap::new();
    for (title, season, c, parts, refused, folder) in seasons {
        if let Some(c) = c.filter(|c| c.kind != "absolute") {
            let t = out.entry(title).or_default();
            t.seasons.push((season, with_kinds(c, &parts, &marks), refused));
            t.folder = folder;
        }
    }
    for (title, c) in wholes {
        if let Some(c) = c {
            let parts = crate::episode_kinds::absolute_parts(c.mal_id, c.last);
            out.entry(title).or_default().whole = Some(with_kinds(c, &parts, &marks));
        }
    }
    out
}

/// A title's missing episodes as its details page sums them: every counted season's, and the
/// whole-title count's (a title has one or the other: absolute numbering leaves its seasons
/// uncounted).
pub(crate) fn missing_total(counts: &mut TitleCounts, episodes: &[CountEp]) -> i64 {
    let mut total = 0;
    for (season, c, refused) in counts.seasons.iter_mut() {
        finish_season(c, *season, episodes, remaster_cut(*refused, &counts.folder, *season, episodes));
        total += c.missing;
    }
    if let Some(c) = &mut counts.whole {
        finish_whole(c, episodes);
        total += c.missing;
    }
    total
}

#[cfg(test)]
#[path = "online_titles_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "online_counts_tests.rs"]
mod counts_tests;
