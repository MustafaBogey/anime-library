//! Typed view models. Field names and JSON shapes match the old UI's
//! `src/api.ts` (TitleCard, Episode, TitleDetail, ContinueItem, ScanInfo,
//! Status, Settings), so `serde_json::to_value` of any of these produces
//! what the webview used to receive. Additive fields (`art_path`,
//! `thumb_path`) carry absolute file paths a native UI can load directly.

use serde::{Deserialize, Serialize, Serializer};
use std::collections::BTreeMap;

/// Whole numbers serialize as integers (13.0 → 13), fractional ones stay
/// fractional (13.5) — the Legacy numbering rendering (`db::num_json`).
pub(crate) fn ser_num<S: Serializer>(n: &f64, s: S) -> Result<S::Ok, S::Error> {
    if n.fract() == 0.0 && n.abs() < 9.0e15 {
        s.serialize_i64(*n as i64)
    } else {
        s.serialize_f64(*n)
    }
}

pub(crate) fn ser_opt_num<S: Serializer>(n: &Option<f64>, s: S) -> Result<S::Ok, S::Error> {
    match n {
        Some(v) => ser_num(v, s),
        None => s.serialize_none(),
    }
}

/// Episode number formatted like the UI renders it ("13", "13.5").
pub fn format_episode_number(n: f64) -> String {
    if n.fract() == 0.0 && n.abs() < 9.0e15 {
        format!("{}", n as i64)
    } else {
        format!("{}", n)
    }
}

/// Poster-wall card (`get_library`).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TitleCard {
    pub id: i64,
    pub name: String,
    /// Legacy cache-busting thumbnail URL (`http://althumb.localhost/title/{id}?v={mtime}`);
    /// the `v` part changes whenever the poster file changes.
    pub art_url: String,
    /// Absolute path of the poster file, when one exists on disk.
    pub art_path: Option<String>,
    /// AniList banner art (wide key art), absolute path, when one exists on disk.
    pub banner_path: Option<String>,
    /// Cache-busting banner URL (`http://althumb.localhost/banner/{id}?v={mtime}`): the `v`
    /// part changes whenever the banner file does.
    pub banner_url: String,
    pub watched: bool,
    pub favorite_count: i64,
    pub episodes_total: i64,
    pub episodes_watched: i64,
    /// The same counts without the specials (season 0): what finishing the series takes.
    pub main_total: i64,
    pub main_watched: i64,
    pub progress_pct: i64,
    pub last_played_at: Option<String>,
    /// AniList says a season of it is still airing (as of its last online check).
    pub airing: bool,
    /// The episode count it had when its series-complete finale played (`None`: never, or
    /// reset since).
    pub celebrated_at: Option<i64>,
    /// Episodes missing inside the seasons it has (the episode tracker's counts, summed as the
    /// details page sums them; whole missing seasons don't count). 0 when not counted.
    pub missing: i64,
    /// The user asked not to list it on the Missing wall ([`crate::Library::set_missing_hidden`]).
    pub missing_hidden: bool,
}

/// Scan summary embedded in the library response (`ScanInfo`).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ScanInfo {
    pub app_version: String,
    pub running: bool,
    pub titles_found: i64,
    pub episodes_indexed: i64,
}

/// `get_library` response.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct LibraryView {
    pub titles: Vec<TitleCard>,
    pub scan: ScanInfo,
}

/// One episode row in a title's detail page.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Episode {
    pub id: i64,
    pub season: i64,
    #[serde(serialize_with = "ser_num")]
    pub episode_number: f64,
    #[serde(serialize_with = "ser_opt_num")]
    pub episode_end: Option<f64>,
    pub file_name: String,
    /// Absolute path of the video file.
    pub file_path: String,
    /// The episode's title for display ([`crate::display_title_or`]): the file name without the
    /// series, the number and release tags; else the online title (AniList-matched, from
    /// Kitsu) when the season maps with certainty; else "Episode N".
    pub display_title: String,
    pub watched: bool,
    pub position_ms: i64,
    pub duration_ms: i64,
    pub progress_pct: i64,
    pub resume_label: Option<String>,
    pub thumb_url: String,
    /// Absolute path of the episode thumbnail, when one exists.
    pub thumb_path: Option<String>,
    pub missing: bool,
    /// Special/extra classification from the scanner (e.g. "special",
    /// "opening", "ending"), `None` for regular episodes.
    pub kind: Option<String>,
    pub favorite: bool,
    /// `"filler"` or `"recap"` when MyAnimeList marks the episode so (through its season's
    /// count mapping; see `episode_kinds.rs`), `None` otherwise.
    pub episode_type: Option<String>,
}

