//! Episode parser — faithful Rust port of AnimeLibrary Legacy `parser.py`.
//!
//! The Legacy cascade was anitopy → regex → folder-order. This port
//! promotes the regex tier to primary and inlines the veto laws that
//! Legacy applied on top of anitopy results (decimal-aware trailing
//! number, framed zero-padded preference, range guards). The Legacy
//! parser test corpus is the acceptance net (see tests at bottom).
#![allow(dead_code)]

use fancy_regex::Regex;
use once_cell::sync::Lazy;
use serde::{Deserialize, Serialize};

pub const VIDEO_EXTENSIONS: [&str; 7] = ["mkv", "mp4", "avi", "m4v", "mov", "wmv", "ts"];

pub fn is_video_extension(name: &str) -> bool {
    let lower = name.to_lowercase();
    VIDEO_EXTENSIONS
        .iter()
        .any(|ext| lower.ends_with(&format!(".{}", ext)))
}

// ---------------------------------------------------------------------------
// Season-folder recognition (Plex-style): "Season 1"/"S02" → N;
// "OVA"/"Specials"/"Extras"/"Movies" → 0 (specials season).
// ---------------------------------------------------------------------------
static SEASON_FOLDER_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?i)^(?:season|s|part|cour|stage)\s*-?\s*(\d{1,2})$").unwrap());
// ordinal season markers INSIDE release folder names
static ORDINAL_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?i)(?:^|[\s_\-.])(\d{1,2})(?:st|nd|rd|th)(?:[\s_\-.]|$)").unwrap()
});
// leading numbering prefixes people put on folders
static FOLDER_PREFIX_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(
        r"(?i)^\s*\(+\s*\d+(?:[.\-]\d+)*[a-z]?\s*\)+[\s.\-_:]*|^\s*0\d{1,3}[\s.\-_:]+|^(?!\s*\d+\.\d+-[^\W\d_])\s*\d+[a-z]?(?:[.\-]\d+[a-z]?)*\s*[.\-_:][\s.\-_:]*",
    )
    .unwrap()
});
// named season folders: 'Season 1 - Muffins'
static SEASON_PREFIX_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?i)^season\s*-?\s*(\d{1,2})(?=[\s._\-():]|$|(?:pt|part)\d)").unwrap()
});
static GROUP_TAG_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"\s*\[[^\]]{1,25}\]").unwrap());
static TRAILING_SPECIAL_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?i)(?:movies?|ova|ovas|oad|oads|specials?|extras?|ncop|nced|nc|openings?|endings?|pvs?|spots?|trailers?|gekijou?ban|gekijou)[\)\]]?$").unwrap()
});
static TRAILING_PART_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?i)(?:part|cour|stage)\s*-?\s*(\d{1,2})$").unwrap());

fn roman(s: &str) -> Option<u32> {
    match s {
        "ii" => Some(2),
        "iii" => Some(3),
        "iv" => Some(4),
        "v" => Some(5),
        "vi" => Some(6),
        "vii" => Some(7),
        "viii" => Some(8),
        "ix" => Some(9),
        "x" => Some(10),
        "xi" => Some(11),
        "xii" => Some(12),
        "xiii" => Some(13),
        _ => None,
    }
}

pub fn strip_group_tags(name: &str) -> String {
    GROUP_TAG_RE.replace_all(name, " ").trim().to_string()
}

fn trailing_season(cleaned: &str) -> Option<u32> {
    if TRAILING_SPECIAL_RE.is_match(cleaned).unwrap_or(false) {
        return Some(0);
    }
    if let Ok(Some(part)) = TRAILING_PART_RE.captures(cleaned) {
        if let Some(m) = part.get(1) {
            return m.as_str().parse().ok();
        }
    }
    let last = cleaned.split_whitespace().next_back().unwrap_or("").to_lowercase();
    roman(&last)
}

// trailing year-range cruft in folder names
static YEAR_RANGE_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"\s*\(\s*\d{4}\s*(?:[-\u{2013}\u{2014}.]\s*\d{2,4}\s*)?\)$").unwrap());
// in-name season tokens for release-named season folders
static S_TOKEN_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?i)(?:^|[\s_\-.(\[])s(\d{1,2})(?:\s*p\s*\d{1,2})?(?=[\s_\-.)\]]|$)").unwrap()
});
static SEASON_WORD_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?i)(?:^|[\s_\-.(\[])(?:season|series)[\s_.-]*(\d{1,2})(?=[\s_\-.)\]]|$)").unwrap()
});

fn special_word_tokens() -> &'static [&'static str] {
    &[
        "special", "specials", "extra", "extras", "especials", "espacials", "ova", "ovas",
        "oad", "oads", "movie", "movies", "nc", "ncs", "ncop", "nced", "op", "ops", "ed",
        "eds", "opening", "openings", "ending", "endings", "bonus", "bonuses", "pv", "pvs",
        "trailer", "trailers", "menu", "menus", "credit", "credits", "creditless", "other",
        "others", "and", "the", "of", "a", "making", "recap", "digest", "omake", "tokuten",
    ]
}

fn special_core_words() -> &'static [&'static str] {
    &[
        "special", "specials", "extra", "extras", "especials", "espacials", "ova", "ovas",
        "oad", "oads", "movie", "movies", "nc", "ncs", "ncop", "nced", "op", "ops", "ed",
        "eds", "opening", "openings", "ending", "endings", "bonus", "bonuses", "pv", "pvs",
        "trailer", "trailers", "menu", "menus", "credit", "credits", "creditless", "other",
        "others", "recap", "digest", "omake", "tokuten",
    ]
}

pub fn strip_year_parens(name: &str) -> String {
    YEAR_RANGE_RE
        .replace_all(name, "")
        .trim()
        .to_string()
}

pub fn mostly_special_words(cleaned: &str) -> bool {
    let tokens = special_word_tokens();
    let core = special_core_words();
    let re = Lazy::force(&BRACKETS_SPLIT_RE);
    let mut words: Vec<String> = re
        .split(cleaned)
        .flatten()
        .filter(|w| !w.is_empty())
        .map(|w| w.to_string())
        .collect();
    words.retain(|w| !ONLY_BRACKETS_RE.is_match(w).unwrap_or(false));
    if words.is_empty() {
        return false;
    }
    words.iter().all(|w| tokens.contains(&w.to_lowercase().as_str()))
        && words.iter().any(|w| core.contains(&w.to_lowercase().as_str()))
}

static BRACKETS_SPLIT_RE: Lazy<fancy_regex::Regex> =
    Lazy::new(|| fancy_regex::Regex::new(r"[\s._\-+,]+").unwrap());
static ONLY_BRACKETS_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"^[\[\](){}]+$").unwrap());

fn special_exact_names() -> &'static [&'static str] {
    &[
        "ova", "ovas", "special", "specials", "extra", "extras", "movie", "movies", "sp",
        "bonus", "bonuses", "nc", "ncs", "ncop", "nced", "op", "ops", "ed", "eds",
        "op & ed", "ed & op", "openings", "endings", "credits", "creditless", "menus",
        "menu", "ncop & nced", "nced & ncop", "ncop and nced", "nced and ncop", "other",
        "others", "trailers", "trailer", "pv", "pvs", "picture drama", "picture dramas",
        "radio", "web radio", "extrafanart", "fanart", "documents", "document", "about us",
        "info", "readme", "sample", "samples",
    ]
}

pub fn season_from_folder(name: &str) -> Option<u32> {
    let raw = name.trim().to_lowercase();
    let cleaned = FOLDER_PREFIX_RE
        .replace(&raw, "")
        .trim()
        .to_string();
    let cleaned = if cleaned.is_empty() { raw.clone() } else { cleaned };
    if cleaned == "series" {
        return Some(1);
    }
    let cleaned2 = strip_year_parens(&cleaned);
    let cleaned2 = if cleaned2.is_empty() { cleaned.clone() } else { cleaned2 };
    if let Ok(Some(m)) = SEASON_FOLDER_RE.captures(&cleaned2) {
        let number: u32 = m.get(1).unwrap().as_str().parse().ok()?;
        return if number > 0 { Some(number) } else { None };
    }
    if let Ok(Some(m)) = SEASON_PREFIX_RE.captures(&cleaned2) {
        return m.get(1).unwrap().as_str().parse().ok();
    }
    if special_exact_names().contains(&cleaned2.as_str()) {
        return Some(0);
    }
    if let Ok(Some(m)) = ORDINAL_RE.captures(&cleaned2) {
        return m.get(1).unwrap().as_str().parse().ok();
    }
    if mostly_special_words(&cleaned2) {
        return Some(0);
    }
    None
}

