//! Art Finder — AniList (and Kitsu fallback) cover art, port of
//! `artfinder.py`: searchable-name cleaning, rate limiting with decaying
//! penalty, candidates query for the cover switcher, atomic downloads.
//!
//! anime-core: every query also asks for the banner (AniList `bannerImage`,
//! Kitsu `coverImage`), the wide key art the app's hero shows; it rides on
//! the poster's request, so banners cost no extra calls for new titles.
//! [`ArtFinder::download_banner`] saves it as `banner/{id}.{ext}`.
//!
//! anime-core: rate limits. AniList allows 90 requests a minute, and only 30 while it runs
//! degraded (it has for long stretches). Requests are paced at least [`MIN_GAP_S`] apart, and
//! further by the `X-RateLimit-Limit` the last answer gave (2.2 s, under 30 a minute, until one
//! has); when `X-RateLimit-Remaining` runs out, or a 429 arrives, everything waits for
//! `Retry-After` / `X-RateLimit-Reset`. An answer still failing after the retries is an error,
//! never "no match", so the backfill's circuit breaker handles it and records nothing.
#![allow(dead_code)]

use once_cell::sync::Lazy;
use parking_lot::Mutex;
use regex::Regex;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

const ANILIST_URL: &str = "https://graphql.anilist.co";
/// The shortest gap between two requests, whatever the headers say.
pub const MIN_GAP_S: f64 = 1.25;
/// The gap before AniList has said its limit: under its degraded 30 a minute.
const DEFAULT_GAP_S: f64 = 2.2;
/// The gap between two Kitsu requests (episode lists, mappings). Kitsu publishes no limit;
/// this stays well under anything it has been seen to enforce.
pub const KITSU_GAP_S: f64 = 1.5;
/// Kitsu's largest page.
const KITSU_PAGE: usize = 20;
/// Episode lists stop after this many pages (2000 episodes).
const KITSU_MAX_PAGES: usize = 100;
/// MyAnimeList's episode pages: 100 episodes a page, one page every this many seconds.
const MAL_PAGE: usize = 100;
const MAL_MAX_PAGES: usize = 12;
const MAL_GAP_S: f64 = 2.5;
const SEARCH_QUERY: &str = "query ($q: String) { Media(search: $q, type: ANIME) { id title { romaji english } coverImage { extraLarge } bannerImage format } }";
/// anime-core: one AniList entry with what season mapping needs: MAL id, episode count,
/// airing state and its relations (SEQUEL chains, side stories).
const MEDIA_QUERY: &str = "query ($id: Int) { Media(id: $id, type: ANIME) { id idMal episodes duration format status nextAiringEpisode { episode } title { romaji english } description(asHtml: false) genres averageScore seasonYear startDate { year } studios(isMain: true) { nodes { name } } relations { edges { relationType node { id idMal episodes format type status title { romaji english } } } } } }";
const CANDIDATES_QUERY: &str = "query ($q: String) { Page(perPage: 6) { media(search: $q, type: ANIME) { id title { romaji english } coverImage { extraLarge } bannerImage format } } }";
/// anime-core: the "Fix this show" panel's search and one entry by id, with what a pick needs.
const ENTRY_FIELDS: &str = "id title { romaji english } format episodes seasonYear startDate { year } coverImage { medium extraLarge } bannerImage";
/// How many entries the panel's search lists.
pub const ENTRIES_PER_SEARCH: usize = 10;

static PAREN_JUNK_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(
        r"(?i)\s*\([^)]*(?:\d|complete|series|dual|batch|uncensored|audio|subs?|bluray|bd|web|tv|movie|ova|special)[^)]*\)",
    )
    .unwrap()
});
static TRAILING_JUNK_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(
        r"(?i)\s+(?:complete(?:\s+series)?|the\s+anime|tv|batch|seasons?\s+[\d\s+&-]|s\d{1,2}(?:\s*[+&]\s*(?:s?\d{1,2}|sp))*|movies?|ovas?|oads?|specials?|extras?|sp|1080p|720p|2160p|480p|web(?:rip|-?dl)?|bluray|bd(?:rip)?|hevc|x26[45]|av1|10\s?bits?|aac|flac|dual[- ]audio|multi[- ]?subs?|uncensored)(\s*(?:seasons?\s+[\d\s+&-]|movies?|ovas?|oads?|specials?|extras?|s\d{1,2}(?:\s*[+&]\s*(?:s?\d{1,2}|sp))*|[+&]|1080p|720p|2160p|480p|web(?:rip|-?dl)?|bluray|bd(?:rip)?|hevc|x26[45]|av1|10\s?bits?|aac|flac))*\s*$",
    )
    .unwrap()
});

pub fn searchable_name(name: &str) -> String {
    let cleaned = strip_group_tags_pub(name.trim());
    let cleaned = PAREN_JUNK_RE.replace_all(&cleaned, " ").to_string();
    let cleaned = TRAILING_JUNK_RE.replace_all(&cleaned, "").to_string();
    static MULTI_SPACE: Lazy<Regex> = Lazy::new(|| Regex::new(r"\s{2,}").unwrap());
    let cleaned = MULTI_SPACE
        .replace_all(cleaned.trim(), " ")
        .trim_matches(|c: char| " -_+&".contains(c))
        .to_string();
    let parts: Vec<&str> = cleaned.rsplitn(2, " - ").collect();
    if parts.len() == 2 {
        let head = parts[1].trim();
        if !head.is_empty()
            && (looks_like_release_folder_pub(parts[0].trim())
                || season_from_folder_pub(parts[0].trim()).is_some())
        {
            return head.to_string();
        }
    }
    if !cleaned.is_empty() {
        cleaned
    } else {
        strip_group_tags_pub(name.trim())
    }
}