/// `get_title` response.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TitleDetail {
    pub id: i64,
    pub name: String,
    pub folder_path: String,
    pub watched: bool,
    pub art_url: String,
    pub art_path: Option<String>,
    pub banner_path: Option<String>,
    pub banner_url: String,
    /// Ordered `season, episode_number` ascending.
    pub episodes: Vec<Episode>,
    /// Season-slot labels for folded multi-folder titles, e.g. `{"2": "Lantern Fair Arc"}`.
    pub season_labels: BTreeMap<String, String>,
    /// How each season maps to online metadata (the episode-title job's decisions), season
    /// ascending. Empty until the job has looked at the title.
    pub season_mappings: Vec<SeasonMapping>,
    /// The whole title's count, for a title numbered straight through one AniList entry
    /// (absolute numbering: one long entry, hundreds of episodes); its seasons have no count of their own.
    pub title_count: Option<EpisodeCount>,
    /// What AniList says about the title's match (synopsis, genres, score, year, studio).
    /// `None` until the episode-title job has looked at it, or when the title has no AniList
    /// match.
    pub about: Option<About>,
}

/// What AniList says about one entry (the online episode-title job keeps it as it fetches the
/// entry; see `about.rs`).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct About {
    pub anilist_id: i64,
    /// The synopsis as plain text: paragraphs joined by a blank line (`"\n\n"`), no markup,
    /// no "(Source: …)" credits or editors' notes.
    pub description: Option<String>,
    /// AniList's order (most defining first).
    pub genres: Vec<String>,
    /// AniList's average score, 1–100.
    pub score: Option<i64>,
    pub year: Option<i64>,
    /// The main studio.
    pub studio: Option<String>,
}

/// One season's mapping to AniList (and through it MyAnimeList and Kitsu), as the online
/// episode-title job decided it. Refused seasons carry only `kind = "refused"` and `reason`:
/// no ids and no count, because nothing about them is certain.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SeasonMapping {
    pub season: i64,
    /// `"sequel"`: the season is one AniList entry of the title's SEQUEL chain (or two, for a
    /// split cour; see `parts`). `"absolute"`: the title is one long entry numbered straight
    /// through its seasons (a long runner); the season is the span `parts[0].first..=last` of it.
    /// `"specials"`: season 0 is one OVA / special entry. `"refused"`: not mapped.
    pub kind: String,
    /// Why a season was refused.
    pub reason: Option<String>,
    /// The (first) entry's AniList id.
    pub anilist_id: Option<i64>,
    /// The (first) entry's MyAnimeList id (AniSkip is keyed by it).
    pub mal_id: Option<i64>,
    /// The official episode count: the entries' sum for a sequel season, the whole entry's for
    /// an absolute one. `None` while unknown (an airing show AniList has no count for).
    pub episodes_official: Option<i64>,
    /// True while any of the season's entries is airing.
    pub airing: bool,
    /// The next episode to air (of the last entry), while airing.
    pub next_episode: Option<i64>,
    /// The (first) entry's episode for local number `n` is `n - number_offset`: 0 for seasons
    /// numbered from 1 and for absolute numbering, the earlier seasons' total for a season
    /// numbered on from them (`S02` as 26–37).
    pub number_offset: Option<i64>,
    /// The entries the season maps to, in order (more than one for a split cour).
    pub parts: Vec<SeasonPart>,
    /// `"kitsu"` when episode titles came from Kitsu for this season.
    pub titles_source: Option<String>,
    /// Why a mapped season got no titles (Kitsu lacks the entry, disagrees on its count, …).
    pub titles_note: Option<String>,
    /// The episode tracker's count for this season ("4 of 12 · 8 missing"), from a looser,
    /// count-only mapping: an incomplete season still counts. `None` when not counted.
    pub count: Option<EpisodeCount>,
    /// Why the season has no count (`"counted for the whole title"` for absolute numbering,
    /// see [`TitleDetail::title_count`]).
    pub count_reason: Option<String>,
    /// What AniList says about the season's own entry (the titles mapping's, else the count's),
    /// when it has one: a season that is its own AniList entry has its own synopsis.
    pub about: Option<About>,
}