pub fn season_from_release_name(name: &str) -> Option<u32> {
    let cleaned = strip_group_tags(&name.trim().to_lowercase());
    let cleaned = strip_year_parens(&cleaned);
    if cleaned.is_empty() {
        return None;
    }
    let explicit = || -> Option<u32> {
        if let Ok(Some(m)) = SEASON_WORD_RE.captures(&cleaned) {
            return m.get(1).unwrap().as_str().parse().ok();
        }
        if let Ok(Some(m)) = S_TOKEN_RE.captures(&cleaned) {
            return m.get(1).unwrap().as_str().parse().ok();
        }
        None
    };
    if let Some(s) = season_from_folder(&cleaned) {
        // an explicit 'S3' beats an ordinal in the subtitle ('Pomelo Drift S3 - The 2nd Picnic')
        let ordinal = ORDINAL_RE.captures(&cleaned).ok().flatten().and_then(|m| m.get(1)?.as_str().parse::<u32>().ok());
        if ordinal == Some(s) {
            if let Some(e) = explicit() {
                return Some(e);
            }
        }
        return Some(s);
    }
    explicit().or_else(|| trailing_season(&cleaned))
}

pub fn strip_numbering(name: &str) -> String {
    let stripped = FOLDER_PREFIX_RE
        .replace(name.trim(), "")
        .trim()
        .to_string();
    if stripped.is_empty() {
        name.trim().to_string()
    } else {
        stripped
    }
}

// a release's technical tags, from the first one to the end ("S01 1080p Dual Audio BDRip x265-GRP")
// A release's tags to the end of a folder name. "Web" on its own is a word ("Cotton Web"): a tag
// only as WEB-DL / WEBRip, or in capitals before another tag or alone in brackets ("WEB 1080p",
// "(WEB)").
static RELEASE_TAIL_RE: Lazy<regex::Regex> = Lazy::new(|| {
    regex::Regex::new(
        r"(?i)[\s(\[]+(?:(?:\d{3,4}p|x26[45]|hevc|avc|av1|bd-?rip|blu-?ray|web-?(?:dl|rip)|dual[\s-]audio|multi[\s-]subs?|eng[\s-]subs?|10[\s-]?bits?|dd\+?|aac|flac|batch|uncensored)\b|(?-i:WEB)(?:[\s._-]+(?:\d{3,4}p|x26[45]|hevc|avc|av1|aac|flac|dd\+?|10[\s-]?bits?)\b|\s*[)\]]|$)).*$",
    )
    .unwrap()
});
static TRAILING_VERSION_RE: Lazy<regex::Regex> = Lazy::new(|| regex::Regex::new(r"(?i)\s+v\d$|\s*\(\s*\)$").unwrap());

/// A season tab's label from its folder's name, without the release's tags: "[Grp] Teacup Rally
/// S1" is "Teacup Rally S1", "Eastwick Tea House S03 1080p WEBRip DD+ x265-GRP" is "Eastwick Tea House S03".
/// A name that is nothing but tags stays as it is.
pub fn clean_season_label(raw: &str) -> String {
    let s = strip_group_tags(raw);
    let s = RELEASE_TAIL_RE.replace(&s, "");
    let s = TRAILING_VERSION_RE.replace(&s, "");
    let s = squash_spaces(s.trim_end_matches(|c: char| c.is_whitespace() || "-_.(".contains(c)));
    if s.is_empty() { raw.trim().to_string() } else { s }
}

pub fn clean_title_name(name: &str) -> String {
    let cleaned = strip_numbering(name);
    let cleaned = strip_year_parens(&cleaned);
    let squashed = squash_spaces(&cleaned);
    if squashed.is_empty() {
        name.to_string()
    } else {
        squashed
    }
}

fn squash_spaces(s: &str) -> String {
    let mut out = String::new();
    let mut prev_space = false;
    for ch in s.trim().chars() {
        if ch == ' ' {
            if !prev_space {
                out.push(' ');
            }
            prev_space = true;
        } else {
            out.push(ch);
            prev_space = false;
        }
    }
    out
}

pub fn shared_name_prefix(names: &[String]) -> String {
    if names.is_empty() {
        return String::new();
    }
    let normalized: Vec<String> = names
        .iter()
        .map(|n| n.trim().to_lowercase())
        .collect();
    let mut prefix = normalized[0].clone();
    for candidate in normalized.iter().skip(1) {
        while !prefix.is_empty() && !candidate.starts_with(&prefix) {
            prefix.pop();
        }
    }
    prefix.trim_end().to_string()
}

static RELEASE_JARGON_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?i)x26[45]|hevc|av1|10bit|8bit|2160p|1080p|720p|480p|bdrip|web-?rip|batch")
        .unwrap()
});
static YEAR_FOLDER_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"^\d{4}$").unwrap());

pub fn looks_like_release_folder(name: &str) -> bool {
    RELEASE_JARGON_RE.is_match(name).unwrap_or(false)
}

pub fn is_year_folder(name: &str) -> bool {
    YEAR_FOLDER_RE.is_match(name.trim()).unwrap_or(false)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ParseResult {
    pub season: u32,
    pub episode_number: f64,
    pub episode_end: Option<f64>,
    pub confidence: &'static str, // high | medium | low
    pub kind: Option<String>,     // 'oped' — OP/ED tab membership
}

impl ParseResult {
    pub fn new(season: u32, episode_number: f64, episode_end: Option<f64>, confidence: &'static str) -> Self {
        // a range must go up: "12-08" or a date's "10-08" is the first number alone
        let episode_end = episode_end.filter(|e| *e > episode_number);
        Self { season, episode_number, episode_end, confidence, kind: None }
    }
}

pub fn parse_show_name(filename: &str) -> Option<String> {
    // Legacy used anitopy's anime_title for loose videos inside grouping
    // folders. Heuristic port: strip tags/brackets, then trailing episode
    // and release-junk tokens; the surviving prefix is the show name.
    let stem = strip_ext(filename);
    let stem = strip_group_tags(&stem);
    let stem = BRACKETS_RE.replace_all(&stem, " ").to_string();
    let stem = squash_spaces(stem.trim());
    if stem.is_empty() {
        return None;
    }
    // iteratively strip trailing episode/junk tokens
    static EP_TOKEN: Lazy<Regex> = Lazy::new(|| {
        Regex::new(r"(?i)[\s_\-.]+(?:s\d{0,2}e?\d{1,4}|e?p?\s?\d{1,4}(?:\s*-\s*\d{1,4})?|v\d+|\(\d{3,4}p\)|\[\w+\]|\d{3,4}p|final|end|nc(ed|op)?)(v\d+)?$")
            .unwrap()
    });
    let mut cur = stem;
    for _ in 0..6 {
        let next = EP_TOKEN.replace(&cur, "").trim().to_string();
        if next == cur || next.is_empty() {
            break;
        }
        cur = next;
    }
    let candidate = cur.trim().trim_matches(|c: char| " -_.".contains(c)).to_string();
    if candidate.len() < 2 {
        return None;
    }
    Some(candidate)
}

pub fn normalize_path(path: &str) -> String {
    path.replace('\\', "/")
        .trim_matches('/')
        .to_lowercase()
}

fn to_int(value: &str) -> Option<f64> {
    let s = value.trim();
    let stripped = s.trim_start_matches('0');
    let parsed = if stripped.is_empty() { "0" } else { stripped };
    // fractional episode numbers (13.5) parse as floats; keep whole as f64
    parsed.parse::<f64>().ok()
}

// SxxExx (with optional -Eyy range)
static SEASON_EP_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?i)s(\d{1,2})\s*e(\d{1,4}(?:\.\d)?)(?:\s*-\s*e?(\d{1,4}(?:\.\d)?))?(?:v\d+)?(?![\dA-Za-z])").unwrap()
});
// 'Gravel Saints S4 - 07': a season token, a dash, then the episode.
static SEASON_DASH_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?i)(?:^|[\s_.\-\[\(])(?:s|season[\s_.]*)(\d{1,2})[\)\]]?\s*-\s*(?:ep?)?(\d{1,4}(?:\.\d)?)(?:\s*-\s*(?:ep?)?(\d{1,4}(?:\.\d)?))?(?:v\d+)?(?=$|[\s_.\-\[\]\(\)])").unwrap()
});
// Explicit E/EP markers outrank isolated numbers in a numeric anime title.
static EXPLICIT_EP_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?i)(?:^|[\s_.\-\[\(])(?:ep?|episode)[\s_.\-]*(\d{1,4}(?:\.\d)?)(?:\s*-\s*(?:ep?)?(\d{1,4}(?:\.\d)?))?(?:v\d+)?(?=$|[\s_.\-\[\]\(\)])").unwrap()
});
// Trailing number/range before extension, after stripping bracketed noise
static TRAILING_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"[\s._-](\d{1,3})(?:\s*-\s*(\d{1,3}))?(?:v\d+)?\s*\.[A-Za-z0-9]{2,4}$").unwrap()
});
static BRACKETS_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"\[[^\]]*\]|\([^)]*\)|\u{300c}[^\u{300d}]*\u{300d}").unwrap());
// '8-Bit' / '10bit' / '10.bits' are encoding metadata, never episodes
static BITDEPTH_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?i)(?<=[\s_\-\.])(?:8|10|12)[\s_\-]?bits?\b").unwrap());
// Zero-padded '078' with separator framing is scene-style episode punctuation
static PADDED_EP_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?:^|[\s_\-\.])(0\d{1,3})(?=[\s_\-\.])").unwrap());
// Japanese episode marker
static JP_EP_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"\u{7b2c}(\d{1,4})\u{8a71}").unwrap());