// re-exported parser helpers (thin wrappers to keep this module standalone)
fn strip_group_tags_pub(n: &str) -> String {
    crate::parser::strip_group_tags(n)
}
fn looks_like_release_folder_pub(n: &str) -> bool {
    crate::parser::looks_like_release_folder(n)
}
fn season_from_folder_pub(n: &str) -> Option<u32> {
    crate::parser::season_from_folder(n)
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct ArtHit {
    pub anilist_id: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    pub title: String,
    pub cover_url: String,
    pub format: Option<String>,
    /// anime-core: the wide banner (AniList `bannerImage`, Kitsu `coverImage`), when it has one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub banner_url: Option<String>,
}

/// A non-empty URL string from a JSON value.
fn url_of(v: &serde_json::Value) -> Option<String> {
    v.as_str().map(str::trim).filter(|u| !u.is_empty()).map(str::to_string)
}

pub struct ArtFinder {
    pub cache_dir: PathBuf,
    /// AniList's endpoint (a local server in tests).
    anilist_url: String,
    /// Kitsu's endpoint (a local server in tests).
    kitsu_url: String,
    last_request: Mutex<Option<Instant>>,
    penalty_s: Mutex<f64>,
    /// The pacing gap the last `X-RateLimit-Limit` asked for.
    gap_s: Mutex<f64>,
    /// No request before then (`X-RateLimit-Remaining: 0`, a 429's `Retry-After`).
    hold_until: Mutex<Option<Instant>>,
    client: reqwest::blocking::Client,
    /// anime-core: set to abandon pacing / retry waits (worker shutdown)
    cancel: Arc<AtomicBool>,
    /// anime-core: Kitsu's own pacing (episode titles), apart from AniList's.
    kitsu_last: Mutex<Option<Instant>>,
    kitsu_gap_s: Mutex<f64>,
    /// anime-core: MyAnimeList's site (a local server in tests), read only for episode names
    /// Kitsu doesn't have, at most one page every [`MAL_GAP_S`].
    mal_url: String,
    mal_last: Mutex<Option<Instant>>,
    mal_gap_s: Mutex<f64>,
}

/// anime-core: an AniList entry as season mapping sees it ([`ArtFinder::media`]).
#[derive(Debug, Clone, PartialEq)]
pub struct MediaInfo {
    pub id: i64,
    pub id_mal: Option<i64>,
    /// The official episode count; `None` while AniList doesn't know it.
    pub episodes: Option<i64>,
    /// `TV`, `TV_SHORT`, `ONA`, `OVA`, `SPECIAL`, `MOVIE`, …
    pub format: Option<String>,
    /// `FINISHED`, `RELEASING`, `NOT_YET_RELEASED`, …
    pub status: Option<String>,
    /// The number of the next episode to air, while it airs.
    pub next_airing_episode: Option<i64>,
    /// Minutes per episode.
    pub duration: Option<i64>,
    pub title: String,
    /// The romaji title, when AniList gives one (`title` prefers the English).
    pub romaji: Option<String>,
    pub relations: Vec<MediaRelation>,
    /// The synopsis as AniList has it (`asHtml: false` still carries `<br>`, `<i>` and
    /// entities); [`crate::about::clean_description`] makes it readable.
    pub description: Option<String>,
    pub genres: Vec<String>,
    /// AniList's weighted average score, 0–100.
    pub average_score: Option<i64>,
    /// The season's year (`seasonYear`, else the start date's).
    pub year: Option<i64>,
    /// The first main studio.
    pub studio: Option<String>,
}

/// One relation edge of a [`MediaInfo`].
#[derive(Debug, Clone, PartialEq)]
pub struct MediaRelation {
    /// `SEQUEL`, `PREQUEL`, `SIDE_STORY`, …
    pub relation: String,
    pub id: i64,
    pub id_mal: Option<i64>,
    pub episodes: Option<i64>,
    pub format: Option<String>,
    /// `ANIME` or `MANGA`.
    pub media_type: Option<String>,
    pub status: Option<String>,
    pub title: String,
}

/// anime-core: one episode of a provider's list ([`ArtFinder::kitsu_episodes`]).
#[derive(Debug, Clone, PartialEq)]
pub struct ProviderEpisode {
    pub number: i64,
    /// English title (`en_us`, else `en`).
    pub english: Option<String>,
    /// Romanised title (`en_jp`).
    pub romaji: Option<String>,
    /// `"filler"` or `"recap"` where MyAnimeList marks the episode so (Kitsu lists none).
    pub kind: Option<&'static str>,
}

/// A Kitsu entry's episode list.
#[derive(Debug, Clone, PartialEq)]
pub struct ProviderList {
    pub kitsu_id: String,
    /// The entry's own `episodeCount`, when Kitsu has one.
    pub episode_count: Option<i64>,
    pub episodes: Vec<ProviderEpisode>,
}

fn title_of(v: &serde_json::Value) -> String {
    v["english"].as_str().filter(|s| !s.trim().is_empty()).or(v["romaji"].as_str()).unwrap_or("").trim().to_string()
}

fn media_of(m: &serde_json::Value) -> Option<MediaInfo> {
    let id = m["id"].as_i64()?;
    let relations = m["relations"]["edges"]
        .as_array()
        .map(|edges| {
            edges
                .iter()
                .filter_map(|e| {
                    let n = &e["node"];
                    Some(MediaRelation {
                        relation: e["relationType"].as_str()?.to_string(),
                        id: n["id"].as_i64()?,
                        id_mal: n["idMal"].as_i64(),
                        episodes: n["episodes"].as_i64(),
                        format: n["format"].as_str().map(str::to_string),
                        media_type: n["type"].as_str().map(str::to_string),
                        status: n["status"].as_str().map(str::to_string),
                        title: title_of(&n["title"]),
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    Some(MediaInfo {
        romaji: m["title"]["romaji"].as_str().map(str::to_string),
        id,
        id_mal: m["idMal"].as_i64(),
        episodes: m["episodes"].as_i64(),
        format: m["format"].as_str().map(str::to_string),
        status: m["status"].as_str().map(str::to_string),
        next_airing_episode: m["nextAiringEpisode"]["episode"].as_i64(),
        duration: m["duration"].as_i64().filter(|d| *d > 0),
        title: title_of(&m["title"]),
        relations,
        description: text_of(&m["description"]),
        genres: m["genres"].as_array().map(|g| g.iter().filter_map(text_of).collect()).unwrap_or_default(),
        average_score: m["averageScore"].as_i64().filter(|s| *s > 0),
        year: m["seasonYear"].as_i64().or(m["startDate"]["year"].as_i64()).filter(|y| *y > 0),
        studio: m["studios"]["nodes"].as_array().and_then(|n| n.iter().find_map(|x| text_of(&x["name"]))),
    })
}

/// anime-core: a search or `Media(id:)` answer's entry as the "Fix this show" panel lists it.
fn entry_of(m: &serde_json::Value) -> Option<crate::types::MatchCandidate> {
    let id = m["id"].as_i64()?;
    let title = title_of(&m["title"]);
    let romaji = text_of(&m["title"]["romaji"]).filter(|r| *r != title);
    Some(crate::types::MatchCandidate {
        anilist_id: id,
        title: if title.is_empty() { format!("AniList {id}") } else { title },
        romaji,
        format: text_of(&m["format"]),
        episodes: m["episodes"].as_i64().filter(|e| *e > 0),
        year: m["seasonYear"].as_i64().or(m["startDate"]["year"].as_i64()).filter(|y| *y > 0),
        cover_url: url_of(&m["coverImage"]["extraLarge"]),
        banner_url: url_of(&m["bannerImage"]),
        thumb_url: url_of(&m["coverImage"]["medium"]).or_else(|| url_of(&m["coverImage"]["extraLarge"])),
        thumb_path: None,
        pinned: false,
    })
}

/// The episodes of one MyAnimeList episode page: each row's number, its English name (the
/// row's link), its romanised one (the line under it, before the Japanese in brackets) and its
/// type where MyAnimeList marks one (`<span class="… icon-episode-type-bg">Filler</span>` or
/// `Recap`, just before the link).
pub(crate) fn parse_mal_episodes(html: &str) -> Vec<ProviderEpisode> {
    static NUMBER: Lazy<Regex> = Lazy::new(|| Regex::new(r#"class="episode-number[^"]*"\s+data-raw="(\d+)""#).unwrap());
    // a marked episode's type span comes before the link
    static TITLE: Lazy<Regex> =
        Lazy::new(|| Regex::new(r#"class="episode-title[^"]*">\s*(?:<span [^>]*>[^<]*</span>\s*)?<a [^>]*>([^<]*)</a>"#).unwrap());
    static ROMAJI: Lazy<Regex> = Lazy::new(|| Regex::new(r#"<span class="di-ib">([^<]*)</span>"#).unwrap());
    static KIND: Lazy<Regex> = Lazy::new(|| Regex::new(r#"<span class="[^"]*\bicon-episode-type-bg\b[^"]*">\s*([A-Za-z]+)\s*</span>"#).unwrap());
    let decode = |s: &str| -> Option<String> {
        let s = s
            .replace("&nbsp;", " ")
            .replace("&quot;", "\"")
            .replace("&#039;", "'")
            .replace("&#39;", "'")
            .replace("&lt;", "<")
            .replace("&gt;", ">")
            .replace("&amp;", "&");
        let s = s.split_whitespace().collect::<Vec<_>>().join(" ");
        (!s.is_empty()).then_some(s)
    };
    html.split(r#"<tr class="episode-list-data">"#)
        .skip(1)
        .filter_map(|row| {
            let number = NUMBER.captures(row)?.get(1)?.as_str().parse().ok()?;
            let english = TITLE.captures(row).and_then(|c| decode(c.get(1)?.as_str()));
            // "Torivane: Kumoishi no Michi&nbsp;(トリヴァネ 雲石の道)": the part before the Japanese
            let romaji = ROMAJI.captures(row).and_then(|c| {
                let line = c.get(1)?.as_str();
                decode(line.split("&nbsp;(").next().unwrap_or(line))
            });
            let kind = KIND.captures(row).and_then(|c| match c.get(1)?.as_str().to_ascii_lowercase().as_str() {
                "filler" => Some("filler"),
                "recap" => Some("recap"),
                _ => None,
            });
            Some(ProviderEpisode { number, english, romaji, kind })
        })
        .collect()
}

/// A non-empty, trimmed title string.
fn text_of(v: &serde_json::Value) -> Option<String> {
    v.as_str().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string)
}

#[derive(Debug)]
pub struct ArtFinderError(pub String);

impl ArtFinder {
    pub fn new(cache_dir: PathBuf) -> Self {
        let client = reqwest::blocking::ClientBuilder::new()
            .timeout(Duration::from_secs(12))
            .user_agent("AnimeLibrary/2.0 (local library tool)")
            .build()
            .expect("reqwest client");
        Self {
            cache_dir,
            anilist_url: ANILIST_URL.into(),
            kitsu_url: "https://kitsu.io/api/edge/anime".into(),
            last_request: Mutex::new(None),
            penalty_s: Mutex::new(0.0),
            gap_s: Mutex::new(DEFAULT_GAP_S),
            hold_until: Mutex::new(None),
            client,
            cancel: Arc::new(AtomicBool::new(false)),
            kitsu_last: Mutex::new(None),
            kitsu_gap_s: Mutex::new(KITSU_GAP_S),
            mal_url: "https://myanimelist.net".into(),
            mal_last: Mutex::new(None),
            mal_gap_s: Mutex::new(MAL_GAP_S),
        }
    }

    /// Tests: no pacing gaps (AniList's and Kitsu's).
    #[cfg(test)]
    pub(crate) fn without_pacing(self) -> Self {
        *self.gap_s.lock() = 0.0;
        *self.kitsu_gap_s.lock() = 0.0;
        *self.mal_gap_s.lock() = 0.0;
        self
    }

    /// Point at another MyAnimeList site (tests use a local server).
    pub fn with_mal(mut self, mal: &str) -> Self {
        self.mal_url = mal.into();
        self
    }

    /// Point at other AniList / Kitsu endpoints (tests use a local server).
    pub fn with_endpoints(mut self, anilist: &str, kitsu: &str) -> Self {
        self.anilist_url = anilist.into();
        self.kitsu_url = kitsu.into();
        self
    }

    /// Share a cancel flag: once set, pacing and retry waits return at once.
    pub fn with_cancel(mut self, cancel: Arc<AtomicBool>) -> Self {
        self.cancel = cancel;
        self
    }

    fn sleep(&self, d: Duration) {
        let end = Instant::now() + d;
        while !self.cancel.load(Ordering::SeqCst) {
            let left = end.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            std::thread::sleep(left.min(Duration::from_millis(100)));
        }
    }

    fn pacing(&self) {
        let shared = ANILIST_HOLDS.lock().get(&self.anilist_url).copied();
        let hold = (*self.hold_until.lock()).max(shared);
        if let Some(until) = hold {
            self.sleep(until.saturating_duration_since(Instant::now()));
            *self.hold_until.lock() = None;
        }
        let gap = *self.gap_s.lock() + *self.penalty_s.lock();
        let mut last = self.last_request.lock();
        if let Some(t) = *last {
            let elapsed = t.elapsed().as_secs_f64();
            if elapsed < gap {
                self.sleep(Duration::from_secs_f64(gap - elapsed));
            }
        }
        *last = Some(Instant::now());
    }

    fn note_success(&self) {
        let mut p = self.penalty_s.lock();
        *p = (*p - 0.5).max(0.0);
    }

    fn note_error(&self, seconds: f64) {
        let mut p = self.penalty_s.lock();
        *p = (*p + seconds).min(30.0);
    }

    /// Reads AniList's rate-limit headers: the pacing gap follows `X-RateLimit-Limit`, and an
    /// exhausted `X-RateLimit-Remaining` holds every request until `X-RateLimit-Reset`.
    fn note_rate_headers(&self, headers: &reqwest::header::HeaderMap) {
        let num = |k: &str| header_secs(headers, k);
        if let Some(limit) = num("X-RateLimit-Limit").filter(|l| *l > 0.0) {
            // a tenth under the limit, never faster than MIN_GAP_S
            // bounded both ways: a "limit" of 1e-300 would mean a gap of 1e301 seconds
            *self.gap_s.lock() = (66.0 / limit).clamp(MIN_GAP_S, 10.0);
        }
        if num("X-RateLimit-Remaining").is_some_and(|r| r <= 1.0) {
            let wait = num("X-RateLimit-Reset")
                .map(|reset| {
                    let now = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map(|d| d.as_secs_f64())
                        .unwrap_or(0.0);
                    reset - now
                })
                .filter(|w| *w > 0.0 && *w < 300.0)
                .unwrap_or(60.0);
            self.hold_for(wait);
        }
    }

    fn hold_for(&self, seconds: f64) {
        let until = Instant::now() + Duration::from_secs_f64(seconds.clamp(0.0, 300.0));
        let mut h = self.hold_until.lock();
        if h.is_none_or(|t| t < until) {
            *h = Some(until);
        }
        // the Fix panel's finders are fresh instances: they must see the worker's hold too
        let mut all = ANILIST_HOLDS.lock();
        all.retain(|_, t| *t > Instant::now());
        let shared = all.entry(self.anilist_url.clone()).or_insert(until);
        *shared = (*shared).max(until);
    }

    fn post_graphql(&self, query: &str, vars: &serde_json::Value) -> Result<reqwest::blocking::Response, ArtFinderError> {
        self.pacing();
        let resp = self
            .client
            .post(&self.anilist_url)
            .json(&serde_json::json!({"query": query, "variables": vars}))
            .send()
            .map_err(|e| ArtFinderError(format!("anilist: {e}")))?;
        self.note_rate_headers(resp.headers());
        Ok(resp)
    }

    fn graphql(&self, query: &str, q: &str) -> Result<serde_json::Value, ArtFinderError> {
        self.graphql_vars(query, &serde_json::json!({ "q": q }))
    }

    /// One AniList query, retried twice on 429 / 5xx after the wait the answer asks for. An
    /// answer that is still not a success is an error, never "no match" (a 429's body has
    /// `data: null`, which reads like one). A 404 is AniList's "no match" for `Media(search:)`.
    fn graphql_vars(&self, query: &str, vars: &serde_json::Value) -> Result<serde_json::Value, ArtFinderError> {
        let q = vars;
        let mut resp = self.post_graphql(query, q)?;
        for _ in 0..2 {
            let status = resp.status().as_u16();
            if ![429, 500, 502, 503, 504].contains(&status) {
                break;
            }
            let delay = header_secs(resp.headers(), "Retry-After").unwrap_or(15.0).clamp(1.0, 120.0);
            if status == 429 {
                self.hold_for(delay);
            }
            self.note_error(delay.min(15.0));
            self.sleep(Duration::from_secs_f64(delay));
            if self.cancel.load(Ordering::SeqCst) {
                return Err(ArtFinderError("cancelled".into()));
            }
            resp = self.post_graphql(query, q)?;
        }
        let status = resp.status();
        if !status.is_success() && status.as_u16() != 404 {
            return Err(ArtFinderError(format!("anilist: HTTP {}", status.as_u16())));
        }
        let body: serde_json::Value = json_capped(resp).map_err(|e| ArtFinderError(format!("anilist: {e}")))?;
        // a 404 is a clean miss only when AniList says so (`errors[].status == 404`)
        if status.as_u16() == 404
            && !body["errors"].as_array().is_some_and(|e| e.iter().any(|x| x["status"].as_i64() == Some(404)))
        {
            return Err(ArtFinderError("anilist: HTTP 404".into()));
        }
        Ok(body)
    }

    pub fn search(&self, name: &str) -> Result<Option<ArtHit>, ArtFinderError> {
        let query = searchable_name(name);
        if query.is_empty() {
            return Ok(None);
        }
        let data = self.graphql(SEARCH_QUERY, &query)?;
        self.note_success();
        let media = &data["data"]["Media"];
        let cover = media["coverImage"]["extraLarge"].as_str();
        match cover {
            Some(url) if !url.is_empty() => Ok(Some(ArtHit {
                anilist_id: media["id"].as_i64(),
                provider: None,
                title: media["title"]["english"]
                    .as_str()
                    .or(media["title"]["romaji"].as_str())
                    .unwrap_or(&query)
                    .to_string(),
                cover_url: url.to_string(),
                format: media["format"].as_str().map(|s| s.to_string()),
                banner_url: url_of(&media["bannerImage"]),
            })),
            _ => Ok(None),
        }
    }

    fn search_kitsu(&self, query: &str) -> Result<Option<ArtHit>, ArtFinderError> {
        self.pacing();
        let resp = self
            .client
            .get(&self.kitsu_url)
            .query(&[("filter[text]", query), ("page[limit]", "1")])
            .header("Accept", "application/vnd.api+json")
            .send()
            .map_err(|e| ArtFinderError(format!("kitsu: {}", e)))?;
        if !resp.status().is_success() {
            return Err(ArtFinderError(format!("kitsu: HTTP {}", resp.status().as_u16())));
        }
        let data: serde_json::Value = json_capped(resp)
            .map_err(|e| ArtFinderError(format!("kitsu: {}", e)))?;
        let first = data["data"].as_array().and_then(|a| a.first());
        let Some(entry) = first else { return Ok(None) };
        let attr = &entry["attributes"];
        let poster = &attr["posterImage"];
        let cover = poster["original"].as_str().or(poster["large"].as_str());
        let Some(cover) = cover else { return Ok(None) };
        let titles = &attr["titles"];
        let banner = url_of(&attr["coverImage"]["original"]).or_else(|| url_of(&attr["coverImage"]["large"]));
        Ok(Some(ArtHit {
            anilist_id: None,
            provider: Some("kitsu".into()),
            title: titles["en"]
                .as_str()
                .or(titles["en_jp"].as_str())
                .unwrap_or(query)
                .to_string(),
            cover_url: cover.to_string(),
            format: attr["subtype"].as_str().map(|s| s.to_string()),
            banner_url: banner,
        }))
    }

    /// AniList, else Kitsu. An AniList error falls back to Kitsu too (see
    /// [`resolve_strict`](Self::resolve_strict) for the queues).
    pub fn resolve(&self, name: &str) -> Result<Option<ArtHit>, ArtFinderError> {
        let query = searchable_name(name);
        if query.is_empty() {
            return Ok(None);
        }
        let result = self.search(name).unwrap_or_default();
        match result {
            None => self.search_kitsu(&query),
            some => Ok(some),
        }
    }

    /// AniList, and Kitsu only when AniList answered "no match". An AniList error (transport,
    /// 429, 5xx) is returned as is: the caller retries later instead of settling for Kitsu's
    /// art or recording a miss.
    pub fn resolve_strict(&self, name: &str) -> Result<Option<ArtHit>, ArtFinderError> {
        let query = searchable_name(name);
        if query.is_empty() {
            return Ok(None);
        }
        match self.search(name)? {
            None => self.search_kitsu(&query),
            some => Ok(some),
        }
    }

    pub fn search_candidates(&self, name: &str) -> Vec<ArtHit> {
        self.candidates(name).unwrap_or_default()
    }

    /// The cover switcher's candidates, with transport errors kept (the banner
    /// backfill must tell "AniList is down" from "no match").
    pub fn candidates(&self, name: &str) -> Result<Vec<ArtHit>, ArtFinderError> {
        let query = searchable_name(name);
        if query.is_empty() {
            return Ok(Vec::new());
        }
        let data = self.graphql(CANDIDATES_QUERY, &query)?;
        self.note_success();
        let media = data["data"]["Page"]["media"].as_array();
        let mut out = Vec::new();
        if let Some(entries) = media {
            for entry in entries {
                if let Some(url) = entry["coverImage"]["extraLarge"].as_str() {
                    if url.is_empty() {
                        continue;
                    }
                    out.push(ArtHit {
                        anilist_id: entry["id"].as_i64(),
                        provider: None,
                        title: entry["title"]["english"]
                            .as_str()
                            .or(entry["title"]["romaji"].as_str())
                            .unwrap_or(&query)
                            .to_string(),
                        cover_url: url.to_string(),
                        format: entry["format"].as_str().map(|s| s.to_string()),
                        banner_url: url_of(&entry["bannerImage"]),
                    });
                }
            }
        }
        Ok(out)
    }

    /// anime-core: the match a title's poster came from (`choice`, the cover switcher's
    /// index; 0 is the plain search), for its banner. With `anilist_only` (the poster is
    /// AniList's) only AniList is asked: a Kitsu cover is never another match's banner. Errors
    /// pass through (see [`resolve_strict`](Self::resolve_strict)).
    pub fn banner_for(&self, name: &str, choice: i64, anilist_only: bool) -> Result<Option<ArtHit>, ArtFinderError> {
        if choice > 0 {
            let all = self.candidates(name)?;
            return Ok(all.get(choice as usize).or(all.first()).cloned());
        }
        if anilist_only { self.search(name) } else { self.resolve_strict(name) }
    }

    /// anime-core: the AniList id of the match a title's poster came from (`choice` as in
    /// [`banner_for`](Self::banner_for)). `Ok(None)` when AniList has no match; errors pass
    /// through.
    pub fn anilist_match(&self, name: &str, choice: i64) -> Result<Option<i64>, ArtFinderError> {
        if choice > 0 {
            let all = self.candidates(name)?;
            return Ok(all.get(choice as usize).or(all.first()).and_then(|h| h.anilist_id));
        }
        Ok(self.search(name)?.and_then(|h| h.anilist_id))
    }

    /// anime-core: a free-text AniList search for the "Fix this show" panel: up to
    /// [`ENTRIES_PER_SEARCH`] entries in AniList's order. The query is used as typed. Errors pass
    /// through.
    pub fn search_entries(&self, query: &str) -> Result<Vec<crate::types::MatchCandidate>, ArtFinderError> {
        let query = query.trim();
        if query.is_empty() {
            return Ok(Vec::new());
        }
        let q = format!("query ($q: String, $n: Int) {{ Page(perPage: $n) {{ media(search: $q, type: ANIME) {{ {ENTRY_FIELDS} }} }} }}");
        let data = self.graphql_vars(&q, &serde_json::json!({ "q": query, "n": ENTRIES_PER_SEARCH }))?;
        self.note_success();
        Ok(data["data"]["Page"]["media"].as_array().map(|a| a.iter().filter_map(entry_of).collect()).unwrap_or_default())
    }

    /// anime-core: one AniList entry by id as the panel shows it (title, format, year, count,
    /// cover, banner). `Ok(None)` when AniList has no such entry.
    pub fn entry(&self, id: i64) -> Result<Option<crate::types::MatchCandidate>, ArtFinderError> {
        let q = format!("query ($id: Int) {{ Media(id: $id, type: ANIME) {{ {ENTRY_FIELDS} }} }}");
        let data = self.graphql_vars(&q, &serde_json::json!({ "id": id }))?;
        self.note_success();
        Ok(entry_of(&data["data"]["Media"]))
    }

    /// anime-core: a small copy of an entry's cover for the panel's list, kept in
    /// `match/{id}.{ext}` (downloaded once). The absolute path, or `None` when it didn't come.
    pub fn preview_cover(&self, anilist_id: i64, url: &str) -> Option<PathBuf> {
        let dir = self.cache_dir.join("match");
        for ext in ["jpg", "jpeg", "png", "webp"] {
            let p = dir.join(format!("{anilist_id}.{ext}"));
            if p.is_file() {
                return Some(p);
            }
        }
        let (bytes, suffix) = self.fetch_image(url)?;
        std::fs::create_dir_all(&dir).ok()?;
        let target = dir.join(format!("{anilist_id}.{suffix}"));
        match write_then_rename(&dir.join(format!(".{anilist_id}.tmp")), &target, &bytes) {
            Saved::Done => Some(target),
            _ => None,
        }
    }

    /// anime-core: one AniList entry by id, with its relations. `Ok(None)` when AniList says
    /// there is no such entry.
    pub fn media(&self, id: i64) -> Result<Option<MediaInfo>, ArtFinderError> {
        let data = self.graphql_vars(MEDIA_QUERY, &serde_json::json!({ "id": id }))?;
        self.note_success();
        Ok(media_of(&data["data"]["Media"]))
    }

    /// anime-core: the AniList id Kitsu maps its best entry for a name to (Kitsu's search
    /// forgives misspellings AniList's doesn't: a dropped letter, a joined or split word). Kitsu guesses
    /// freely, so the caller checks the entry against the files. Errors pass through.
    pub fn kitsu_anilist_id(&self, name: &str) -> Result<Option<(i64, String)>, ArtFinderError> {
        let query = searchable_name(name);
        if query.is_empty() {
            return Ok(None);
        }
        self.kitsu_pacing();
        let resp = self
            .client
            .get(&self.kitsu_url)
            .query(&[
                ("filter[text]", query.as_str()),
                ("page[limit]", "1"),
                ("include", "mappings"),
                ("fields[anime]", "canonicalTitle,mappings"),
                ("fields[mappings]", "externalSite,externalId"),
            ])
            .header("Accept", "application/vnd.api+json")
            .send()
            .map_err(|e| ArtFinderError(format!("kitsu: {}", e)))?;
        // nothing there: an answer, not a failure
        if resp.status().as_u16() == 404 {
            return Ok(None);
        }
        if !resp.status().is_success() {
            return Err(ArtFinderError(format!("kitsu: HTTP {}", resp.status().as_u16())));
        }
        let data: serde_json::Value = json_capped(resp).map_err(|e| ArtFinderError(format!("kitsu: {}", e)))?;
        let canonical = data["data"][0]["attributes"]["canonicalTitle"].as_str().unwrap_or_default().to_string();
        Ok(data["included"]
            .as_array()
            .and_then(|all| {
                all.iter().find_map(|m| {
                    let a = &m["attributes"];
                    (a["externalSite"].as_str() == Some("anilist/anime")).then(|| a["externalId"].as_str()?.trim().parse::<i64>().ok()).flatten()
                })
            })
            .map(|id| (id, canonical)))
    }

    fn kitsu_pacing(&self) {
        let gap = *self.kitsu_gap_s.lock();
        let mut last = self.kitsu_last.lock();
        if let Some(t) = *last {
            let elapsed = t.elapsed().as_secs_f64();
            if elapsed < gap {
                self.sleep(Duration::from_secs_f64(gap - elapsed));
            }
        }
        *last = Some(Instant::now());
    }

    /// Kitsu's API root (`…/api/edge`), from the anime endpoint.
    fn kitsu_base(&self) -> &str {
        self.kitsu_url.trim_end_matches('/').trim_end_matches("/anime")
    }

    /// One Kitsu GET, paced, retried twice on 429 / 5xx after `Retry-After`. `Ok(None)` for a
    /// 404 (Kitsu hides some entries, adult ones among them, from anonymous requests: no such
    /// entry, for us); anything else but a success is an error, never an empty answer.
    fn kitsu_get(&self, path: &str, query: &[(&str, String)]) -> Result<Option<serde_json::Value>, ArtFinderError> {
        let url = format!("{}{}", self.kitsu_base(), path);
        let send = || -> Result<reqwest::blocking::Response, ArtFinderError> {
            self.kitsu_pacing();
            self.client
                .get(&url)
                .query(query)
                .header("Accept", "application/vnd.api+json")
                .send()
                .map_err(|e| ArtFinderError(format!("kitsu: {e}")))
        };
        let mut resp = send()?;
        for _ in 0..2 {
            let status = resp.status().as_u16();
            if ![429, 500, 502, 503, 504].contains(&status) {
                break;
            }
            let delay = header_secs(resp.headers(), "Retry-After").unwrap_or(20.0).clamp(1.0, 120.0);
            // slow down for the rest of this run: twice the gap, at most 10 s
            {
                let mut gap = self.kitsu_gap_s.lock();
                *gap = (*gap * 2.0).min(10.0);
            }
            self.sleep(Duration::from_secs_f64(delay));
            if self.cancel.load(Ordering::SeqCst) {
                return Err(ArtFinderError("cancelled".into()));
            }
            resp = send()?;
        }
        let status = resp.status();
        if status.as_u16() == 404 {
            return Ok(None);
        }
        if !status.is_success() {
            return Err(ArtFinderError(format!("kitsu: HTTP {}", status.as_u16())));
        }
        json_capped(resp).map(Some).map_err(|e| ArtFinderError(format!("kitsu: {e}")))
    }

    /// The Kitsu entry an external id maps to: (kitsu id, episodeCount). `None` when Kitsu has
    /// no mapping, or maps the id to more than one entry.
    fn kitsu_mapping(&self, site: &str, id: i64) -> Result<Option<(String, Option<i64>)>, ArtFinderError> {
        let data = self.kitsu_get(
            "/mappings",
            &[
                ("filter[externalSite]", site.to_string()),
                ("filter[externalId]", id.to_string()),
                ("include", "item".to_string()),
            ],
        )?;
        let Some(data) = data else { return Ok(None) };
        let mut found: Vec<(String, Option<i64>)> = Vec::new();
        for inc in data["included"].as_array().into_iter().flatten() {
            if inc["type"].as_str() != Some("anime") {
                continue;
            }
            let Some(kid) = inc["id"].as_str().map(str::to_string) else { continue };
            if !found.iter().any(|(k, _)| *k == kid) {
                found.push((kid, inc["attributes"]["episodeCount"].as_i64()));
            }
        }
        Ok(if found.len() == 1 { found.pop() } else { None })
    }

    /// anime-core: the episode list of the Kitsu entry an AniList entry maps to (through
    /// Kitsu's AniList mapping, else its MyAnimeList one). `Ok(None)` when Kitsu has no such
    /// entry. Paged 20 at a time, Kitsu-paced.
    pub fn kitsu_episodes(&self, anilist_id: i64, mal_id: Option<i64>) -> Result<Option<ProviderList>, ArtFinderError> {
        let mut mapping = self.kitsu_mapping("anilist/anime", anilist_id)?;
        if mapping.is_none() {
            if let Some(mal) = mal_id {
                mapping = self.kitsu_mapping("myanimelist/anime", mal)?;
            }
        }
        let Some((kitsu_id, episode_count)) = mapping else { return Ok(None) };
        let mut episodes: Vec<ProviderEpisode> = Vec::new();
        for page in 0..KITSU_MAX_PAGES {
            let data = self.kitsu_get(
                &format!("/anime/{kitsu_id}/episodes"),
                &[
                    ("page[limit]", KITSU_PAGE.to_string()),
                    ("page[offset]", (page * KITSU_PAGE).to_string()),
                    ("sort", "number".to_string()),
                    ("fields[episodes]", "number,titles".to_string()),
                ],
            )?;
            // the entry is hidden from us: no list at all (a later page vanishing: what we have)
            let Some(data) = data else {
                if page == 0 {
                    return Ok(None);
                }
                break;
            };
            let rows = data["data"].as_array().cloned().unwrap_or_default();
            for r in &rows {
                let a = &r["attributes"];
                let Some(number) = a["number"].as_i64() else { continue };
                let t = &a["titles"];
                episodes.push(ProviderEpisode {
                    number,
                    english: text_of(&t["en_us"]).or_else(|| text_of(&t["en"])),
                    romaji: text_of(&t["en_jp"]),
                    kind: None,
                });
            }
            let total = data["meta"]["count"].as_u64().map(|c| c as usize);
            if rows.len() < KITSU_PAGE || total.is_some_and(|t| (page + 1) * KITSU_PAGE >= t) {
                break;
            }
        }
        Ok(Some(ProviderList { kitsu_id, episode_count, episodes }))
    }

    /// anime-core: a MyAnimeList entry's episode names, from its episode pages (100 a page).
    /// `Ok(None)` when MyAnimeList has no such entry or lists none. Asked only for the entries
    /// whose Kitsu list has no names (Kitsu stopped naming new episodes years ago).
    pub fn mal_episodes(&self, mal_id: i64) -> Result<Option<Vec<ProviderEpisode>>, ArtFinderError> {
        let mut episodes: Vec<ProviderEpisode> = Vec::new();
        for page in 0..MAL_MAX_PAGES {
            {
                let gap = *self.mal_gap_s.lock();
                let mut last = self.mal_last.lock();
                if let Some(t) = *last {
                    let elapsed = t.elapsed().as_secs_f64();
                    if elapsed < gap {
                        self.sleep(Duration::from_secs_f64(gap - elapsed));
                    }
                }
                *last = Some(Instant::now());
            }
            if self.cancel.load(Ordering::SeqCst) {
                return Err(ArtFinderError("cancelled".into()));
            }
            let url = format!("{}/anime/{mal_id}/x/episode", self.mal_url.trim_end_matches('/'));
            let resp = self
                .client
                .get(&url)
                .query(&[("offset", (page * MAL_PAGE).to_string())])
                .send()
                .map_err(|e| ArtFinderError(format!("myanimelist: {e}")))?;
            if resp.status().as_u16() == 404 {
                break;
            }
            if !resp.status().is_success() {
                return Err(ArtFinderError(format!("myanimelist: HTTP {}", resp.status().as_u16())));
            }
            let html = resp.text().map_err(|e| ArtFinderError(format!("myanimelist: {e}")))?;
            let rows = parse_mal_episodes(&html);
            let n = rows.len();
            episodes.extend(rows);
            if n < MAL_PAGE {
                break;
            }
        }
        Ok((!episodes.is_empty()).then_some(episodes))
    }

    /// Download a poster into `title/{id}_poster.{ext}` (atomic rename).
    /// `None` on transport errors, non-2xx statuses and non-image content
    /// types, so an HTTP error page is never saved as a poster.
    pub fn download(&self, title_id: i64, cover_url: &str) -> Option<String> {
        let (bytes, suffix) = self.fetch_image(cover_url)?;
        let out_dir = self.cache_dir.join("title");
        std::fs::create_dir_all(&out_dir).ok()?;
        let rel = format!("title/{}_poster.{}", title_id, suffix);
        let target = self.cache_dir.join(&rel);
        let tmp = self.cache_dir.join(format!("title/.{}_poster.tmp", title_id));
        match write_then_rename(&tmp, &target, &bytes) {
            Saved::Done => Some(rel),
            _ => None,
        }
    }

    /// anime-core: download a banner into `banner/{id}.{ext}` (atomic rename;
    /// a copy under another extension is removed). The same guards as
    /// [`Self::download`]: an HTTP error page is never saved as a banner.
    pub fn download_banner(&self, title_id: i64, banner_url: &str) -> Option<String> {
        match self.save_banner(title_id, banner_url) {
            BannerSave::Saved(rel) => Some(rel),
            _ => None,
        }
    }

    /// [`download_banner`](Self::download_banner), telling a failed download from a file the
    /// app holds open ([`BannerSave::Busy`]: the image cache is reading the old banner; try
    /// again later, it says nothing about the URL).
    pub fn save_banner(&self, title_id: i64, banner_url: &str) -> BannerSave {
        let Some((bytes, suffix)) = self.fetch_image(banner_url) else { return BannerSave::Failed };
        let out_dir = self.cache_dir.join("banner");
        if std::fs::create_dir_all(&out_dir).is_err() {
            return BannerSave::Failed;
        }
        let rel = format!("banner/{}.{}", title_id, suffix);
        let tmp = out_dir.join(format!(".{}.tmp", title_id));
        match write_then_rename(&tmp, &self.cache_dir.join(&rel), &bytes) {
            Saved::Done => {
                remove_banners(&self.cache_dir, title_id, Some(&suffix));
                BannerSave::Saved(rel)
            }
            Saved::Busy => BannerSave::Busy,
            Saved::Failed => BannerSave::Failed,
        }
    }

    /// An image's bytes and file extension. `None` on transport errors, non-2xx
    /// statuses, non-image content types and empty bodies.
    fn fetch_image(&self, url: &str) -> Option<(Vec<u8>, String)> {
        let mut resp = self
            .client
            .get(url)
            .timeout(Duration::from_secs(12))
            .send()
            .ok()?
            .error_for_status()
            .ok()?;
        let is_image = resp
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .map(|v| v.trim().to_ascii_lowercase().starts_with("image/"))
            .unwrap_or(false);
        if !is_image {
            return None;
        }
        // capped: a poster is a few hundred KB, and a bad CDN reply mustn't fill memory
        if resp.content_length().is_some_and(|n| n > MAX_IMAGE_BYTES) {
            return None;
        }
        let mut bytes = Vec::new();
        std::io::Read::read_to_end(&mut std::io::Read::take(&mut resp, MAX_IMAGE_BYTES + 1), &mut bytes).ok()?;
        if bytes.is_empty() || bytes.len() as u64 > MAX_IMAGE_BYTES {
            return None;
        }
        let suffix = url
            .split('?')
            .next()
            .and_then(|p| Path::new(p).extension().map(|e| e.to_string_lossy().to_lowercase()))
            .filter(|e| ["jpg", "jpeg", "png", "webp"].contains(&e.as_str()))
            .unwrap_or_else(|| "jpg".to_string());
        Some((bytes, suffix))
    }
}

/// What [`ArtFinder::save_banner`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BannerSave {
    /// Saved; the relative path (`banner/{id}.{ext}`).
    Saved(String),
    /// No image (transport error, HTTP error, not an image, empty) or the file couldn't be written.
    Failed,
    /// The image arrived but the old file stayed locked (open in the app's image cache).
    Busy,
}

enum Saved {
    Done,
    Failed,
    Busy,
}

/// Write `bytes` to `tmp`, then rename it over `target`. A rename refused while something
/// holds `target` open (Windows' image cache) is retried for about a second before giving up as
/// `Busy`. The temporary file never outlives a failure.
fn write_then_rename(tmp: &Path, target: &Path, bytes: &[u8]) -> Saved {
    if std::fs::write(tmp, bytes).is_err() {
        let _ = std::fs::remove_file(tmp);
        return Saved::Failed;
    }
    // access denied, or a sharing / lock violation (Windows error 32 / 33)
    let locked = |e: &std::io::Error| e.kind() == std::io::ErrorKind::PermissionDenied || matches!(e.raw_os_error(), Some(32 | 33));
    for attempt in 0..6 {
        match std::fs::rename(tmp, target) {
            Ok(()) => return Saved::Done,
            Err(e) if attempt < 5 && locked(&e) => std::thread::sleep(Duration::from_millis(200)),
            Err(e) => {
                let _ = std::fs::remove_file(tmp);
                return if locked(&e) { Saved::Busy } else { Saved::Failed };
            }
        }
    }
    let _ = std::fs::remove_file(tmp);
    Saved::Busy
}

/// anime-core: remove the temporary files an interrupted download left (`banner/.{id}.tmp`,
/// `title/.{id}_poster.tmp`).
pub fn sweep_temp_files(cache_dir: &Path) {
    for dir in ["banner", "title"] {
        let Ok(rd) = std::fs::read_dir(cache_dir.join(dir)) else { continue };
        for e in rd.flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            if name.starts_with('.') && name.ends_with(".tmp") {
                let _ = std::fs::remove_file(e.path());
            }
        }
    }
}

/// anime-core: delete a title's banner files (all extensions but `keep`).
pub fn remove_banners(cache_dir: &Path, title_id: i64, keep: Option<&str>) {
    for ext in ["jpg", "jpeg", "png", "webp"] {
        if keep != Some(ext) {
            let _ = std::fs::remove_file(cache_dir.join("banner").join(format!("{}.{}", title_id, ext)));
        }
    }
}

/// How much longer AniList has asked this app to wait (a 429, or its per-minute budget spent),
/// if it still has: every request to it sleeps until then, so a panel waiting on one can say why.
pub fn anilist_wait() -> Option<Duration> {
    ANILIST_HOLDS.lock().get(ANILIST_URL).map(|t| t.saturating_duration_since(Instant::now())).filter(|d| !d.is_zero())
}

/// An API reply's JSON, read through a cap (no AniList, Kitsu or AniSkip reply comes near it),
/// so a broken or hostile server can't fill memory.
pub(crate) fn json_capped<T: serde::de::DeserializeOwned>(resp: reqwest::blocking::Response) -> Result<T, String> {
    const MAX: u64 = 8 * 1024 * 1024;
    let mut buf = Vec::new();
    std::io::Read::read_to_end(&mut std::io::Read::take(resp, MAX + 1), &mut buf).map_err(|e| e.to_string())?;
    if buf.len() as u64 > MAX {
        return Err("reply too large".into());
    }
    serde_json::from_slice(&buf).map_err(|e| e.to_string())
}

/// The largest poster or banner download accepted.
const MAX_IMAGE_BYTES: u64 = 20 * 1024 * 1024;

/// Rate-limit holds by AniList endpoint, shared by every `ArtFinder` in the process.
static ANILIST_HOLDS: Lazy<Mutex<std::collections::HashMap<String, Instant>>> =
    Lazy::new(Default::default);

/// A numeric header (`Retry-After`, `X-RateLimit-*`), finite only: "NaN" and "inf" parse as
/// f64, and NaN survives `clamp` to panic in `Duration::from_secs_f64`.
fn header_secs(headers: &reqwest::header::HeaderMap, k: &str) -> Option<f64> {
    headers.get(k).and_then(|v| v.to_str().ok()).and_then(|v| v.trim().parse::<f64>().ok()).filter(|v| v.is_finite())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One row as MyAnimeList's episode page prints it (an invented entry), with its type
    /// span when `kind` is given.
    fn mal_row(n: i64, kind: Option<&str>, english: &str) -> String {
        let span = kind.map(|k| format!(r#"<span class="fl-r di-ib pr4 icon-episode-type-bg">{k}</span>"#)).unwrap_or_default();
        format!(
            r#"<tr class="episode-list-data">
          <td class="episode-number nowrap" data-raw="{n}">{n}</td>
          <td class="episode-video nowrap"><a href="https://myanimelist.net/anime/1/Pellucid_Orrery/episode/{n}" class="mal-icon" title="Watch Episode #{n}"><i class="malicon malicon-movie-episode"></i></a></td>
          <td class="episode-title fs12">{span}<a href="https://myanimelist.net/anime/1/Pellucid_Orrery/episode/{n}" class="fl-l fw-b ">{english}</a>
            <br><span class="di-ib">Romaji {n}&nbsp;(日本語)</span>
          </td>
          <td class="episode-aired nowrap">Jan 7, 2031</td></tr>"#
        )
    }

    #[test]
    fn mal_episode_pages_say_which_episodes_are_filler_or_recap() {
        let html = [
            mal_row(11, None, "The Clockmaker's Spare Key"),
            mal_row(12, Some("Filler"), "A Picnic in the Rain"),
            mal_row(47, Some("Recap"), "Pages So Far"),
            mal_row(48, Some("Special"), "Behind the Orrery"),
        ]
        .concat();
        let eps = parse_mal_episodes(&format!("<table>{html}</table>"));
        let got: Vec<(i64, Option<&str>, Option<&str>)> = eps.iter().map(|e| (e.number, e.kind, e.english.as_deref())).collect();
        assert_eq!(
            got,
            vec![
                (11, None, Some("The Clockmaker's Spare Key")),
                (12, Some("filler"), Some("A Picnic in the Rain")),
                (47, Some("recap"), Some("Pages So Far")),
                (48, None, Some("Behind the Orrery")),
            ],
            "a marked row keeps its English name too"
        );
        assert_eq!(eps[1].romaji.as_deref(), Some("Romaji 12"));
    }

    #[test]
    fn a_hold_on_anilist_is_visible_to_every_finder() {
        let f = ArtFinder::new(std::env::temp_dir());
        f.hold_for(0.6);
        let left = anilist_wait().expect("the hold shows");
        assert!(left <= Duration::from_millis(600) && left > Duration::from_millis(300), "{left:?}");
        std::thread::sleep(Duration::from_millis(700));
        assert_eq!(anilist_wait(), None, "gone once it ends");
    }

    #[test]
    fn a_non_finite_wait_header_is_ignored() {
        let mut h = reqwest::header::HeaderMap::new();
        for (v, want) in [(" 3 ", Some(3.0)), ("NaN", None), ("inf", None), ("-inf", None), ("soon", None)] {
            h.insert("Retry-After", v.parse().unwrap());
            assert_eq!(header_secs(&h, "Retry-After"), want, "{v:?}");
        }
        assert_eq!(header_secs(&h, "X-RateLimit-Reset"), None);
    }
    use std::io::{Read, Write};

    /// One-shot local HTTP server: each request gets the canned response
    /// for its path. Never touches the network beyond 127.0.0.1.
    fn serve(routes: Vec<(&'static str, &'static str, &'static str, &'static [u8])>) -> String {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let n = routes.len();
        std::thread::spawn(move || {
            for stream in listener.incoming().take(n) {
                let Ok(mut stream) = stream else { continue };
                let mut buf = [0u8; 2048];
                let len = stream.read(&mut buf).unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..len]).to_string();
                let path = req.split_whitespace().nth(1).unwrap_or("/").to_string();
                let (_, status, ctype, body) = routes
                    .iter()
                    .find(|r| r.0 == path)
                    .copied()
                    .unwrap_or(("", "404 Not Found", "text/plain", b"nope"));
                let head = format!(
                    "HTTP/1.1 {}\r\nContent-Type: {}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    status,
                    ctype,
                    body.len()
                );
                let _ = stream.write_all(head.as_bytes());
                let _ = stream.write_all(body);
            }
        });
        format!("http://{}", addr)
    }

    #[test]
    fn download_rejects_http_errors_and_non_images() {
        let dir = std::env::temp_dir().join(format!(
            "anime_core_art_dl_{}_{}",
            std::process::id(),
            crate::scanner::monotonic().to_bits()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let base = serve(vec![
            ("/missing.jpg", "404 Not Found", "image/jpeg", b"<html>404</html>"),
            ("/page.jpg", "200 OK", "text/html; charset=utf-8", b"<html>login</html>"),
            ("/ok.png", "200 OK", "image/png", b"\x89PNG fake"),
        ]);
        let f = ArtFinder::new(dir.clone());
        assert_eq!(f.download(1, &format!("{}/missing.jpg", base)), None, "404 body is not a poster");
        assert_eq!(f.download(2, &format!("{}/page.jpg", base)), None, "HTML is not a poster");
        assert_eq!(
            f.download(3, &format!("{}/ok.png", base)).as_deref(),
            Some("title/3_poster.png")
        );
        assert!(!dir.join("title/1_poster.jpg").exists());
        assert!(!dir.join("title/2_poster.jpg").exists());
        assert_eq!(std::fs::read(dir.join("title/3_poster.png")).unwrap(), b"\x89PNG fake");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn banner_download_rejects_http_errors_and_non_images() {
        let dir = std::env::temp_dir().join(format!(
            "anime_core_banner_dl_{}_{}",
            std::process::id(),
            crate::scanner::monotonic().to_bits()
        ));
        std::fs::create_dir_all(dir.join("banner")).unwrap();
        // an old banner under another extension goes when a new one lands
        std::fs::write(dir.join("banner/3.png"), b"old").unwrap();
        let base = serve(vec![
            ("/gone.jpg", "500 Internal Server Error", "image/jpeg", b"<html>oops</html>"),
            ("/login.jpg", "200 OK", "text/html", b"<html>login</html>"),
            ("/empty.jpg", "200 OK", "image/jpeg", b""),
            ("/wide.jpg", "200 OK", "image/jpeg", b"\xff\xd8 banner"),
        ]);
        let f = ArtFinder::new(dir.clone());
        assert_eq!(f.download_banner(1, &format!("{}/gone.jpg", base)), None, "500 body is not a banner");
        assert_eq!(f.download_banner(2, &format!("{}/login.jpg", base)), None, "HTML is not a banner");
        assert_eq!(f.download_banner(4, &format!("{}/empty.jpg", base)), None, "empty is not a banner");
        assert_eq!(f.download_banner(3, &format!("{}/wide.jpg", base)).as_deref(), Some("banner/3.jpg"));
        assert!(!dir.join("banner/1.jpg").exists());
        assert!(!dir.join("banner/2.jpg").exists());
        assert!(!dir.join("banner/3.png").exists(), "the old copy was replaced");
        assert_eq!(std::fs::read(dir.join("banner/3.jpg")).unwrap(), b"\xff\xd8 banner");
        assert!(!dir.join("banner/.1.tmp").exists() && !dir.join("banner/.3.tmp").exists(), "no temp left");
        let _ = std::fs::remove_dir_all(dir);
    }

    /// A scripted local server: the n-th request gets the n-th answer (status, extra headers,
    /// body), JSON. 127.0.0.1 only.
    fn script(answers: Vec<(&'static str, &'static str, &'static str)>) -> (String, Arc<std::sync::atomic::AtomicUsize>) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let h = hits.clone();
        std::thread::spawn(move || {
            for (stream, (status, headers, body)) in listener.incoming().zip(answers) {
                let Ok(mut stream) = stream else { continue };
                let mut buf = [0u8; 4096];
                let _ = stream.read(&mut buf);
                h.fetch_add(1, Ordering::SeqCst);
                let head = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\n{headers}Content-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(head.as_bytes());
                let _ = stream.write_all(body.as_bytes());
            }
        });
        (format!("http://{}", addr), hits)
    }

    fn quick(f: ArtFinder) -> ArtFinder {
        // no pacing waits in tests
        *f.gap_s.lock() = 0.0;
        f
    }

    const LIMITED: &str = r#"{"data":null,"errors":[{"message":"Too Many Requests.","status":429}]}"#;
    const NO_MATCH: &str = r#"{"data":{"Media":null},"errors":[{"message":"Not Found.","status":404}]}"#;
    const HIT: &str = r#"{"data":{"Media":{"id":7,"title":{"romaji":"Show"},"coverImage":{"extraLarge":"http://x/c.jpg"},"bannerImage":"http://x/b.jpg","format":"TV"}}}"#;
    const KITSU_HIT: &str = r#"{"data":[{"attributes":{"titles":{"en":"Show"},"posterImage":{"original":"http://k/p.jpg"},"coverImage":{"original":"http://k/c.jpg"}}}]}"#;

    #[test]
    fn a_rate_limit_that_outlasts_the_retries_is_an_error_not_a_miss() {
        let (base, hits) = script(vec![
            ("429 Too Many Requests", "Retry-After: 1\r\n", LIMITED),
            ("429 Too Many Requests", "Retry-After: 1\r\n", LIMITED),
            ("429 Too Many Requests", "Retry-After: 1\r\n", LIMITED),
        ]);
        let f = quick(ArtFinder::new(std::env::temp_dir()).with_endpoints(&base, "http://127.0.0.1:9/kitsu"));
        let t0 = Instant::now();
        let r = f.resolve_strict("Show");
        assert!(r.is_err(), "429 after the retries: {r:?}");
        assert_eq!(hits.load(Ordering::SeqCst), 3, "two retries, then give up");
        assert!(t0.elapsed() >= Duration::from_secs(2), "each retry waited for Retry-After");
        // banners use the same path: an error, never Ok(None) (which would record 'miss')
        let (base, _) = script(vec![("503 Service Unavailable", "Retry-After: 1\r\n", "{}"); 3]);
        let f = quick(ArtFinder::new(std::env::temp_dir()).with_endpoints(&base, "http://127.0.0.1:9/kitsu"));
        assert!(f.banner_for("Show", 0, true).is_err());
    }

    #[test]
    fn strict_resolve_falls_back_to_kitsu_only_on_a_real_miss() {
        let (anilist, _) = script(vec![("404 Not Found", "", NO_MATCH), ("200 OK", "", HIT)]);
        let (kitsu, kitsu_hits) = script(vec![("200 OK", "", KITSU_HIT)]);
        let f = quick(ArtFinder::new(std::env::temp_dir()).with_endpoints(&anilist, &kitsu));
        let hit = f.resolve_strict("Show").unwrap().unwrap();
        assert_eq!(hit.provider.as_deref(), Some("kitsu"), "AniList said no match");
        assert_eq!(kitsu_hits.load(Ordering::SeqCst), 1);
        let hit = f.resolve_strict("Show").unwrap().unwrap();
        assert_eq!((hit.provider, hit.banner_url.as_deref()), (None, Some("http://x/b.jpg")));

        // an AniList-only banner lookup never asks Kitsu
        let (anilist, _) = script(vec![("404 Not Found", "", NO_MATCH)]);
        let (kitsu, kitsu_hits) = script(vec![("200 OK", "", KITSU_HIT)]);
        let f = quick(ArtFinder::new(std::env::temp_dir()).with_endpoints(&anilist, &kitsu));
        assert!(f.banner_for("Show", 0, true).unwrap().is_none());
        assert_eq!(kitsu_hits.load(Ordering::SeqCst), 0);

        // a 404 that isn't AniList's "Not Found" (a proxy page) is an error
        let (anilist, _) = script(vec![("404 Not Found", "", "{}")]);
        let f = quick(ArtFinder::new(std::env::temp_dir()).with_endpoints(&anilist, "http://127.0.0.1:9/kitsu"));
        assert!(f.search("Show").is_err());
    }

    #[test]
    fn pacing_follows_the_rate_limit_headers() {
        let (base, _) = script(vec![
            ("200 OK", "X-RateLimit-Limit: 30\r\nX-RateLimit-Remaining: 29\r\n", HIT),
            ("200 OK", "X-RateLimit-Limit: 90\r\nX-RateLimit-Remaining: 0\r\n", HIT),
        ]);
        let f = quick(ArtFinder::new(std::env::temp_dir()).with_endpoints(&base, "http://127.0.0.1:9/kitsu"));
        f.search("Show").unwrap();
        assert!((*f.gap_s.lock() - 2.2).abs() < 1e-9, "30 a minute: 2.2 s apart");
        f.search("Show").unwrap();
        assert!((*f.gap_s.lock() - MIN_GAP_S).abs() < 1e-9, "90 a minute: never under the floor");
        let hold = f.hold_until.lock().expect("an exhausted budget holds the next request");
        let left = hold.saturating_duration_since(Instant::now());
        assert!(left > Duration::from_secs(50) && left <= Duration::from_secs(60), "{left:?}");
        assert_eq!(DEFAULT_GAP_S, 2.2, "before any header: under the degraded 30 a minute");
    }

    /// The image cache holding the old banner open makes the rename fail: that is `Busy` (try
    /// later), not a failed download, and no temporary file is left behind. A lock released
    /// within the retries lets the save go through.
    #[cfg(windows)]
    #[test]
    fn a_locked_banner_is_busy_and_a_released_lock_saves() {
        use std::os::windows::fs::OpenOptionsExt;
        let dir = std::env::temp_dir().join(format!("anime_core_lock_{}_{}", std::process::id(), crate::scanner::monotonic().to_bits()));
        std::fs::create_dir_all(dir.join("banner")).unwrap();
        let target = dir.join("banner/5.jpg");
        std::fs::write(&target, b"old").unwrap();
        let open_locked = || std::fs::OpenOptions::new().read(true).share_mode(0).open(&target).unwrap();
        let base = serve(vec![
            ("/a.jpg", "200 OK", "image/jpeg", b"\xff\xd8 new"),
            ("/b.jpg", "200 OK", "image/jpeg", b"\xff\xd8 new"),
        ]);
        let f = ArtFinder::new(dir.clone());
        let held = open_locked();
        assert_eq!(f.save_banner(5, &format!("{base}/a.jpg")), BannerSave::Busy);
        assert!(!dir.join("banner/.5.tmp").exists(), "no temp left");
        drop(held);
        let held = open_locked();
        let release = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(300));
            drop(held);
        });
        assert_eq!(f.save_banner(5, &format!("{base}/b.jpg")), BannerSave::Saved("banner/5.jpg".into()), "retried until released");
        release.join().unwrap();
        assert_eq!(std::fs::read(&target).unwrap(), b"\xff\xd8 new");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn leftover_temp_files_are_swept() {
        let dir = std::env::temp_dir().join(format!("anime_core_sweep_{}_{}", std::process::id(), crate::scanner::monotonic().to_bits()));
        std::fs::create_dir_all(dir.join("banner")).unwrap();
        std::fs::create_dir_all(dir.join("title")).unwrap();
        for f in ["banner/.4.tmp", "title/.4_poster.tmp", "banner/4.jpg", "title/4_poster.jpg"] {
            std::fs::write(dir.join(f), b"x").unwrap();
        }
        sweep_temp_files(&dir);
        assert!(!dir.join("banner/.4.tmp").exists() && !dir.join("title/.4_poster.tmp").exists());
        assert!(dir.join("banner/4.jpg").exists() && dir.join("title/4_poster.jpg").exists(), "art stays");
        let _ = std::fs::remove_dir_all(dir);
    }
}