/// Owned against official episodes, for a season or (absolute numbering) a whole title.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct EpisodeCount {
    /// `"sequel"` (one AniList entry), `"split"` (two consecutive entries, a split cour),
    /// `"absolute"` (the whole title).
    pub kind: String,
    pub anilist_id: i64,
    pub mal_id: Option<i64>,
    /// The official count (`None` while AniList doesn't know it for an airing show).
    pub official: Option<i64>,
    /// Episodes aired so far, while airing.
    pub aired: Option<i64>,
    pub airing: bool,
    /// The local episode numbers the entries cover: `first..=last`.
    pub first: i64,
    pub last: i64,
    /// Distinct episode numbers present in that range (files on disk, OP/ED excluded, a
    /// two-episode file counting both; episode 0 and `13.5` are extras and don't count).
    pub owned: i64,
    /// What there should be by now: the aired count while airing, else the official one.
    pub expected: i64,
    /// Numbers up to `expected` that no file holds, filler and recap episodes left out.
    pub missing: i64,
    /// Those numbers, ascending (`missing` of them).
    pub missing_numbers: Vec<i64>,
    /// MyAnimeList's filler / recap markers on this count's numbers: number → `"filler"` or
    /// `"recap"` (see `episode_kinds.rs`). Empty until the markers are fetched.
    pub kinds: BTreeMap<i64, String>,
    /// Numbers no file holds that are filler or recap: not counted as missing.
    pub skipped: i64,
    /// Those numbers, ascending (`skipped` of them).
    pub skipped_numbers: Vec<i64>,
}

/// One AniList entry a season maps to: local numbers `first..=last`, entry episode
/// `n - offset`.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SeasonPart {
    pub anilist_id: i64,
    pub mal_id: Option<i64>,
    pub title: String,
    pub episodes: Option<i64>,
    pub airing: bool,
    pub first: i64,
    pub last: i64,
    pub offset: i64,
}

/// Continue Watching card.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ContinueItem {
    pub episode_id: i64,
    pub title_id: i64,
    pub title_name: String,
    pub season: i64,
    #[serde(serialize_with = "ser_num")]
    pub episode_number: f64,
    /// The last episode a multi-episode file holds, if any.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub episode_end: Option<f64>,
    pub position_ms: i64,
    pub duration_ms: i64,
    pub resume_label: String,
    pub thumb_url: String,
    pub thumb_path: Option<String>,
    pub last_played_at: Option<String>,
    /// Absolute path of the video file.
    pub file_path: String,
    /// See [`Episode::display_title`].
    pub display_title: String,
    /// The title's banner art (see [`TitleCard::banner_path`]).
    pub banner_path: Option<String>,
    pub banner_url: String,
}

/// Full scanner status (`Status.scan`).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ScanStatusInfo {
    pub app_version: String,
    pub running: bool,
    pub titles_found: i64,
    pub episodes_indexed: i64,
    pub last_error: Option<String>,
    pub current_path: Option<String>,
    pub heartbeat_at: Option<String>,
    pub walk_error_count: i64,
    pub walk_errors: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct PlayerStatus {
    pub active: bool,
}

/// AniList/Kitsu backfill queue (`Status.art_queue`).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ArtQueueStatus {
    pub running: bool,
    pub pending: i64,
    pub matched: i64,
    pub missed: i64,
    pub current: Option<String>,
    /// anime-core: titles whose banner (wide key art) hasn't been looked up yet.
    pub banner_pending: i64,
    /// anime-core: titles due for an online episode-title / season-mapping look.
    pub titles_pending: i64,
}

/// Thumbnail queue (`Status.thumb_queue`).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ThumbQueueStatus {
    pub pending: i64,
    pub failed: i64,
    pub worker_alive: bool,
    pub worker_error: Option<String>,
    pub titles_missing_art: i64,
}

/// `get_status` response.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Status {
    pub scan: ScanStatusInfo,
    /// As last reported by the UI through `Library::set_fullscreen`.
    pub fullscreen: bool,
    pub player: PlayerStatus,
    pub art_queue: ArtQueueStatus,
    pub thumb_queue: ThumbQueueStatus,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UnparsedFile {
    pub episode_id: i64,
    pub title: String,
    pub file: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ThumbFailure {
    pub target: String,
    pub error: String,
}

/// `get_settings` response: persisted settings (with defaults filled in)
/// plus the read-only diagnostic surfaces (`unparsed`, `thumb_failures`,
/// `malformed`).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Settings {
    pub library_roots: Vec<String>,
    pub watched_threshold_pct: i64,
    pub resume_trigger_sec: i64,
    pub mpc_port: i64,
    pub mpc_path: String,
    pub http_port: i64,
    pub art_fetch_enabled: bool,
    /// Fill in episode titles (and season mappings) from AniList and Kitsu. Runs only while
    /// `art_fetch_enabled` is on too.
    pub episode_titles_enabled: bool,
    /// "on" | "off"
    pub intro_enabled: String,
    pub sticky_continue: bool,
    /// Next, previous and the advance at an episode's end pass over filler and recap episodes.
    pub skip_filler: bool,
    /// "off" | "1h" | "6h" | "24h"
    pub reconcile_cadence: String,
    /// "instant" | "quiet30m" | "manual"
    pub watch_react: String,
    pub unparsed: Vec<UnparsedFile>,
    pub thumb_failures: Vec<ThumbFailure>,
    /// Keys whose stored value has the wrong type. They are shown with the
    /// default (or, for `library_roots`, only the string entries) and are
    /// left untouched in the database until a different value is saved.
    pub malformed: Vec<String>,
}