// OP/ED vocabulary, carefully fenced (see parser.py)
static SP_HI: &str = r"(?:ncop|nced|ova|ovas|op|opening|ed|ending)s?";
static SP_NUM: &str = r"(?:special|specials|sp|extra|extras|picture dramas?|pv|trailer)s?";
static OP_ED_START_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(&format!(r"(?i)^(?:{}|{})[\s_\-.#]*(?:(\d{{1,3}})[a-z]?)?(?:v\d+)?(?:\s*\[.*\])?$", SP_HI, SP_NUM))
        .unwrap()
});
static OP_ED_END_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(&format!(
        r"(?i)(?:^|[\s_\-\.(])(?:{}|{})[\s_\-.#]*(\d{{1,3}})[a-z]?(?:v\d+)?(?:[\s_.\-]*(?:un)?[\s_\-]?censored)?(?:[\s_.\-]*[\[\(][^\]\)]*[\]\)])*[\s_)\]]*$",
        SP_HI, SP_NUM
    ))
    .unwrap()
});

// Films inside a show folder route to the specials tab
static MOVIE_MID_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?i)(?:movies?|gekijouban|gekijouben|gekijou)[\s_.\-]+(\d{1,2})").unwrap());
static GEKIJOU_PREFIX_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?i)^\s*(?:gekijouban|gekijouben|gekijou|theatrical\s+feature)\b").unwrap());

// OP/ED STRICT family (the OP/ED tab membership)
static OP_ED_ONLY: &str = r"(?:ncop|nced|op|opening|ed|ending)s?";
static OP_ED_STRICT_START: Lazy<Regex> = Lazy::new(|| {
    Regex::new(&format!(r"(?i)^{}[\s_\-.#]*(?:(\d{{1,3}})[a-z]?)?(?:v\d+)?(?:\s*\[.*\])?$", OP_ED_ONLY)).unwrap()
});
static OP_ED_STRICT_END: Lazy<Regex> = Lazy::new(|| {
    Regex::new(&format!(
        r"(?i)(?:^|[\s_\-\.(])(?:{})[\s_\-.#]*(\d{{1,3}})[a-z]?(?:v\d+)?(?:[\s_.\-]*(?:un)?[\s_\-]?censored)?(?:[\s_.\-]*[\[\(][^\]\)]*[\]\)])*[\s_)\]]*$",
        OP_ED_ONLY
    ))
    .unwrap()
});

// Reliable unnumbered credits seen in existing libraries. Long words require
// a release separator, and episode evidence wins over a possible episode title.
static OP_ED_UNNUMBERED_END: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?i)(?:^|[\s_.\-])(?:ncop|nced|op|ed)(?:v\d+)?(?:[\s_.\-]*[\[\(][^\]\)]*[\]\)])*[\s_]*$").unwrap()
});
static OP_ED_NAMED_UNNUMBERED_END: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?i)(?:^|\s+-\s+)(?:(?:clean|creditless|textless)\s+)?(?:opening|ending)(?:v\d+)?(?:[\s_.\-]*[\[\(][^\]\)]*[\]\)])*[\s_]*$").unwrap()
});

// '… - 014 - K.O. [Clean Opening]','ノンテロップED' (Japanese: "no captions")
static CREDITLESS_TAG_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?i)[\[(]\s*(?:creditless|clean|textless|nc)[\s_\-]*(?:opening|ending|op|ed)s?(?:[\s_\-]*\d{1,2})?\s*[\])]|\x{30ce}\x{30f3}\x{30c6}\x{30ed}\x{30c3}\x{30d7}\s*(?:op|ed)").unwrap()
});

/// 'S01OVA-Rainy Day Detour', 'S03OVA', 'S01SP2': a season's OVA or special, by its season token.
static SEASON_SPECIAL_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?i)(?:^|[\s_.\-\[(])s\d{1,2}[\s_.]*(?:ova|oav|oad|sp|special)s?(\d{1,2})?(?=$|[\s_.\-\[(])").unwrap()
});

/// A file tagged as an OVA, special or film beside its number: `- 14 (OVA)`, `S01E27 (OVA)`,
/// `11v2 OVA Encore`, `(Special)`, `(Movie)`. Read with its siblings: a season of such files
/// is an OVA series, not a season's extras (see the scanner).
pub fn tagged_special(filename: &str) -> bool {
    static TAG: Lazy<Regex> =
        Lazy::new(|| Regex::new(r"(?i)[\[(]\s*(?:ova|oav|oad|special|sp|movie|the movie)s?\s*\d{0,2}\s*[\])]").unwrap());
    static JP_OVA: Lazy<Regex> =
        Lazy::new(|| Regex::new(r"(?i)(?:ova|oav|oad)\d{0,2}\)?\s*\x{7b2c}\d{1,3}\x{8a71}").unwrap());
    static AFTER_NUMBER: Lazy<Regex> =
        Lazy::new(|| Regex::new(r"(?i)(?:^|[\s_.\-])\d{1,3}(?:v\d+)?[\s_.\-]+(?:ova|oav|oad)(?=$|[\s_.\-\[(])").unwrap());
    // the tag is read before group tags go: '[OVA]' is no release group
    let raw = strip_ext(filename);
    let stem = strip_group_tags(&raw);
    let after_group = raw.strip_prefix('[').and_then(|r| r.split_once(']')).map_or(raw.as_str(), |(_, rest)| rest);
    TAG.is_match(after_group).unwrap_or(false)
        || AFTER_NUMBER.is_match(&stem).unwrap_or(false)
        || SEASON_SPECIAL_RE.is_match(&stem).unwrap_or(false)
        || JP_OVA.is_match(&stem).unwrap_or(false)
}

/// A file without an episode number named as an OVA, special, film or bonus: `Cobblestone OVA`,
/// `Tin Bell Special`, `Usagi Ramen - Movie`, `Biscuit.Patrol.Film.Lost.at.the.Fair`.
pub fn named_special(filename: &str) -> bool {
    static WORD: Lazy<Regex> = Lazy::new(|| {
        Regex::new(r"(?i)(?:^|[\s_.\-(])(?:ova|ovas|oav|oad|special|movie|film|bonus|recap)(?=$|[\s_.\-)])|\x{6620}\x{50cf}\x{7279}\x{5178}").unwrap()
    });
    let stem = strip_group_tags(&strip_ext(filename));
    WORD.is_match(&stem).unwrap_or(false) || SEASON_SPECIAL_RE.is_match(&stem).unwrap_or(false)
}

fn unnumbered_op_ed(stem: &str) -> bool {
    if SEASON_EP_RE.is_match(stem).unwrap_or(false) || EXPLICIT_EP_RE.is_match(stem).unwrap_or(false) {
        return false;
    }
    if OP_ED_UNNUMBERED_END.is_match(stem).unwrap_or(false) {
        return true;
    }
    let without_metadata = BRACKETS_RE.replace_all(stem, " ");
    OP_ED_NAMED_UNNUMBERED_END.is_match(stem).unwrap_or(false)
        && !ISOLATED_NUM_RE.is_match(without_metadata.as_ref()).unwrap_or(false)
}

pub fn specials_slot(filename: &str) -> Option<u32> {
    opening_ending_slot(filename)
}

pub fn opening_ending_slot(filename: &str) -> Option<u32> {
    if CREDITLESS_TAG_RE.is_match(&strip_ext(filename)).unwrap_or(false) {
        return Some(0);
    }
    let stem = strip_ext(filename);
    let stem = strip_group_tags(&stem);
    let stem = stem.trim().to_string();
    let num_of = |m: &fancy_regex::Captures<'_, String>| -> Option<u32> {
        m.get(1)
            .and_then(|g| to_int(g.as_str()))
            .map(|v| v as u32)
            .filter(|v| *v > 0)
            .or(Some(0))
    };
    if let Ok(Some(m)) = OP_ED_START_RE.captures(&stem) {
        return num_of(&m);
    }
    if let Ok(Some(m)) = OP_ED_END_RE.captures(&stem) {
        return num_of(&m);
    }
    if unnumbered_op_ed(&stem) {
        return Some(0);
    }
    if let Ok(Some(m)) = MOVIE_MID_RE.captures(&stem) {
        return m
            .get(1)
            .and_then(|g| to_int(g.as_str()))
            .map(|v| v as u32)
            .or(Some(0));
    }
    None
}

/// A folder that holds only openings and endings ("NCOP", "NCED", "NC", "Openings & Endings",
/// "Creditless OP & ED"): its files are OP/ED whatever they're named ("01 - Saltwater Bells").
pub fn is_op_ed_folder(name: &str) -> bool {
    const SONG: &[&str] = &["nc", "ncs", "ncop", "nced", "ncops", "nceds", "op", "ops", "ed", "eds", "opening", "openings", "ending", "endings"];
    const ALSO: &[&str] = &["and", "creditless", "clean", "textless"];
    let lower = strip_group_tags(name).to_lowercase();
    let words: Vec<&str> = lower.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).collect();
    !words.is_empty() && words.iter().all(|w| SONG.contains(w) || ALSO.contains(w)) && words.iter().any(|w| SONG.contains(w))
}