/// Partial settings update for `Library::save_settings`; `None` fields are
/// left untouched.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SettingsPatch {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub library_roots: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub watched_threshold_pct: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resume_trigger_sec: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mpc_port: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mpc_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub http_port: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub art_fetch_enabled: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub episode_titles_enabled: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub intro_enabled: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sticky_continue: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub skip_filler: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reconcile_cadence: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub watch_react: Option<String>,
}

/// `art_next` (cover switcher) outcome.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ArtNextResult {
    pub changed: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub picked: Option<String>,
    /// Number of candidates the choice cycled through.
    #[serde(rename = "of", skip_serializing_if = "Option::is_none")]
    pub of: Option<usize>,
}

/// One AniList entry the "Fix this show" panel offers or shows as the title's match
/// (`Library::search_matches`, `Library::current_match`).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct MatchCandidate {
    pub anilist_id: i64,
    /// English title, else romaji.
    pub title: String,
    /// The romaji title, when it differs from `title`.
    pub romaji: Option<String>,
    /// `TV`, `TV_SHORT`, `MOVIE`, `OVA`, `ONA`, `SPECIAL`, …
    pub format: Option<String>,
    pub episodes: Option<i64>,
    /// `seasonYear`, else the start date's year.
    pub year: Option<i64>,
    /// The full-size cover (what a pin downloads as the poster).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cover_url: Option<String>,
    /// AniList's wide banner, when it has one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub banner_url: Option<String>,
    /// AniList's small cover.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thumb_url: Option<String>,
    /// A small local copy of the cover for the panel's list (absolute path), when it downloaded.
    pub thumb_path: Option<String>,
    /// This entry is the title's pinned match.
    pub pinned: bool,
}

impl MatchCandidate {
    /// "TV · 2015 · 24 eps", from what is known.
    pub fn facts(&self) -> String {
        let mut v: Vec<String> = Vec::new();
        if let Some(f) = &self.format {
            v.push(match f.as_str() {
                "TV_SHORT" => "TV short".to_string(),
                "MOVIE" => "Movie".to_string(),
                "SPECIAL" => "Special".to_string(),
                "MUSIC" => "Music".to_string(),
                other => other.to_string(),
            });
        }
        if let Some(y) = self.year {
            v.push(y.to_string());
        }
        if let Some(e) = self.episodes {
            v.push(if e == 1 { "1 ep".to_string() } else { format!("{e} eps") });
        }
        v.join(" · ")
    }
}

/// A subfolder of a title that holds videos, as the "Fix this show" panel lists it
/// (`Library::folder_seasons`).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct FolderSeason {
    /// The lower-case path relative to the title folder, '/'-separated (the override's key).
    pub folder: String,
    /// The same path as it is on disk, for display.
    pub display: String,
    /// The season its files are in now (the most common one; `None` while none is indexed).
    pub season: Option<i64>,
    /// Video files directly in the folder.
    pub files: usize,
    /// The season the user set, when there is an override.
    pub override_season: Option<i64>,
}

/// `migration_probe` result for an explicit directory.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct MigrationProbe {
    pub legacy_dir: String,
    pub legacy_db_exists: bool,
    pub legacy_thumbs_exists: bool,
}

/// `get_app_info` response.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct AppInfo {
    pub version: String,
    pub db_path: String,
    pub data_dir: String,
    pub thumbs_dir: String,
}

/// A title's watch state, taken before a bulk change so the change can be undone.
#[derive(Debug, Clone, PartialEq)]
pub struct WatchSnapshot {
    pub title_id: i64,
    /// The title-level Watched flag.
    pub watched: bool,
    pub celebrated_at: Option<i64>,
    /// Every episode: id, watched, watched_at, position_ms.
    pub episodes: Vec<(i64, bool, Option<String>, i64)>,
}