pub fn is_op_ed(filename: &str) -> bool {
    if CREDITLESS_TAG_RE.is_match(&strip_ext(filename)).unwrap_or(false) {
        return true;
    }
    let stem = strip_ext(filename);
    let stem = strip_group_tags(&stem);
    let stem = stem.trim().to_string();
    OP_ED_STRICT_START.is_match(&stem).unwrap_or(false)
        || OP_ED_STRICT_END.is_match(&stem).unwrap_or(false)
        || unnumbered_op_ed(&stem)
}

fn strip_ext(filename: &str) -> String {
    match filename.rfind('.') {
        Some(pos) if pos > 0 => filename[..pos].to_string(),
        _ => filename.to_string(),
    }
}

// trailing artifact: UUID chain glued after the episode number
static UUID_TAIL_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"[-_ ][0-9A-Fa-f]{8}(?:-[0-9A-Fa-f]{4}){3}-[0-9A-Fa-f]{4}-[0-9A-Fa-f]{12}$").unwrap()
});
// 'Ver2.3b' / 'ver 3.0' are release VERSIONS, not decimal episodes
static DECIMAL_EP_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?i)(?<![\d.A-Za-z])(\d{1,3}\.\d)(?:v\d+)?(?![\d.A-Za-z]|-[A-Za-z])").unwrap()
});
// A release version may follow ('09v2 - Title'), and a dot that starts a word may end it
// ('Kelpie_Run_03.BluRay'); '11.5' is a decimal, not '11'.
static ISOLATED_NUM_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?:^|[\s_\-\(\[])(\d{1,4})(?:v\d{1,2})?(?=[\s_\-)\]]|\.(?!\d)|$)").unwrap());

fn from_isolated_number(filename: &str) -> Option<ParseResult> {
    let cleaned = BRACKETS_RE.replace_all(filename, " ").to_string();
    for caps in ISOLATED_NUM_RE.captures_iter(&cleaned).flatten() {
        if let Some(g) = caps.get(1) {
            if let Some(n) = to_int(g.as_str()) {
                if (1.0..=999.0).contains(&n) {
                    return Some(ParseResult::new(1, n, None, "low"));
                }
            }
        }
    }
    None
}

/// The LAST number in a name is the episode in scene naming — decimals
/// ('13.5' recap slots) count as one number; a FRAMED ZERO-PADDED
/// number beats later bare title-text numbers.
/// Returns (byte position, value).
fn trailing_episode(filename: &str) -> Option<(usize, f64)> {
    let stem = UUID_TAIL_RE.replace(filename, "");
    let stem = strip_ext(&stem);
    let stem = BRACKETS_RE.replace_all(&stem, " ").to_string();
    let stem = strip_group_tags(&stem);

    let mut nums: Vec<(usize, f64)> = Vec::new();
    for caps in DECIMAL_EP_RE.captures_iter(&stem).flatten() {
        if let Some(g) = caps.get(1) {
            if let Ok(v) = g.as_str().parse::<f64>() {
                nums.push((g.start(), v));
            }
        }
    }
    if nums.is_empty() {
        // padded preference: zero-padded framed numbers beat bare ones
        let mut padded: Vec<(usize, f64)> = Vec::new();
        for caps in ISOLATED_NUM_RE.captures_iter(&stem).flatten() {
            if let Some(g) = caps.get(1) {
                let s = g.as_str();
                if s.len() > 1 && s.starts_with('0') {
                    if let Ok(v) = s.parse::<f64>() {
                        padded.push((g.start(), v));
                    }
                }
            }
        }
        if !padded.is_empty() {
            return padded.last().copied();
        }
        for caps in ISOLATED_NUM_RE.captures_iter(&stem).flatten() {
            if let Some(g) = caps.get(1) {
                if let Ok(v) = g.as_str().parse::<f64>() {
                    nums.push((g.start(), v));
                }
            }
        }
    }
    nums.last().copied()
}

fn from_regex(filename: &str) -> Option<ParseResult> {
    if let Ok(Some(m)) = SEASON_EP_RE.captures(filename) {
        let mut season = to_int(m.get(1).unwrap().as_str())? as u32;
        if season == 0 {
            season = 0; // S00 is REAL (explicit specials season)
        }
        let start = to_int(m.get(2).unwrap().as_str())?;
        let mut start = start;
        let end = match m.get(3).and_then(|g| to_int(g.as_str())) {
            Some(e) => {
                let l = m.get(2).unwrap().as_str();
                let r = m.get(3).unwrap().as_str();
                if l.len() != r.len() && r.starts_with('0') && !l.starts_with('0') {
                    // '…Tanteidan 3 - 06' — the padded right number IS the
                    // episode; the unpadded left one is title text
                    start = e;
                    None
                } else if e - start > 24.0 {
                    None
                } else {
                    Some(e)
                }
            }
            None => None,
        };
        return Some(ParseResult::new(season, start, end, "medium"));
    }

    if let Ok(Some(m)) = JP_EP_RE.captures(filename) {
        if let Some(n) = m.get(1).and_then(|g| to_int(g.as_str())) {
            return Some(ParseResult::new(1, n, None, "medium"));
        }
    }

    let cleaned = BRACKETS_RE.replace_all(filename, " ").to_string();
    if let Ok(Some(m)) = TRAILING_RE.captures(&cleaned) {
        let mut start = to_int(m.get(1).unwrap().as_str())?;
        let end = match m.get(2).and_then(|g| to_int(g.as_str())) {
            Some(e) => {
                let l = m.get(1).unwrap().as_str();
                let r = m.get(2).unwrap().as_str();
                if l.len() != r.len() && r.starts_with('0') && !l.starts_with('0') {
                    start = e; // '…Tanteidan 3 - 06' — padded right = the episode
                    None
                } else if e - start > 24.0 {
                    None
                } else {
                    Some(e)
                }
            }
            None => None,
        };
        return Some(ParseResult::new(1, start, end, "medium"));
    }
    None
}

pub fn parse_filename(filename: &str) -> Option<ParseResult> {
    let cleaned = UUID_TAIL_RE.replace(filename, "");
    let cleaned = BITDEPTH_RE.replace_all(&cleaned, " ").to_string();
    // 'Pocket Watch 1_2': the ½ a file name can't hold, not episodes 1 to 2
    static HALF_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"(?<![\d_])1_2(?![\d_])").unwrap());
    let cleaned = HALF_RE.replace_all(&cleaned, "½").to_string();
    // 'Quillmoor OVA 4 p1' … 'p3': the parts of one episode, split across files, are 4.1, 4.2 and
    // 4.3, so all of them show, in order (they were all episode 4, and only one file showed)
    static PART_FILE_RE: Lazy<Regex> = Lazy::new(|| {
        Regex::new(r"(?i)(?<=\d)[\s_.\-]*(?:p|pt\.?)\s*([1-9])(?=\s*(?:[\[(][^\])]*[\])]\s*)*(?:\.[a-z0-9]{2,4})?$)").unwrap()
    });
    if let Ok(Some(m)) = PART_FILE_RE.captures(&cleaned) {
        let part: f64 = m.get(1).map_or(0.0, |g| g.as_str().parse().unwrap_or(0.0));
        let whole = m.get(0).map_or(0..0, |g| g.range());
        let rest = format!("{}{}", &cleaned[..whole.start], &cleaned[whole.end..]);
        if let Some(mut r) = parse_filename(&rest).filter(|r| r.episode_end.is_none() && r.episode_number.fract() == 0.0 && r.kind.is_none()) {
            r.episode_number += part / 10.0;
            return Some(r);
        }
    }
    // Japanese BD rips: 第01話 is THE episode marker — outranks heuristics
    if let Ok(Some(m)) = JP_EP_RE.captures(&cleaned) {
        if let Some(n) = m.get(1).and_then(|g| to_int(g.as_str())) {
            return Some(ParseResult::new(1, n, None, "high"));
        }
    }
    // Content markers must win before title-number heuristics, including v2 releases.
    if let Some(slot) = specials_slot(&cleaned) {
        let mut result = ParseResult::new(0, slot as f64, None, "medium");
        if is_op_ed(&cleaned) {
            result.kind = Some("oped".to_string());
        }
        return Some(result);
    }
    // 'S01OAD02-Picnic Plans, Part 1': the special's own number, not the title's
    if let Ok(Some(m)) = SEASON_SPECIAL_RE.captures(&cleaned) {
        if let Some(n) = m.get(1).and_then(|g| to_int(g.as_str())) {
            return Some(ParseResult::new(0, n, None, "medium"));
        }
    }
    let mut result = parse_core(&cleaned)?;
    if GEKIJOU_PREFIX_RE.is_match(&cleaned).unwrap_or(false) {
        result.season = 0; // 'Gekijouben Moldvane 1 - …' = a film
    }
    Some(result)
}

fn whole(n: f64) -> f64 {
    n
}

fn parse_core(cleaned: &str) -> Option<ParseResult> {
    // 'Rookery Chronicle - 127 - Market Day - Part 1': the part of a two-part
    // episode's title, after the episode's own number between dashes
    static DASH_FRAMED_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"\s-\s\d{1,4}(?:v\d+)?\s-\s").unwrap());
    static PART_TAIL_RE: Lazy<Regex> =
        Lazy::new(|| Regex::new(r"(?i)[\s_.\-]+(?:part|pt\.?)\s*\d{1,2}(?=\.[A-Za-z0-9]{2,4}$|$)").unwrap());
    let owned;
    let cleaned = if DASH_FRAMED_RE.is_match(cleaned).unwrap_or(false) && PART_TAIL_RE.is_match(cleaned).unwrap_or(false) {
        owned = PART_TAIL_RE.replace(cleaned, "").into_owned();
        owned.as_str()
    } else {
        cleaned
    };
    // Explicit markers are stronger evidence than numbers in the title.
    if SEASON_EP_RE.is_match(cleaned).unwrap_or(false) {
        return from_regex(cleaned);
    }
    // 'Gearbloom 08 3x11': season x episode
    static SXE_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"(?i)(?<![\w.])(\d{1,2})x(\d{2,3})(?:v\d+)?(?!\w|\.\d)").unwrap());
    if let Ok(Some(m)) = SXE_RE.captures(cleaned) {
        let season = to_int(m.get(1)?.as_str())? as u32;
        let number = to_int(m.get(2)?.as_str())?;
        return Some(ParseResult::new(season, number, None, "medium"));
    }
    if let Ok(Some(m)) = SEASON_DASH_RE.captures(cleaned) {
        let season = to_int(m.get(1)?.as_str())? as u32;
        let number = to_int(m.get(2)?.as_str())?;
        let end = m.get(3).and_then(|g| to_int(g.as_str())).filter(|e| *e > number && *e - number <= 24.0);
        if season > 0 {
            return Some(ParseResult::new(season, number, end, "medium"));
        }
    }
    if let Ok(Some(m)) = EXPLICIT_EP_RE.captures(cleaned) {
        let number = to_int(m.get(1)?.as_str())?;
        let end = m.get(2).and_then(|g| to_int(g.as_str()))
            .filter(|end| *end >= number && *end - number <= 24.0);
        return Some(ParseResult::new(1, number, end, "medium"));
    }
    // 'Brindlewick - 142 - The 9-Minute Omelette': the number between the
    // dashes is the episode; numbers in the episode's own title after it are title text
    static FRAMED_EP_RE: Lazy<Regex> =
        Lazy::new(|| Regex::new(r"(?:^|\s)-\s(\d{1,4})(?:v\d{1,2})?\s-\s").unwrap());
    if let Some(n) = FRAMED_EP_RE.captures_iter(cleaned).flatten().find_map(|m| {
        let s = m.get(1)?.as_str();
        to_int(s).filter(|n| !(s.len() == 4 && (1900.0..2100.0).contains(n)))
    }) {
        return Some(ParseResult::new(1, n, None, "medium"));
    }
    // after the explicit markers: 'Gale Fishers -61- Salt × 5 Pepper': the number framed by bare dashes
    static BARE_DASHES_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"(?:^|\s)-(\d{1,4})-(?=\s)").unwrap());
    if let Ok(Some(m)) = BARE_DASHES_RE.captures(cleaned) {
        if let Some(n) = m.get(1).and_then(|g| to_int(g.as_str())) {
            return Some(ParseResult::new(1, n, None, "medium"));
        }
    }
    // a number with two or three decimals ending the name is one number ('Leg 31.04', 'Leg
    // 0.857': side stories placed by where they fall in the story), never its decimals alone;
    // inside a title it is the title's ('Orchidra 4.06 Lighthouse Keeper')
    static MULTI_DECIMAL_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"(?<![\d.\w])(\d{1,3}\.\d{2,3})[\s_.\-]*$").unwrap());
    let unbracketed = BRACKETS_RE.replace_all(cleaned, " ");
    let unbracketed = strip_ext(&unbracketed);
    if let Some(n) = MULTI_DECIMAL_RE.captures_iter(&unbracketed).flatten().last().and_then(|m| m.get(1)?.as_str().parse::<f64>().ok()) {
        return Some(ParseResult::new(1, n, None, "low"));
    }
    // decimals FIRST (Thimble Row 11.5 law): a fractional trailing number
    // outranks every other tier — the plain regex grab would otherwise
    // eat its fraction digits ('11.5' read as episode 5)
    let trail = trailing_episode(cleaned);
    if let Some((_pos, num)) = trail {
        if num.fract() != 0.0 {
            return Some(ParseResult::new(1, whole(num), None, "low"));
        }
    }

    let secondary = from_regex(cleaned);

    if let Some(sec) = secondary {
        // zero-padded veto (Brindlewick law): 'brindlewick - 064 - … bus 11
        // is late' — a framed '064' is the episode; a later bare
        // number in title text must not win.
        if sec.season == 1 && sec.episode_end.is_none() {
            if let Some((tpos, tnum)) = trail {
                if tnum != sec.episode_number {
                    if let Ok(Some(pm)) = PADDED_EP_RE.captures(cleaned) {
                        if let Some(padded) = pm.get(1).and_then(|g| to_int(g.as_str())) {
                            if padded > 0.0 && padded != sec.episode_number {
                                // padded number precedes the trailing number
                                let first = cleaned.find(&tnum.to_string());
                                if let Some(first_pos) = first {
                                    if pm.get(1).unwrap().start() < first_pos
                                        && pm.get(1).unwrap().start() < tpos
                                    {
                                        return Some(ParseResult::new(
                                            sec.season,
                                            padded,
                                            None,
                                            "medium",
                                        ));
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
        return Some(sec);
    }

    // whole trailing number at the gentlest tier
    if let Some((_pos, num)) = trail {
        return Some(ParseResult::new(1, whole(num), None, "low"));
    }
    from_isolated_number(cleaned)
}

#[cfg(test)]
mod tests {
    #[test]
    fn season_labels_lose_the_release_tags() {
        for (raw, want) in [
            ("[Grp] Teacup Rally S1", "Teacup Rally S1"),
            ("Moss Garden S04 720p BDRip Dual Audio 10 bits x265-GRP", "Moss Garden S04"),
            ("[Grp] Cobble Hill (Season 2) [Multi-Subs][720p x264]", "Cobble Hill (Season 2)"),
            ("Eastwick Tea House S03 WEBRip 1080p AAC x264-GRP", "Eastwick Tea House S03"),
            ("[Grp] Ribbon Canal (BluRay 1080p) [Dual Audio] (Batch)", "Ribbon Canal"),
            ("[Grp] Brass Thimble v3 [720p BluRay][AV1][dual audio]", "Brass Thimble"),
            ("[Grp] Picnic Basket  Second Course", "Picnic Basket Second Course"),
            ("[Grp] Teapot S2 - Afternoon", "Teapot S2 - Afternoon"),
            ("[Grp] Biscuit Tin (Unopened) (Season 2) [1080p][HEVC x265 10bit][Dual-Audio][Multi-Subs]", "Biscuit Tin (Unopened) (Season 2)"),
            // what a folder of the user's own naming says stays
            ("Willow Lane Season 2 - The Bakery", "Willow Lane Season 2 - The Bakery"),
            ("02 - Rooftop Club", "02 - Rooftop Club"),
            ("3d - Shorts (2019)", "3d - Shorts (2019)"),
            ("Rooftop Club (Deluxe)", "Rooftop Club (Deluxe)"),
            ("Film (1998)", "Film (1998)"),
            ("S1", "S1"),
            // "web" is a word too; a tag only as WEB-DL / WEBRip, or in capitals with other tags
            ("Lost in the Cotton Web", "Lost in the Cotton Web"),
            ("Cotton Web Season 2", "Cotton Web Season 2"),
            ("Pale Meadow S01 WEB-DL 720p", "Pale Meadow S01"),
            ("Pale Meadow S02 (WEB)", "Pale Meadow S02"),
            ("Pale Meadow S03 WEB x264", "Pale Meadow S03"),
        ] {
            assert_eq!(clean_season_label(raw), want, "{raw}");
        }
    }

    use super::*;

    // (filename, expected_episode, expected_season, expected_end)
    const FIXTURES: &[(&str, f64, u32, Option<f64>)] = &[
        ("[Group] Hayabusa Lane - S01E09.mkv", 9.0, 1, None),
        ("[Wren] Hachimitsu Ya - 09 (1080p) [3BE20900].mkv", 9.0, 1, None),
        ("Title Name - 09v2.mkv", 9.0, 1, None),
        ("Title Name - 05-06.mkv", 5.0, 1, Some(6.0)),
        // a range that goes down is no range: the first number alone, never an empty span
        ("Title Name - 12-08.mkv", 12.0, 1, None),
        ("Hayabusa Lane 09 [1080p].mkv", 9.0, 1, None),
        ("[Group] Pickle Jar Society - 01 [1080p].mkv", 1.0, 1, None),
        ("[Thistlewood] Bumblebee Station - 02 [1080p][Multiple Subtitle][24C6F4EF].mkv", 2.0, 1, None),
        ("[-ZV-] Hanamaru Tanteidan 3 - 06 [1080p][BDRip][x265][AAC].mkv", 6.0, 1, None),
        ("[Owlet] Clover Farm - Special 02.mkv", 2.0, 0, None),
        ("[Group] Title - S02E05v2 [720p].mkv", 5.0, 2, None),
        ("Title Name - 113.mkv", 113.0, 1, None),
        ("[Sleet] Sundial - 12 (Final) [x265][10bit].mkv", 12.0, 1, None),
    ];

    #[test]
    fn fixture_battery() {
        for (filename, ep, season, end) in FIXTURES {
            let result = parse_filename(filename)
                .unwrap_or_else(|| panic!("no parse for {}", filename));
            assert_eq!(result.episode_number, *ep, "{}", filename);
            assert_eq!(result.season, *season, "{}", filename);
            assert_eq!(result.episode_end, *end, "{}", filename);
            assert!(
                result.confidence == "high" || result.confidence == "medium",
                "{}",
                filename
            );
        }
    }

    #[test]
    fn an_explicit_season_token_beats_an_ordinal_in_a_folder_name() {
        assert_eq!(season_from_release_name("[Group] Pomelo Drift S3 - The 2nd Picnic"), Some(3));
        assert_eq!(season_from_release_name("[Group] Pomelo Drift S1 OVAs - Seaside Trip (2011)"), Some(1));
        assert_eq!(season_from_release_name("Paper Swans 2nd Season"), Some(2));
        assert_eq!(season_from_release_name("Season 3"), Some(3));
        assert_eq!(season_from_release_name("Specials"), Some(0));
    }

    #[test]
    fn versions_mid_name_season_dash_and_dotted_numbers() {
        for (file, number, season) in [
            ("[Tessera] Tin Gull HD Remaster - 14v2 - Kelp Soup [BD 720p HEVC FLAC][B7AABF64].mkv", 14.0, 1),
            ("[Tessera] Tin Gull HD Remaster - 27v2 - Seaweed Hats [BD 720p].mkv", 27.0, 1),
            ("Kelpie_Run_03.BluRay_[x264_FLAC]-Tern.mkv", 3.0, 1),
            ("Kelpie_Run_18.BluRay_[x264_FLAC]-Tern.mkv", 18.0, 1),
            ("Kelpie_Run_07[v2].BluRay_[x264_FLAC]-Tern.mkv", 7.0, 1),
            ("[Teasel] Gravel Saints S4 - 07.mkv", 7.0, 4),
            ("[Group] Show Season 2 - 05 [1080p].mkv", 5.0, 2),
            ("Show S2 - 13.5.mkv", 13.5, 2),
            ("Show S2 - 05-06.mkv", 5.0, 2),
        ] {
            let r = parse_filename(file).unwrap_or_else(|| panic!("no parse for {file}"));
            assert_eq!((r.episode_number, r.season), (number, season), "{file}");
        }
        assert_eq!(parse_filename("Show S2 - 05-06.mkv").unwrap().episode_end, Some(6.0));
    }

    #[test]
    fn explicit_episode_markers_and_release_versions() {
        for (file, number, season, end) in [
            ("[Group] 404 - Lantern Street - E07v2.mkv", 7.0, 1, None),
            ("[Group] 404 - Lantern Street - E01v2.mkv", 1.0, 1, None),
            ("314 - Some Numeric Title - EP12v2.mkv", 12.0, 1, None),
            ("314 - Some Numeric Title - Episode 12V2.mkv", 12.0, 1, None),
            ("Title 57 - E13.5v2.mkv", 13.5, 1, None),
            ("Title 57 - E12-E13v2.mkv", 12.0, 1, Some(13.0)),
            ("[Group] Title 57 - S02E05v2 [720p].mkv", 5.0, 2, None),
            ("Title - S02E05-E06v2.mkv", 5.0, 2, Some(6.0)),
            ("Title - S02E13.5v2.mkv", 13.5, 2, None),
            ("[Group] 404 - Lantern Street - S01E06.5.mkv", 6.5, 1, None),
            ("Title - S02E05 - Room 13.5.mkv", 5.0, 2, None),
            ("Title - 107v2.mkv", 107.0, 1, None),
            ("Title - 13.5.mkv", 13.5, 1, None),
            ("Title - 13.5v2.mkv", 13.5, 1, None),
            ("Title[S02E05v2].mkv", 5.0, 2, None),
            ("Title - [E12v2].mkv", 12.0, 1, None),
            ("Title - 05-06v2.mkv", 5.0, 1, Some(6.0)),
            ("Brindlewick - 029 - Wet Paint.mkv", 29.0, 1, None),
            ("Brindlewick - 031 - Soup Day.mkv", 31.0, 1, None),
            ("Brindlewick - 033 - Seven Buttons And 2 Spoons.mkv", 33.0, 1, None),
        ] {
            let result = parse_filename(file).unwrap_or_else(|| panic!("no parse for {file}"));
            assert_eq!((result.episode_number, result.season, result.episode_end), (number, season, end), "{file}");
        }
    }

    #[test]
    fn creditless_credits_named_in_a_tag_a_hash_or_japanese() {
        for f in [
            "NCOP #03.mkv",
            "NCED #02.mkv",
            "[Cobalt Den] Marrowgate - 014 - K.O. [Clean Opening][720p].mkv",
            "[Cobalt Den] Marrowgate - 015 - Laundry Day [Clean Ending][720p].mkv",
            "[\u{30cd}\u{30b8}] \u{3086}\u{3073}\u{308f}\u{5c4b}\u{3055}\u{3093} OVA \u{6620}\u{50cf}\u{7279}\u{5178}\u{300c}\u{30ce}\u{30f3}\u{30c6}\u{30ed}\u{30c3}\u{30d7}ED\u{300c}x\u{300d}[1280x720 AVC AAC].mkv",
        ] {
            assert!(is_op_ed(f), "{f}");
            assert!(specials_slot(f).is_some(), "{f}");
        }
        assert!(!is_op_ed("[Cobalt Den] Marrowgate - 001 - A Debt of $$1,250 and a Goat.mkv"));
    }

    #[test]
    fn season_x_episode_halves_titles_with_numbers_and_bracketed_seasons() {
        let got = |n: &str| parse_filename(n).map(|r| (r.season, r.episode_number, r.episode_end));
        // 'NxNN', even after a number in the title ('08', '9')
        assert_eq!(got("Gearbloom 08 3x11.mkv"), Some((3, 11.0, None)));
        assert_eq!(got("Duckweed Pond 9 2x04.mkv"), Some((2, 4.0, None)));
        assert_eq!(got("Pumpkin Brigade 1x01.mkv"), Some((1, 1.0, None)));
        // a resolution is no season x episode
        assert_eq!(got("Show - 12 [720x480].mkv"), Some((1, 12.0, None)));
        // a decimal joined to a word is the title's ('4.5-Volt')
        assert_eq!(got("[Teasel] 4.5-Volt Radio - 08.mkv"), Some((1, 8.0, None)));
        assert_eq!(got("Thimble Row - 11.5.mkv"), Some((1, 11.5, None)));
        // 'Pocket Watch 1_2' is ½, not episodes 1 to 2
        assert_eq!(got("[Mossbank] Pocket Watch 1_2 - 14 [720p].mkv"), Some((1, 14.0, None)));
        // a season token in brackets before the dash
        assert_eq!(got("[G] Show Returns (S3) - 02v2 (WEB 1080p).mkv"), Some((3, 2.0, None)));
        // a number framed by bare dashes, before numbers in the episode's title
        assert_eq!(got("[Tinyhorn] Gale Fishers -61- Salt × 5 Pepper × Tide.mkv"), Some((1, 61.0, None)));
        // a two-part episode's 'Part 1' after its own number
        assert_eq!(got("[Larch] Rookery Chronicle - 127 - Market Day - Part 1.mkv"), Some((1, 127.0, None)));
        // nor is it a folder's order number
        assert_eq!(clean_title_name("4.5-Volt Radio"), "4.5-Volt Radio");
        assert_eq!(clean_title_name("1. Ostrel"), "Ostrel");
    }

    #[test]
    fn a_number_with_two_or_three_decimals_is_one_number() {
        for (f, n) in [
            ("[Group] Pinecone Relay - Leg 31.04.mkv", 31.04),
            ("[Group] Pinecone Relay - Lap 2.75.mkv", 2.75),
            ("[Group] Pinecone Relay - Leg 0.857.mkv", 0.857),
        ] {
            assert_eq!(parse_filename(f).map(|r| r.episode_number), Some(n), "{f}");
        }
        // a film's version number inside its title is no episode number
        assert_ne!(parse_filename("[Gannet] Orchidra 4.06 Lighthouse Keeper (2015) [BD 1080p x265].mkv").map(|r| r.episode_number), Some(4.06));
        // audio channels and dates are not episodes
        assert_eq!(parse_filename("Show - 05 [AAC2.0].mkv").map(|r| r.episode_number), Some(5.0));
        assert_eq!(parse_filename("Show - 07 (DDP5.1).mkv").map(|r| r.episode_number), Some(7.0));
    }

    #[test]
    fn a_season_tagged_special_keeps_its_own_number() {
        let r = parse_filename("S01OAD02-Picnic Plans, Part 1 [03B98527].mkv").unwrap();
        assert_eq!((r.season, r.episode_number), (0, 2.0));
        let r = parse_filename("[Group] Lemon Tree Lane - S03SP02 (31.4).mkv").unwrap();
        assert_eq!((r.season, r.episode_number), (0, 2.0));
    }

    #[test]
    fn ovas_and_films_are_told_by_their_tags_not_their_episode_titles() {
        for f in [
            "[Group] Hamster Patrol - 14 (OVA).mkv",
            "[Group] Duckweed Pond - S01E27 (OVA).mkv",
            "[Fennel] Sock Puppet Theatre - 12 (Special) [7290B0EC].mkv",
            "[Pumice] Oddball Knitters 08v2 OVA Encore (BD 720p HEVC).mkv",
            "[Pumice] Oddball Knitters 09 OVA Lost Recipe Book (DVD 576p HEVC).mkv",
            "[Saffron] Kurumi Bakery - Last Batch Before Dawn (Movie) [1080p] [HEVC WEBRip].mkv",
            "03 -Snowed in at the cabin [OVA][720p].mkv",
            "[Group] Ladle Squad - S01SP1.mkv",
            "[Group] Kurumi Bakery - S02OVA.mkv",
            "[\u{30cd}\u{30b8}] \u{3086}\u{3073}\u{308f}\u{5c4b}\u{3055}\u{3093} OVA \u{7b2c}01\u{8a71}\u{300c}x\u{300d}[1280x720 AVC AAC].mkv",
            "[\u{30cd}\u{30b8}] \u{3086}\u{3073}\u{308f}\u{5c4b}\u{3055}\u{3093} zoku(OVA2) \u{7b2c}02\u{8a71}(\u{7d42})\u{300c}x\u{300d}[1280x720 AVC AAC].mkv",
        ] {
            assert!(tagged_special(f), "{f}");
        }
        for f in [
            "Brindlewick - 251 - Special Delivery For The Mayor.mkv",
            "S01E17- Special Of The Day [512227DF].mkv",
            "[Cobalt Den] Thimble Row - 047 - Special Order - Three Muffins Short.mkv",
            "[Tinyhorn] Gale Fishers -66- Special Rescue at Low Tide.mkv",
            "[Group] Quarrel Bells - 12.mkv",
            "[OVA] Show - 03.mkv",
            "[\u{30cd}\u{30b8}] \u{3086}\u{3073}\u{308f}\u{5c4b}\u{3055}\u{3093} \u{7b2c}01\u{8a71}\u{300c}x\u{300d}[1280x720 AVC AAC].mkv",
            "[Group] Show - S01E05.mkv",
        ] {
            assert!(!tagged_special(f), "{f}");
        }
        for f in [
            "Cobblestone OVA.mkv",
            "Tin Bell Special.mkv",
            "[Group] Usagi Ramen - Movie.mkv",
            "[Group] Riverhouse - OAV - Ferrymen at Dusk.mkv",
            "Biscuit.Patrol.Film.Lost.at.the.Fair.2030.1080p.AMZN.WEB-DL.DUAL.DDP5.1.H.265.MSubs-Quokka.mkv",
            "[Cobalt Den] Chestnut Parlor Bonus.mkv",
            "S01OVA-Rainy Day Detour [7A6097FD].mkv",
            "S02OVA.mkv",
        ] {
            assert!(named_special(f), "{f}");
        }
        assert!(!named_special("[Cobalt Den] Marrowgate - Kitchen Duty.mkv"));
        assert!(!named_special("Quiet Specialist.mkv"));
    }

    #[test]
    fn credit_versions_with_a_letter_are_openings_and_endings() {
        for f in ["[Group] Pinecone Relay - S01 NCOP 01a.mkv", "[Group] Pinecone Relay - S02 NCED 03b.mkv", "[Group] Ombrevale - S01 NCED 02a.mkv", "Show - NCOP1b.mkv"] {
            assert!(is_op_ed(f), "{f}");
            assert!(specials_slot(f).is_some_and(|n| n >= 1), "{f}");
        }
        // a letter that starts a word is no version
        assert!(!is_op_ed("Show - OVA 1st Part.mkv"));
        assert!(!is_op_ed("[Group] Pinecone Relay - Leg 31.04.mkv"));
    }

    #[test]
    fn numbered_specials_and_oped_versions() {
        for (file, slot, oped) in [
            ("[Group] 404 - Lantern Street - SP01.mkv", 1, false),
            ("[Group] 404 - Lantern Street - SP02.mkv", 2, false),
            ("[Group] 404 - Lantern Street - SP03v2.mkv", 3, false),
            ("[Group] 404 - Lantern-Street - SP02v2.mkv", 2, false),
            ("Show - Special 03v2 [1080p].mkv", 3, false),
            ("Show - OVA 01v2.mkv", 1, false),
            ("Show - NCOP01v2.mkv", 1, true),
            ("Show - NCED02V2 [1080p].mkv", 2, true),
            ("Show - OP1v2.mkv", 1, true),
            ("Show - ED2v2.mkv", 2, true),
            ("Opening 01v2.mkv", 1, true),
            ("Ending 02v2.mkv", 2, true),
            ("NCOPv2.mkv", 0, true),
            ("[Cobweb] Muffin Tin - NCED [49A733C9].mkv", 0, true),
            ("[Group] Toolbox S1 - Opening.mkv", 0, true),
            ("[Group] Toolbox S2 - Ending.mkv", 0, true),
            ("[Thistlewood] Turnip Kingdom - OP [Dual-Audio][720p][HEVC].mkv", 0, true),
            ("[Group] Tidepool Wardens - Clean Ending.mkv", 0, true),
        ] {
            assert_eq!(specials_slot(file), Some(slot), "{file}");
            assert_eq!(is_op_ed(file), oped, "{file}");
            let result = parse_filename(file).unwrap();
            assert_eq!((result.season, result.episode_number), (0, slot as f64), "{file}");
            assert_eq!(result.kind.as_deref(), oped.then_some("oped"), "{file}");
        }
        for file in ["Show - 12 - The Happy Ending.mkv", "Show - 03 - Opening Ceremony.mkv", "Show - 02 - Special Guest.mkv", "Show - S01E12 - Ending.mkv", "Show - 03 - Opening.mkv", "Show - S01E12 - Summer Is A Never-Ending Song.mkv"] {
            assert_eq!(specials_slot(file), None, "{file}");
            assert!(!is_op_ed(file), "{file}");
        }
    }

    #[test]
    fn unparsable_returns_none() {
        assert!(parse_filename("OVA - Making Of.mkv").is_none());
    }

    #[test]
    fn regex_tier_catches_exotic() {
        let result = parse_filename("Some_Rare_Encode_07.mkv").unwrap();
        assert_eq!(result.episode_number, 7.0);
    }

    #[test]
    fn normalize_path_law() {
        assert_eq!(
            normalize_path("D:\\Media\\2030\\Title\\File.MKV"),
            "d:/media/2030/title/file.mkv"
        );
        assert_eq!(normalize_path("/D/Media/file.mkv"), "d/media/file.mkv");
        assert_eq!(
            normalize_path("D:\\A\\b"),
            normalize_path("d:/a/B")
        );
    }

    #[test]
    fn dialects_release_names() {
        assert_eq!(
            season_from_release_name("Gumboot Brigade S01 1080p WEBRip AAC x265-BRAMBLE"),
            Some(1)
        );
        assert_eq!(
            season_from_release_name("Gumboot Brigade S02 1080p WEBRip AAC x265-BRAMBLE"),
            Some(2)
        );
        assert_eq!(
            season_from_release_name("Tidy Kitchen S03P02 1080p Dual Audio"),
            Some(3)
        );
        assert_eq!(
            season_from_release_name("[Group] Pocket Diner (Night Shift) (Season 1) [1080p]"),
            Some(1)
        );
        assert_eq!(season_from_release_name("[Group] Pocket Diner (Season 03) [1080p]"), Some(3));
        assert_eq!(season_from_release_name("Ramen Alley S02 1080p"), Some(2));
        assert_eq!(season_from_release_name("Under The Sofa"), None);
        // 'Tidy Kitchen S03P02' — S_TOKEN must see the boundary after S03
    }

    #[test]
    fn dialects_title_cleaning() {
        assert_eq!(strip_numbering("3. Ostrel Second Helping"), "Ostrel Second Helping");
        assert_eq!(clean_title_name("4d - Sketches (1998)"), "Sketches");
        assert_eq!(clean_title_name("4e - Puppet Show (1999-2001)"), "Puppet Show");
        assert_eq!(clean_title_name("Spindrift (1996-2004)"), "Spindrift");
        assert_eq!(
            clean_title_name("4 Cups Of Tea"),
            "4 Cups Of Tea"
        );
        assert_eq!(
            clean_title_name("Rookery Box Set (001-184 + Extras)"),
            "Rookery Box Set (001-184 + Extras)"
        );
    }

    #[test]
    fn dialects_season_folders() {
        assert_eq!(season_from_folder("3d - Extras"), Some(0));
        assert_eq!(season_from_folder("01 - Season 2"), Some(2));
        assert_eq!(season_from_folder("(1.5) OVA"), Some(0));
        assert_eq!(season_from_folder("Season 1 - Muffins"), Some(1));
        assert_eq!(season_from_folder("Season 14 - Spring Cleaning"), Some(14));
        assert_eq!(season_from_folder("Season 2 Garden Party"), Some(2));
        assert_eq!(season_from_folder("Season 3 Kite Flying"), Some(3));
        assert_eq!(season_from_folder("Season 01 (Dual Audio)"), Some(1));
        assert_eq!(season_from_folder("001 OP"), Some(0));
        assert_eq!(season_from_folder("002 ED"), Some(0));
        assert_eq!(season_from_folder("NCOP & NCED"), Some(0));
        assert_eq!(season_from_folder("OPs and EDs"), Some(0));
        assert_eq!(season_from_folder("Trailers"), Some(0));
        assert_eq!(season_from_folder("PV"), Some(0));
        assert_eq!(season_from_folder("Picture Drama"), Some(0));
        assert_eq!(season_from_folder("Other"), Some(0));
    }

    #[test]
    fn mostly_special_words_law() {
        let s = |name: &str| season_from_folder(name);
        assert_eq!(s("Movies + Especials + Extras + OVA"), Some(0));
        assert_eq!(s("Espacials + Extras"), Some(0));
        assert_eq!(s("NCOP & NCED"), Some(0));
        assert_eq!(s("OVA Extras"), Some(0));
        // '[Cobalt Den] Tin Bell + Special [BD][Dual Audio][1080p]' is
        // a SHOW folder, not a specials season — the strict folder tier
        // (which does not strip group tags) leaves it alone
        let showish = "[Cobalt Den] Tin Bell + Special [BD][Dual Audio][1080p]";
        assert_eq!(season_from_folder(showish), None);
    }

    #[test]
    fn specials_slots() {
        assert_eq!(specials_slot("Opening 01.mkv"), Some(1));
        assert_eq!(specials_slot("NCOP 3.mkv"), Some(3));
        assert_eq!(specials_slot("ED2 [1080p].mkv"), Some(2));
        assert_eq!(specials_slot("Show - Ending 02.mkv"), Some(2));
        assert_eq!(specials_slot("Show - 12 - The Happy Ending.mkv"), None);
        assert_eq!(specials_slot("OVA.mkv"), Some(0));
        assert_eq!(specials_slot("NCOP.mkv"), Some(0));
        assert_eq!(specials_slot("Show - NCOP 01.mkv"), Some(1));
        assert_eq!(specials_slot("Duckweed Pond - Movie 01 - Faded Shoreline.mkv"), Some(1));
        assert!(is_op_ed("NCOP 3.mkv"));
        assert!(is_op_ed("Opening 01.mkv"));
        assert!(!is_op_ed("OVA.mkv"));
        assert!(!is_op_ed("Special 02.mkv"));
    }

    #[test]
    fn decimal_recap_slots() {
        // Thimble Row 11.5 displays as 11.5, not 5
        let r = parse_filename("Thimble Row - 11.5.mkv").unwrap();
        assert_eq!(r.episode_number, 11.5);
        // Nocturne 'Ver2.3b' is a version, not an episode: with no other
        // number, isolated tier finds none → None (whole title)
        assert!(parse_filename("Nocturne Ver2.3b.mkv").is_none());
    }

    #[test]
    fn brindlewick_padded_veto() {
        let r = parse_filename("brindlewick - 064 - bus 11 is late.mkv").unwrap();
        assert_eq!(r.episode_number, 64.0);
    }

    #[test]
    fn numbers_in_the_episode_title_after_the_framed_number_are_title_text() {
        for (name, ep) in [
            ("Brindlewick - 142 - The 9-Minute Omelette.mkv", 142.0),
            ("Brindlewick - 218 - 2 Cats And 1 Ladder.mkv", 218.0),
            ("Brindlewick - 187 - Back To Platform 11.mkv", 187.0),
            ("[Cobalt Den] Thimble Row - 204 - Lunch For 40 Guests.mkv", 204.0),
            ("[Cobalt Den] Thimble Row - 236 - The 6-14 Night Shift.mkv", 236.0),
            ("[Cobalt Den] Rookery Chronicle - 471 - Room 1 Has No Windows.mkv", 471.0),
            ("[Cobalt Den] Rookery - 109 - 40 Winks Before Supper.mkv", 109.0),
            ("Show - 12v2 - Title 3.mkv", 12.0),
        ] {
            let r = parse_filename(name).unwrap();
            assert_eq!((r.season, r.episode_number, r.episode_end), (1, ep, None), "{name}");
        }
    }

    #[test]
    fn jp_marker_law() {
        let r = parse_filename("[Rip] Yubiwaya zoku \u{7b2c}01\u{8a71}.mkv").unwrap();
        assert_eq!(r.episode_number, 1.0);
        assert_eq!(r.confidence, "high");
    }
}
