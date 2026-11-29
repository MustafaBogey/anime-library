//! Episode titles for display: a release file name made readable.
//!
//! `Duskreach - 022 - The Man Who Hates Lamplighter.mkv` becomes `The Man Who Hates Lamplighter`:
//! the series name and episode marker that the file name repeats go, and so do release groups,
//! technical tags (`[BD 1080p 10bit][x265 HEVC][Dual-Audio 5.1]`, `(1080p)`), CRC hashes,
//! version suffixes and release tails (`.1080p.BluRay.10-Bit.FLAC2.0.x265-GROUP`), and
//! underscores or dots used as spaces. OP/ED files read as `Opening 2` / `Ending 1` unless the
//! name carries the song's title. When nothing meaningful is left the title falls back to
//! `Episode N` (`Special N` for season 0, `Opening / Ending` for OP/ED files).
//!
//! Pure functions, no I/O: [`display_title`] for what to show, [`clean_title`] when the caller
//! wants to know whether the file name had a title at all, [`fallback_title`] for the fallback
//! alone.

use once_cell::sync::Lazy;
use regex::Regex;

/// The title to show for an episode: [`clean_title`], else [`fallback_title`].
pub fn display_title(
    file_name: &str,
    series: &str,
    season: i64,
    number: f64,
    end: Option<f64>,
    kind: Option<&str>,
) -> String {
    display_title_or(file_name, series, season, number, end, kind, None)
}

/// [`display_title`] with an online title (the episode-title job's) in between: the file
/// name's title wins, the online one replaces only the fallback, and OP/ED files never take
/// one.
pub fn display_title_or(
    file_name: &str,
    series: &str,
    season: i64,
    number: f64,
    end: Option<f64>,
    kind: Option<&str>,
    online: Option<&str>,
) -> String {
    clean_title(file_name, series, number, kind)
        .or_else(|| online.filter(|t| kind != Some("oped") && !t.trim().is_empty()).map(|t| t.trim().to_string()))
        .unwrap_or_else(|| fallback_title(season, number, end, kind))
}

/// What a title falls back to: `Episode 12`, `Episodes 21–22`, `Special 3`, `Opening / Ending`.
pub fn fallback_title(season: i64, number: f64, end: Option<f64>, kind: Option<&str>) -> String {
    if kind == Some("oped") {
        return "Opening / Ending".into();
    }
    let n = crate::types::format_episode_number(number);
    match end.filter(|e| *e > number) {
        Some(e) => format!("Episodes {n}–{}", crate::types::format_episode_number(e)),
        None if season == 0 => format!("Special {n}"),
        None => format!("Episode {n}"),
    }
}

/// The episode's own title from its file name, or `None` when the name carries none (only the
/// series, the number and tags). An OP/ED file without a song title gives `Opening 2` etc.
pub fn clean_title(file_name: &str, series: &str, number: f64, kind: Option<&str>) -> Option<String> {
    let s = normalize(file_name);
    if s.is_empty() {
        return None;
    }
    let oped = kind == Some("oped");
    // OP/ED first: "NCOP 02", "ED 01 - Song", "OP 02v2", a lone "OP"
    if let Some((label, end)) = op_ed_marker(&s, oped) {
        return meaningful(&rest_after(&s, end), series).or(Some(label));
    }
    if let Some(mut end) = episode_marker(&s, series, number) {
        // a release that repeats its whole name after the marker:
        // `Show - S02E07 [tags] Show 2nd Season - 07 [tags]`
        while let Some(e) = repeat_marker(&s[end..], number) {
            end += e;
        }
        return meaningful(&rest_after(&s, end), series).or_else(|| name_before(&s, end, series, number));
    }
    // no marker: what's left once the series name and release tail go (a movie's subtitle,
    // where a trailing year is the release's: `Vela Arc 2025`), and a leading track number
    // (`40 - Absolutely`)
    let body = strip_series_prefix(&s, series);
    let body = LEAD_NUM.replace(body, "");
    meaningful(&cut_tech_tail(&body, true), series)
}

static LEAD_NUM: Lazy<Regex> = Lazy::new(|| Regex::new(r"^\d{1,4}\s*-\s+").unwrap());

/// The end of a second marker for the same number in `rest`, if the name repeats after one.
fn repeat_marker(rest: &str, number: f64) -> Option<usize> {
    [&*SXXEYY, &*DASH_NUM, &*PREFIXED].iter().find_map(|re| {
        re.captures_iter(rest).filter(|c| num_of(c).is_some_and(|n| (n - number).abs() < 1e-6)).last().map(|c| c.get(0).unwrap().end())
    })
}

static MOVIE_TAIL: Lazy<Regex> = Lazy::new(|| Regex::new(r"(?i)\s*-?\s*\b(?:the\s+)?(?:movie|film)\b.*$").unwrap());
static OVA_TAIL: Lazy<Regex> = Lazy::new(|| Regex::new(r"(?i)\s*-?\s*\b(?:ova|oad|oav)$").unwrap());
/// Season markers that must never become a name: `S02E00v2`, `1x24`.
static MARKERISH: Lazy<Regex> = Lazy::new(|| Regex::new(r"(?i)\bS\d{1,2}[\s._-]?E|\b\d{1,2}x\d{1,3}\b").unwrap());
/// Particles a name can't start with: stripping the series off `Garasu no Meikyuu` leaves one.
const PARTICLES: &[&str] = &["no", "to", "wa", "ga", "ni", "de", "wo", "o"];
static ZERO_TAIL: Lazy<Regex> = Lazy::new(|| Regex::new(r"[\s-]*0+[\s-]*$").unwrap());
static NAMED_PART: Lazy<Regex> = Lazy::new(|| Regex::new(r"(?i)\b(?:part|trailer|pv|cm|teaser|preview)\s*\d{1,2}\s*$").unwrap());

/// When nothing follows the marker, the name before it, for files that are named rather than
/// numbered: a movie (`The Last - Kazemaru The Movie 07`, `Kaichuu Shotou - Movie`), an episode 0
/// (`Bunshi Lost Cats - Dead Pear - 00`), a part or trailer (`The Final Season Part 3`).
/// Arc names before an ordinary episode number (`Yoru Kisha-hen - 01`) never count.
fn name_before(s: &str, end: usize, series: &str, number: f64) -> Option<String> {
    let head = s[..end].trim_end_matches(|c: char| c.is_whitespace() || c == '-');
    let (head, keyword) = if NAMED_PART.is_match(head) {
        (head.to_string(), None)
    } else if MOVIE_TAIL.is_match(head) {
        (MOVIE_TAIL.replace(head, "").into_owned(), Some("Movie"))
    } else if OVA_TAIL.is_match(head) {
        (OVA_TAIL.replace(head, "").into_owned(), None)
    } else if number == 0.0 {
        (ZERO_TAIL.replace(head, "").into_owned(), None)
    } else {
        return None;
    };
    if MARKERISH.is_match(&head) {
        return keyword.map(String::from);
    }
    let starts_mid_phrase = |t: &str| t.split_whitespace().next().is_some_and(|w| PARTICLES.contains(&w.to_lowercase().as_str()));
    let stripped = strip_series_prefix(&head, series);
    if starts_mid_phrase(stripped) {
        // `Garasu no Meikyuu Kaprisu no Mayu 0` keeps its whole name
        return meaningful(&head, series).or_else(|| keyword.map(String::from));
    }
    let segments: Vec<&str> = stripped.split(" - ").map(str::trim).filter(|p| !p.is_empty()).collect();
    let series_words = words_of(series);
    let series_like = |p: &str| {
        let w = words_of(p);
        !w.is_empty() && w.iter().all(|w| series_words.contains(w) || ["the", "no", "to", "of", "wa", "ga"].contains(&w.as_str()))
    };
    let named = if segments.len() >= 2 || stripped.len() != head.len() {
        segments.iter().rev().find(|p| !series_like(p)).map(|p| p.to_string())
    } else {
        // one segment, the file's own series name, unless it starts with ours: `Septet Nine
        // Kuuchuu Shoko…` under `Septet Nine - Endless Archive…`
        segments.first().and_then(|p| {
            let mut w = p.split_whitespace().peekable();
            let mut dropped = 0;
            while w.peek().is_some_and(|x| series_words.contains(&alnum_key(x))) {
                w.next();
                dropped += 1;
            }
            let rest = w.collect::<Vec<_>>().join(" ");
            (dropped > 0).then(|| if starts_mid_phrase(&rest) { p.to_string() } else { rest })
        })
    };
    named.and_then(|n| meaningful(&n, series)).or_else(|| keyword.map(String::from))
}

fn words_of(s: &str) -> Vec<String> {
    s.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).map(|w| w.to_lowercase()).collect()
}

// ----------------------------------------------------------------------------- normalizing --

const VIDEO_EXTS: &[&str] = &[
    "mkv", "mp4", "m4v", "avi", "webm", "mov", "wmv", "ts", "m2ts", "flv", "ogm", "mpg", "mpeg", "rmvb",
];

fn strip_ext(name: &str) -> &str {
    match name.rfind('.') {
        Some(i) if VIDEO_EXTS.contains(&name[i + 1..].to_ascii_lowercase().as_str()) => &name[..i],
        _ => name,
    }
}

static SQUARE: Lazy<Regex> = Lazy::new(|| Regex::new(r"\[[^\]]*\]|\{[^}]*\}|【[^】]*】").unwrap());
static SPACES: Lazy<Regex> = Lazy::new(|| Regex::new(r"\s+").unwrap());
static YEAR: Lazy<Regex> = Lazy::new(|| Regex::new(r"^(?:19|20)\d\d$").unwrap());
/// A second extension inside the name: `Trailer v2.avi (18.1MB) 90D910B4.avi`.
static INNER_EXT: Lazy<Regex> = Lazy::new(|| Regex::new(r"(?i)\.(?:mkv|mp4|avi)\b").unwrap());
/// A name that ends in an abbreviation: `B.D.N.`, `H.T.`.
static ABBR_END: Lazy<Regex> = Lazy::new(|| Regex::new(r"(?:^|[\s\-])(?:\p{L}\.)+\p{L}\.$").unwrap());

/// `trimmed` with its final dot back when `full` ends in an abbreviation.
fn keep_abbr_dot(full: &str, trimmed: &str) -> String {
    let full = full.trim_end_matches(|c: char| c.is_whitespace() || ",;:-".contains(c));
    if !trimmed.is_empty() && !trimmed.ends_with('.') && ABBR_END.is_match(full) && full.trim_end_matches('.').ends_with(trimmed.trim_end_matches('.')) {
        format!("{trimmed}.")
    } else {
        trimmed.to_string()
    }
}

/// Extension, bracketed tags and technical parentheses gone; separators made spaces.
fn normalize(file_name: &str) -> String {
    let s = strip_ext(file_name.trim());
    let s = SQUARE.replace_all(s, " ");
    let s = INNER_EXT.replace_all(&s, " ");
    let s = s.replace('_', " ");
    let mut s = keep_abbr_dot(s.trim(), s.trim_matches(|c: char| c.is_whitespace() || c == '.'));
    if !s.contains(' ') && s.matches('.').count() >= 2 {
        s = dots_to_spaces(&s);
    }
    let s = strip_tech_parens(&s);
    SPACES.replace_all(s.trim(), " ").into_owned()
}

/// Top-level `( … )` groups (nesting allowed) that hold a year or a release tag go:
/// `(2021)`, `(1080p)`, `(BD 1920x1080 HEVC softSub(PGS(chi+eng)))`. `(Not)` stays.
fn strip_tech_parens(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(open) = rest.find('(') {
        out.push_str(&rest[..open]);
        let mut depth = 0usize;
        let mut close = None;
        for (i, c) in rest[open..].char_indices() {
            match c {
                '(' => depth += 1,
                ')' => {
                    depth -= 1;
                    if depth == 0 {
                        close = Some(open + i);
                        break;
                    }
                }
                _ => {}
            }
        }
        let Some(close) = close else {
            out.push_str(&rest[open..]);
            return out;
        };
        let inner = rest[open + 1..close].trim();
        // `(WEB)` and `(Opus 2.0 1080p)` are tags; `(Web of Lies)` is a title
        let tech = YEAR.is_match(inner)
            || is_tech(inner)
            || inner.split(|ch: char| ch.is_whitespace() || ",+/_.()".contains(ch)).any(is_strict_tech);
        out.push_str(if tech { " " } else { &rest[open..=close] });
        rest = &rest[close + 1..];
    }
    out.push_str(rest);
    out
}

/// `Im.Now.Your.Cousin.S01E01` → `Im Now Your Cousin S01E01`, keeping `2.22` and `13.5`.
fn dots_to_spaces(s: &str) -> String {
    let b: Vec<char> = s.chars().collect();
    b.iter()
        .enumerate()
        .map(|(i, &c)| {
            let digits = i > 0 && i + 1 < b.len() && b[i - 1].is_ascii_digit() && b[i + 1].is_ascii_digit();
            if c == '.' && !digits { ' ' } else { c }
        })
        .collect()
}

static TECH: Lazy<Regex> = Lazy::new(|| {
    Regex::new(
        r"(?ix)^(?:
            (?:bd|dvd|web|tv)?\d{3,4}[pi] | \d{3,4}x\d{3,4}p? |
            [xh]\.?26[45] | hevc | avc | av1 | xvid | divx | vp9 | hi10p? | hdr(?:10)? |
            (?:8|10|12)[-\s]?bits? |
            blu-?ray | bd(?:rip|remux|mv)? | web(?:-?dl|-?rip)? | dvd(?:rip|5|9)? | hdtv | tvrip | remux | amzn | dsnp | adn | at-x |
            aac(?:[\d.x]+)? | flac(?:[\d.x]+)? | ac3(?:x\d)? | e-?ac-?3 | dts(?:-?hd)? | ddp?[\d.]* | opus | truehd | mp3 | lpcm |
            2audio | dual[-\s]?audio | multi[-\s]?(?:audio|subs?) | multiple\s+subtitle | msubs | (?:eng|multi)-subs |
            un-?c[ae]nsored | unsensored | softsubs? | hardsubs? | subbed | dubbed | raw |
            \d+(?:\.\d+)?[kmg]i?b
        )$",
    )
    .unwrap()
});

/// Tags that are also ordinary words (`Web of Lies`, `Raw Power`, `Magnum Opus`): they count
/// as tags only beside another tag (see [`cut_tech_tail`]) or alone in parentheses.
fn is_ambiguous_tech(token: &str) -> bool {
    let t = token.trim_matches(|c: char| "-_.,;:()[]".contains(c));
    ["web", "raw", "opus"].iter().any(|w| t.eq_ignore_ascii_case(w))
}

/// A tag that can't be an ordinary word.
fn is_strict_tech(token: &str) -> bool {
    is_tech(token) && !is_ambiguous_tech(token)
}

/// A release tag: resolution, codec, source, audio, `Dual-Audio`, a CRC, `v2`.
fn is_tech(token: &str) -> bool {
    let t = token.trim_matches(|c: char| "-_.,;:()[]".contains(c));
    if t.is_empty() {
        return false;
    }
    if TECH.is_match(t) {
        return true;
    }
    // a CRC32 like 5CFD71D1 (eight hex digits with at least one digit)
    if t.len() == 8 && t.chars().all(|c| c.is_ascii_hexdigit()) && t.chars().any(|c| c.is_ascii_digit()) {
        return true;
    }
    // `x265-GROUP`, `Bluray-1080p`: a tag glued to a release group (not `Spider-Web`)
    t.split('-').filter(|p| !p.is_empty()).any(|p| TECH.is_match(p) && p.len() > 2 && !is_ambiguous_tech(p))
}

// ---------------------------------------------------------------------------------- markers --

static OPED_NC: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?i)\b(?:NC|Clean\s*|Creditless\s*|Textless\s*)(OP|ED|Opening|Ending)\s*(\d{1,3})?[a-z]?(?:v\d)?\b").unwrap()
});
static OPED_ABBR: Lazy<Regex> = Lazy::new(|| Regex::new(r"\b(OP|ED)\s*(\d{1,3})?[a-z]?(?:v\d)?\b").unwrap());
static OPED_WORD: Lazy<Regex> = Lazy::new(|| Regex::new(r"(?i)\b(Opening|Ending|Intro|Outro)\s*(\d{1,3})?\b").unwrap());

/// An OP/ED marker: (`Opening 2`, where the marker ends).
fn op_ed_marker(s: &str, oped: bool) -> Option<(String, usize)> {
    let pick = |re: &Regex| {
        re.captures(s).map(|c| {
            let k = c[1].to_ascii_lowercase();
            let word = if k.starts_with('o') || k == "intro" { "Opening" } else { "Ending" };
            let label = match c.get(2).and_then(|n| n.as_str().parse::<u32>().ok()) {
                Some(n) => format!("{word} {n}"),
                None => word.to_string(),
            };
            (label, c.get(0).unwrap().end())
        })
    };
    pick(&OPED_NC).or_else(|| pick(&OPED_ABBR)).or_else(|| if oped { pick(&OPED_WORD) } else { None })
}

static SXXEYY: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?i)\bS\d{1,2}[\s._-]?E(?P<n>\d{1,4}(?:\.\d{1,3})?)(?:v\d+)?(?:-E?\d{1,4}\b)?\b(?:[\s.]v\d\b)?").unwrap()
});
static S_SPECIAL: Lazy<Regex> = Lazy::new(|| Regex::new(r"(?i)\bS\d{1,2}[\s._-]?(?:OVA|OAD|OAV|SP|S)(?P<n>\d{1,3})?(?:v\d)?\b").unwrap());
static S_COMPACT: Lazy<Regex> = Lazy::new(|| Regex::new(r"(?i)\bS\d{2}(?P<n>\d{2})\b").unwrap());
/// `saikano01`: a single word with the number glued on.
static GLUED: Lazy<Regex> = Lazy::new(|| Regex::new(r"(?i)^[a-z]+(?P<n>\d{1,4})(?:v\d)?$").unwrap());
static SEASON_X: Lazy<Regex> = Lazy::new(|| Regex::new(r"\b\d{1,2}x(?P<n>\d{1,3})\b").unwrap());
static KANJI: Lazy<Regex> = Lazy::new(|| Regex::new(r"第\s*(?P<n>\d{1,4})\s*[話回]").unwrap());
/// `桃のしずく02話`: only when it is this episode's number (a title may say `3話目`).
static KANJI_BARE: Lazy<Regex> = Lazy::new(|| Regex::new(r"(?P<n>\d{1,4})\s*話").unwrap());
static DASH_NUM: Lazy<Regex> = Lazy::new(|| Regex::new(r"(?:^|\s)-\s*(?P<n>\d{1,4}(?:\.\d{1,3})?)(?:v\d+)?(?:\s*-|\s|$)").unwrap());
static PREFIXED: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?i)(?:^|[\s-])(?:E|EP|Ep\.|Episode|#)\s*(?P<n>\d{1,4}(?:\.\d{1,3})?)(?:v\d+)?\b").unwrap()
});
static KEYWORD_NUM: Lazy<Regex> = Lazy::new(|| Regex::new(r"(?i)\b(?:OVA|OAD|OAV|SP|Special|Movie|Film)\s*(?P<n>\d{1,3})(?:v\d)?\b").unwrap());
static KEYWORD_DASH: Lazy<Regex> = Lazy::new(|| Regex::new(r"(?i)(?:^|-\s*)(?:OVA|OAD|OAV|Specials?|Movie|Film)\b").unwrap());
static BARE_NUM: Lazy<Regex> = Lazy::new(|| Regex::new(r"(?:^|\s)(?P<n>\d{1,4}(?:\.\d{1,3})?)(?:v\d+)?\.?(?:\s|$)").unwrap());

fn num_of(c: &regex::Captures) -> Option<f64> {
    c.name("n").and_then(|m| m.as_str().parse::<f64>().ok())
}

/// Where the episode marker ends: `S01E05`, ` - 022 `, `E01`, `Ep. 01`, `OVA 2`, `2x25`, `第02話`,
/// or a bare `01`. A marker that is this episode's number wins over a stronger-looking one that
/// isn't (`Show - 05 - 4x4 Race`); otherwise the strongest kind wins. A bare `2x2` that is part
/// of the series name (`2x2 Wings`) is not a marker.
fn episode_marker(s: &str, series: &str, number: f64) -> Option<usize> {
    let same = |c: &regex::Captures| num_of(c).is_some_and(|n| (n - number).abs() < 1e-6);
    let series_key = alnum_key(series);
    let in_series = |c: &regex::Captures| {
        let k = alnum_key(c.get(0).unwrap().as_str());
        !k.is_empty() && series_key.contains(&k)
    };
    let strong: [(&Regex, bool); 5] = [(&SXXEYY, false), (&S_SPECIAL, false), (&S_COMPACT, false), (&SEASON_X, true), (&KANJI, false)];
    let numbered: [&Regex; 2] = [&DASH_NUM, &PREFIXED];
    let caps = |re: &Regex, skip_series: bool| -> Vec<(usize, bool)> {
        re.captures_iter(s)
            .filter(|c| !(skip_series && in_series(c)))
            .map(|c| (c.get(0).unwrap().end(), same(&c)))
            .collect()
    };
    // this episode's number, strongest kind first
    for (re, skip) in strong {
        if let Some(&(end, _)) = caps(re, skip).iter().find(|m| m.1) {
            return Some(end);
        }
    }
    if let Some(c) = KANJI_BARE.captures_iter(s).find(|c| same(c)) {
        return Some(c.get(0).unwrap().end());
    }
    for re in numbered {
        if let Some(&(end, _)) = caps(re, false).iter().find(|m| m.1) {
            return Some(end);
        }
    }
    // otherwise the strongest marker there is (the last of the numbered kinds)
    for (re, skip) in strong {
        if let Some(&(end, _)) = caps(re, skip).first() {
            return Some(end);
        }
    }
    for re in numbered {
        if let Some(&(end, _)) = caps(re, false).last() {
            return Some(end);
        }
    }
    if let Some(m) = KEYWORD_NUM.find(s).or_else(|| KEYWORD_DASH.find(s)) {
        return Some(m.end());
    }
    if let Some(c) = GLUED.captures(s).filter(|c| same(c)) {
        return Some(c.get(0).unwrap().end());
    }
    // a bare number only when it is this episode's (a title may hold other numbers)
    BARE_NUM.captures_iter(s).find(|c| same(c)).map(|c| c.get(0).unwrap().end())
}

// -------------------------------------------------------------------------------- the rest --

/// The text after a marker, release tail cut, separators trimmed.
/// A trailing year stays: after the marker it belongs to the title (`Summer of 1999`).
fn rest_after(s: &str, end: usize) -> String {
    cut_tech_tail(&s[end..], false)
}

/// Everything from the first technical token on goes (`1080p BluRay 10-Bit x265-GROUP`), then,
/// with `drop_year`, a trailing year (`Vela Arc 2025`). A word that is also a tag (`Web`, `Raw`,
/// `Opus`) starts the tail only beside tags: before one (`WEB 1080p`, not `Web of Lies`), or
/// last when nothing comes before it or it is in capitals (`13 WEB`, `Title RAW`; not `Magnum
/// Opus`).
fn cut_tech_tail(s: &str, drop_year: bool) -> String {
    let toks: Vec<&str> = s.split_whitespace().collect();
    let mut out: Vec<&str> = Vec::new();
    for (i, &tok) in toks.iter().enumerate() {
        let tag = if is_ambiguous_tech(tok) {
            match toks.get(i + 1) {
                Some(n) => is_tech(n) || is_version(&n.to_ascii_lowercase()),
                // last: a tag when it is all that's left (`13 WEB`) or shouted (`Title RAW`)
                None => i == 0 || tok.chars().all(|c| !c.is_lowercase()),
            }
        } else {
            is_tech(tok)
        };
        if tag || is_version(&tok.to_ascii_lowercase()) {
            break;
        }
        // a tag glued on with a dot: `26.DVD`, `2025.1080p`
        if let Some(k) = tok.split('.').position(is_strict_tech).filter(|&k| k > 0) {
            let head = &tok[..tok.split('.').take(k).map(|p| p.len() + 1).sum::<usize>() - 1];
            out.push(head);
            break;
        }
        out.push(tok);
    }
    if drop_year && out.len() > 1 && out.last().is_some_and(|t| YEAR.is_match(t)) {
        out.pop();
    }
    out.join(" ")
}

/// `(終)`, `(END)` before a title: the last episode's mark, not part of its name.
static END_MARK: Lazy<Regex> = Lazy::new(|| Regex::new(r"(?i)^\s*[(（](?:終|完|end|fin|final)[)）]\s*").unwrap());
/// A leftover marker alone: `S1`, `ep 19`, `p3`.
static BARE_MARKER: Lazy<Regex> = Lazy::new(|| Regex::new(r"(?i)^(?:s|e|ep|p|pt|part)\.?\s*\d{1,3}$").unwrap());

const NOISE: &[&str] = &[
    "end", "final", "fin", "sp", "ova", "oad", "oav", "nc", "raw", "special", "specials", "extra", "extras", "movie", "film", "new",
];

/// The rest, trimmed, if it is a real title: some letters, not only noise words or the series.
fn meaningful(rest: &str, series: &str) -> Option<String> {
    let rest = rest.trim_start_matches(|c: char| c.is_whitespace() || c == ')');
    let rest = END_MARK.replace(rest, "");
    let mut t = keep_abbr_dot(&rest, rest.trim_matches(|c: char| c.is_whitespace() || "-–—_:;.,=|".contains(c)).trim());
    // a title wrapped whole in brackets or quotes: (Special), 「ユキ」
    for (a, b) in [('(', ')'), ('「', '」'), ('『', '』'), ('"', '"')] {
        if t.starts_with(a) && t.ends_with(b) && t.chars().count() > 2 && t[a.len_utf8()..t.len() - b.len_utf8()].find([a, b]).is_none() {
            t = t[a.len_utf8()..t.len() - b.len_utf8()].trim().to_string();
        }
    }
    let mut t = SPACES.replace_all(&t, " ").into_owned();
    if t.matches('~').count() % 2 == 1 {
        // an unbalanced wave dash: "Something We Must Protect ~"
        t = t.trim_matches(|c: char| c == '~' || c.is_whitespace()).to_string();
    }
    if !t.chars().any(|c| c.is_alphabetic()) || BARE_MARKER.is_match(&t) {
        return None;
    }
    let words: Vec<String> = t.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).map(|w| w.to_lowercase()).collect();
    if words.iter().all(|w| NOISE.contains(&w.as_str()) || w.chars().all(|c| c.is_ascii_digit()) || is_version(w)) {
        return None;
    }
    if alnum_key(&t) == alnum_key(series) {
        return None;
    }
    Some(t)
}

fn is_version(w: &str) -> bool {
    w.len() >= 2 && w.starts_with('v') && w[1..].chars().all(|c| c.is_ascii_digit())
}

fn alnum_key(s: &str) -> String {
    s.chars().filter(|c| c.is_alphanumeric()).flat_map(|c| c.to_lowercase()).collect()
}

/// `s` without a leading copy of the series name (compared on letters and digits only).
fn strip_series_prefix<'a>(s: &'a str, series: &str) -> &'a str {
    let key: Vec<char> = series.chars().filter(|c| c.is_alphanumeric()).flat_map(|c| c.to_lowercase()).collect();
    if key.is_empty() {
        return s;
    }
    // a shorter form of the series before " - ": "Crown Gambit - Turn 19.02" under
    // "Crown Gambit Aldric of the Uprising"
    if let Some(i) = s.find(" - ") {
        let head = alnum_key(&s[..i]);
        if head.chars().count() >= 4 && key.iter().collect::<String>().starts_with(&head) {
            return &s[i + 3..];
        }
    }
    let mut k = 0;
    for (i, c) in s.char_indices() {
        if !c.is_alphanumeric() {
            continue;
        }
        let lower: Vec<char> = c.to_lowercase().collect();
        for l in lower {
            if k < key.len() && key[k] == l {
                k += 1;
            } else {
                return s;
            }
        }
        if k == key.len() {
            let after = i + c.len_utf8();
            // only on a word boundary: "Seiryuu" must not eat into "SeiryuuRevive"
            return match s[after..].chars().next() {
                Some(n) if n.is_alphabetic() => s,
                _ => s[after..].trim_start_matches(|c: char| !c.is_alphanumeric() && !"(「『\"'".contains(c)),
            };
        }
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    /// (file name, series, season, number, kind, expected display title)
    const CASES: &[(&str, &str, i64, f64, Option<&str>, &str)] = &[
        // the series and number the file name repeats go
        ("Duskreach - 022 - The Man Who Hates Lamplighter.mkv", "Duskreach", 1, 22.0, None, "The Man Who Hates Lamplighter"),
        ("Duskreach - 001 - The Day I Became A Lamplighter.mkv", "Duskreach", 1, 1.0, None, "The Day I Became A Lamplighter"),
        ("Oh! My Muse - S01E01 - Oh! Are You A Muse.mkv", "Oh! My Muse!", 1, 1.0, None, "Oh! Are You A Muse"),
        ("Rocket Swing - S00E04 - Rex's Summer Vacation.mkv", "Rocket Swing", 0, 4.0, None, "Rex's Summer Vacation"),
        ("[Group] Mistblade - 01 - Silver Edge.mkv", "Mistblade", 1, 1.0, None, "Silver Edge"),
        ("[Studio Lune] Iron Vanguard The Pilot From Neptune - 000 - Prologue.mkv", "Iron Vanguard - The Pilot from Neptune", 1, 0.0, None, "Prologue"),
        ("[Studio Lune] Dustrider - 001 - The $$40,000,000,000 Outlaw.mkv", "Dustrider", 1, 1.0, None, "The $$40,000,000,000 Outlaw"),
        ("[Studio Lune] Spirit Lancer - 002 -  Am the Hero! The Big Girl Is Turning Up Here.mkv", "Spirit Lancer", 1, 2.0, None, "Am the Hero! The Big Girl Is Turning Up Here"),
        ("Hexblade - 01 - The Beginning [1080p] [DUAL-AUDIO] [x265] [10bit].mkv", "Hexblade", 1, 1.0, None, "The Beginning"),
        ("[Kaito808] Seeker X Seeker 1999 -01- A Girl Leaving Home for the Road × Following the Call of the Sea.mkv", "Seeker X Seeker 1999", 1, 1.0, None, "A Girl Leaving Home for the Road × Following the Call of the Sea"),
        ("Hollowmark ULTIMATE - Ep. 01 - Hollowmark I, with Commentary (1080p BluRay - TRI Audio).mkv", "HOLLOWMARK ULTIMATE", 1, 1.0, None, "Hollowmark I, with Commentary"),
        ("Seiryuu 01 - To The Far Shore.mkv", "Seiryuu", 1, 1.0, None, "To The Far Shore"),
        ("09 - Fura Fura (Wobbling).mkv", "Hakkenroku", 1, 9.0, None, "Fura Fura (Wobbling)"),
        ("02. The Storm Unleashed ~foxes~.mkv", "Seiryuu", 1, 2.0, None, "The Storm Unleashed ~foxes~"),
        ("25. Something We Must Guard ~.mkv", "Seiryuu", 1, 25.0, None, "Something We Must Guard"),
        ("[Lost-Horizon]_Hoshikage_Iron_Destiny_Special_Ep06_Subbed_(38CCEED2).mkv", "Hoshikage", 0, 6.0, None, "Special 6"),
        ("Rocket Swing - S01E12 - Saturn Blues (Part 1).mkv", "Rocket Swing", 1, 12.0, None, "Saturn Blues (Part 1)"),
        ("[Rin] Sora ni Tobu yo! - NCED 01 - Kaede [Dual Audio] [BDRip] [1080p].mkv", "Sora ni Tobu yo!", 0, 1.0, Some("oped"), "Kaede"),
        ("Duskreach - The Movie 1 - Echoes Of Nobody.mkv", "Duskreach", 0, 1.0, None, "Echoes Of Nobody"),
        ("[Group] Crown Gambit - Turn 19.02.mkv", "Crown Gambit Aldric of the Uprising", 0, 3.0, None, "Turn 19.02"),
        ("11 -My first summer festival [OVA].mkv", "Kataomoi Days", 0, 11.0, None, "My first summer festival"),
        ("The Sovereign In Shadow - S00E30 - Sov-Shade! 2Nd Operation 12 The Seven Veils Will Not Be Shaken No Matter What!.mkv", "The Sovereign in Shadow", 0, 30.0, None, "Sov-Shade! 2Nd Operation 12 The Seven Veils Will Not Be Shaken No Matter What!"),
        // SxxEyy with the title glued on
        ("S01E01-N1NE [19CA6ABF].mkv", "Kagemono Drive", 1, 1.0, None, "N1NE"),
        ("S01E01- To You, in 3000 Years [14197707].mkv", "Siege on Colossi", 1, 1.0, None, "To You, in 3000 Years"),
        ("S01E01-What is good Whatever grows from courage. [DACE34B8].mkv", "Hallway of the Gifted", 1, 1.0, None, "What is good Whatever grows from courage"),
        ("S01E01-Fallen... Knight [E521E5A8].mkv", "Tsuyoku New Legend", 1, 1.0, None, "Fallen... Knight"),
        ("S01OVA-The Other [918CA797].mkv", "Brother", 1, 13.0, None, "The Other"),
        ("S01SP06-Picture Drama 6 [838E4243].mkv", "Oreshiru", 0, 6.0, None, "Picture Drama 6"),
        ("[Prm] S01E01 - Archivist and Fourth Selection.mkv", "Septet Nine", 1, 1.0, None, "Archivist and Fourth Selection"),
        ("[Kumo1] Hard Steel Panic! - S02E12 - 5th Period Hot Zone [BD][720p][AV1][OPUS][Multi Audio].mkv", "Hard Steel Panic!", 2, 12.0, None, "5th Period Hot Zone"),
        ("[Kumo1] Duchess Detective - S01E01 - case13 Tangled Liar [BD][1080p][AV1][OPUS][Dual Audio].mkv", "Duchess Detective", 1, 1.0, None, "case13 Tangled Liar"),
        ("Dusk Fighters - Shadowwalkers' Revenge - S01E04 - For Whom They Battle Bluray-1080p.mkv", "Dusk Fighters", 1, 4.0, None, "For Whom They Battle"),
        // dots and underscores as spaces, release tails
        ("Kokoro.Danchi.Neighbors.Apartment.Complex.S01E02.Tanabe.the.Rumor.Spreader.mkv", "Kokoro Danchi Neighbors Apartment Complex", 1, 2.0, None, "Tanabe the Rumor Spreader"),
        ("Lost.in.Chasm.Movie.03-Dawn.of.the.Deep.Heart.1080p.Dual-Audio.BDRip.10.bits.DD.x265-AURORA.mkv", "Lost in Chasm", 0, 3.0, None, "Dawn of the Deep Heart"),
        ("[kumo77].Seraphion.2.22.You.Can.(Not).Proceed[BD.1080p.Dual.Audio.x265.HEVC.10bit].mkv", "Seraphion 2.22 You Can (Not) Proceed", 1, 1.0, None, "Episode 1"),
        ("[kumo77].Seraphion.2.22.You.Can.(Not).Proceed[BD.1080p.Dual.Audio.x265.HEVC.10bit].mkv", "Seraphion", 1, 1.0, None, "2.22 You Can (Not) Proceed"),
        ("[Kumo-Subs]_Gensouden_Seiryuu_Ova2_-_Yume_No_Kakera_[DVD][08BD37D0].avi", "Seiryuu", 0, 2.0, None, "Yume No Kakera"),
        // only the series and the number: the fallback
        ("[Group] Aoba ga Strike! - 01.mkv", "Aoba ga Strike!", 1, 1.0, None, "Episode 1"),
        ("[Group] 42 - S01E11.mkv", "42", 1, 11.0, None, "Episode 11"),
        ("[Group] 42 - Forty Two (2021) - SP03.mkv", "42", 0, 3.0, None, "Special 3"),
        ("[Lumen] Boku no Yuusha Gakuen - 164v2 (1080p) [C3F1B1F5].mkv", "Boku no Yuusha Gakuen", 1, 164.0, None, "Episode 164"),
        ("[Kumo2] Valor 10 - 12 END (BD 1920x1080 x.264 2Audio).mkv", "Valor 10", 1, 12.0, None, "Episode 12"),
        ("[Kumo2] Valor 10 - 10 (BD 1920x1080 x.264 2Audio).mkv", "Valor 10", 1, 10.0, None, "Episode 10"),
        ("[Kiwi]Lemonade_-_01_(Dual Audio_10bit_BD1080p_x265).mkv", "Lemonade", 1, 1.0, None, "Episode 1"),
        ("[QB]K.Silver-man_-_001_(Dual Audio_10bit_DVD480p_x265).mkv", "K.Silver-man", 1, 1.0, None, "Episode 1"),
        ("[Kumo-Subs] Doom Ledger - E01 [1080p][x265][10-bit][Dual-Audio].mkv", "Doom Ledger", 1, 1.0, None, "Episode 1"),
        ("Hanazono_Gakuen_01[V2].DVD(H264.AAC)[QRA][99DF4C17].mkv", "Hanazono Gakuen", 1, 1.0, None, "Episode 1"),
        ("Hanazono_Gakuen_26.DVD(H264.AAC)[QRA][8A07F783].mkv", "Hanazono Gakuen", 1, 34.0, None, "Episode 34"),
        ("[KIWI]_Hoshikage_01_[h.264]_[BF194FD1].mkv", "Hoshikage", 1, 1.0, None, "Episode 1"),
        ("Im.Now.Your.Cousin.S01E01.1080p.BluRay.10-Bit.FLAC2.0.x265-KIRAMEKI.mkv", "Im Now Your Cousin", 1, 1.0, None, "Episode 1"),
        ("My.Inner.Voices.Are.Totally.Interrupting.With.My.Club.Romantic.Comedy.S01E10.v2.1080p.BluRay.10-Bit.FLAC2.0.x265-KIRAMEKI.mkv", "My Inner Voices", 1, 10.0, None, "Episode 10"),
        ("Eight Grave Vices S01E08 BDRip Dual Audio AVC 1080p 8-Bit -QX-.mkv", "Eight Grave Vices", 1, 8.0, None, "Episode 8"),
        ("[Aurora] Pixie Lane - 100 Moons Quest - 05.mkv", "Pixie Lane - 100 Moons Quest", 1, 5.0, None, "Episode 5"),
        ("[Aurora] Pixie Lane - 100 Moons Quest - 13.5.mkv", "Pixie Lane - 100 Moons Quest", 1, 13.5, None, "Episode 13.5"),
        ("Palm of the South Wind Recut 001 (720x524) [1].mkv", "Palm of the South Wind", 1, 1.0, None, "Episode 1"),
        ("[Yume] Yume Sauna Paradise - 12 END (AT-X 1080p x264 AAC) (Uncensored).mkv", "Yume Sauna Paradise", 1, 12.0, None, "Episode 12"),
        ("[LunePlus+] Hetoheto Sensei - S01E07 (ADN WEB-DL 1080p AVC AAC) (Uncensored) [4A1923B4].mkv", "Hetoheto Sensei", 1, 7.0, None, "Episode 7"),
        ("[Koyuki]_Cassandra_Hearts_-_25[1280x720][E058ED2D].mkv", "Cassandra Hearts", 1, 25.0, None, "Episode 25"),
        ("[KAL]_Osaka_Private_Patrol_-_02v2_[37B88CD4].mkv", "Osaka Private Patrol", 1, 2.0, None, "Episode 2"),
        ("[LuneClipse]_Robowres_Jiro_Ep_1v2_[BF920E92].mkv", "Robowres Jiro", 1, 1.0, None, "Episode 1"),
        ("Oddity+ Episode 9.mkv", "Oddity+", 1, 9.0, None, "Episode 9"),
        ("Iron Vanguard Ash-Forged Orphans 2x25.mkv", "Iron Vanguard Ash-Forged Orphans", 2, 25.0, None, "Episode 25"),
        ("kimiboku01.avi", "Kimiboku", 1, 1.0, None, "Episode 1"),
        ("[Lunar Judge] Septet Nine Kuuchuu Shoko to Akane no Maou - 00 - [1080p x264 - AAC].mkv", "Septet Nine", 0, 0.0, None, "Kuuchuu Shoko to Akane no Maou"),
        ("[C-Clef] Toshokan Iintachi S1 - 15 (OVA) [0252F537].mkv", "Toshokan Iintachi", 1, 15.0, None, "Episode 15"),
        ("S01E26.5-SP.mkv", "MI-RA", 1, 26.5, None, "Episode 26.5"),
        ("[Prm] Underking - S01E01v2 [1080p].mkv", "Underking", 1, 1.0, None, "Episode 1"),
        // specials, movies, OVAs
        ("[Group] Celestia Movie 01 - Ichigeki Gyakuten-hen.mkv", "Celestia", 0, 1.0, None, "Ichigeki Gyakuten-hen"),
        ("[Studio Lune] Pixie Lane - Movie 02 - The Ashen Priestess.mkv", "Pixie Lane", 10, 2.0, None, "The Ashen Priestess"),
        ("[Group] Crown Gambit OVA03 - Elise in Wonderland.mkv", "Crown Gambit Aldric of the Uprising", 5, 8.0, None, "Elise in Wonderland"),
        ("[Group] Moonschool of the Lost - OAV - Strollers of the Lost.mkv", "Moonschool of the Lost", 1, 13.0, None, "Strollers of the Lost"),
        ("Chrono;gate - Movie - Tooi Kioku No Deja Vu.mkv", "Chrono;Gate", 0, 1.0, None, "Tooi Kioku No Deja Vu"),
        ("[Group] Honmushi no Shusse - OVA.mkv", "Rise of a Scroll Keeper", 0, 5.0, None, "Special 5"),
        ("Cook Off! S01 - OVA1.mkv", "Cook Off! Ryouri no Tatsujin", 0, 1.0, None, "Special 1"),
        ("[Group] Muyou Kenja - OVA 01.mkv", "Muyou Kenja", 0, 1.0, None, "Special 1"),
        ("[Group] Juhou Sensen - S01SP1.mkv", "Juhou Sensen", 1, 25.0, None, "Episode 25"),
        ("[Group] Hagure Mahou no Gakushi - S01S06.mkv", "Hagure Mahou no Gakushi", 0, 8.0, None, "Special 8"),
        ("[Aurora] Hinata-sama wa Kataritai - First Date wa Owaranai (Movie) [1080p] [HEVC WEBRip].mkv", "Hinata-sama wa Kataritai", 1, 1.0, None, "First Date wa Owaranai (Movie)"),
        ("Hacksaw.Man.The.Movie.Vela.Arc.2025.1080p.AMZN.WEB-DL.DUAL.DDP5.1.H.265.MSubs-ReelHub.mkv", "Hacksaw Man", 1, 13.0, None, "The Movie Vela Arc"),
        ("[Rin] Sora ni Tobu yo! Sora ni Oide - Mika Special [Dual Audio] [BDRip] [1080p].mkv", "Sora ni Tobu yo!", 0, 20.0, None, "Sora ni Oide - Mika Special"),
        ("Rampage Silver Age Arc I.mkv", "Rampage Series", 1, 1.0, None, "Rampage Silver Age Arc I"),
        ("[LuneEncodes] Rosaletta - Crimson Fate [BD 1080p 10bit][x265 HEVC][Dual-Audio 5.1].mkv", "rosaltta", 1, 1.0, None, "Rosaletta - Crimson Fate"),
        ("[kumo77] Seraphion 1.11 You Are (Not) Lost (2007) [BD.1080p.Dual.Audio.x265.HEVC.10bit].mkv", "Seraphion 1.11 You Are (Not) Lost", 1, 1.0, None, "Episode 1"),
        ("A Sparrow (1998) (BDRip 1440x1076p x265 HEVC FLACx2 2.0x2)(Dual Audio)[sxlune].mkv", "A Sparrow", 1, 1.0, None, "Episode 1"),
        ("Silvan Song OVA.mkv", "Silvan Song", 1, 14.0, None, "Episode 14"),
        ("[Group] Seeker X Seeker - Movie 1 - Crimson Mirage.mkv", "Seeker x Seeker 2011", 0, 1.0, None, "Crimson Mirage"),
        ("[ZenBlade] Vanguard NOVA Destiny HD Remaster - 50 - The Final Choice [BD 1080p x265 10-bit Opus][57A7F521].mkv", "Vanguard NOVA Destiny", 1, 50.0, None, "The Final Choice"),
        // Japanese numbering
        ("[ルナ BD] 桃のしずく 第02話「ユキ」(1920x1080 HEVC 10bit FLAC softSub(PGS(chi+eng)) chap).mkv", "桃のしずく", 1, 2.0, None, "ユキ"),
        // OP / ED
        ("[LuneAV1] Aoba ga Strike! - NCOP2 [3918CCA9].mkv", "Aoba ga Strike!", 0, 4.0, Some("oped"), "Opening 2"),
        ("[Group] Nadeshi - NCED01.mkv", "Nadia Sometimes Hides Her Feelings in French", 0, 1.0, Some("oped"), "Ending 1"),
        ("[Group] Celestia - S01 NCOP 02.mkv", "Celestia", 0, 3.0, Some("oped"), "Opening 2"),
        ("[Group] Bakuchi - S01 NCED.mkv", "Bakuchi", 0, 1.0, Some("oped"), "Ending"),
        ("OP.mkv", "Fukou No Guild", 0, 3.0, Some("oped"), "Opening"),
        ("OP 02v2.mkv", "Jiji's Peculiar Voyage", 0, 29.0, Some("oped"), "Opening 2"),
        ("[Group] Ginpachi - NCOP 17f.mkv", "Ginpachi", 0, 61.0, None, "Opening 17"),
        ("[Group] Doruyase - NCOP01l.mkv", "Dwarf-san wa Yaserarenai", 0, 41.0, None, "Opening 1"),
        ("[QB]K.Silver-man_-_NCOP04_(10bit_DVD480p_x265).mkv", "K.Silver-man", 0, 12.0, Some("oped"), "Opening 4"),
        ("[Studio Lune] Red Harbor ED 01  - Don't Look Back.mkv", "Red Harbor", 0, 1.0, None, "Don't Look Back"),
        ("[Studio Lune] Red Harbor OP 01 - Blue Fraction.mkv", "Red Harbor", 0, 2.0, None, "Blue Fraction"),
        ("[tiny] Onee-chan wa Oshimai! - NCOP - Tei Tei Den Meltdown (BD 1080p HEVC Opus) [80AFBF9C].mkv", "Oneemai", 0, 1.0, Some("oped"), "Tei Tei Den Meltdown"),
        ("[Group] Walter Broil = NCOP01 Un-Censored.mkv", "Walter Broil", 0, 1.0, Some("oped"), "Opening 1"),
        ("[Group] How Not To Summon A Dragon King - Clean Opening.mkv", "How Not To Summon a Dragon King", 0, 2.0, Some("oped"), "Opening"),
        ("My Cousin, My Painter OP (BDRip 1920x1080 HEVC FLAC Rus + Jap + Eng).mkv", "My Cousin, My Painter", 0, 1.0, Some("oped"), "Opening"),
        // found in the full library scan (2026-11-24)
        ("[Studio Lune] Yuurei Ouji to Shiro Maid - S02E07 [1080p][HEVC 10bit x265][AAC][Multi Sub][Kumo-Subs] Yuurei Ouji to Shiro Maid 2nd Season - 07 [1080p][Multiple Subtitle][36C99B90]_new (1).mkv", "The Baron of Ghosts and his maid", 2, 7.0, None, "Episode 7"),
        ("kimiboku01.avi", "Saigo-Heiki Kimiboku", 1, 1.0, None, "Episode 1"),
        ("[Rim] Hen na Kao Shi Nagara Omiyage Misete Moraitai S0201.mkv", "I Want You To Show Me Your Souvenirs With a Funny Face", 2, 1.0, None, "Episode 1"),
        ("[Kiwi]Aoi_no_Hibi_-_S1_(Dual Audio_10bit_DVD480p_x265).mkv", "Aoi no Hibi", 1, 14.0, None, "Episode 14"),
        ("[ルナ BD] 桃のしずく 第12話(終)「ハナビ」(1920x1080 HEVC 10bit FLAC softSub(PGS(chi+eng)) chap).mkv", "桃のしずく", 1, 12.0, None, "ハナビ"),
        ("[Group] Kiseki no Katana - NCED 02 (ep 19).mkv", "Kiseki no Katana", 0, 2.0, Some("oped"), "Ending 2"),
        ("40 [A] - Absolutely (Kira Kira).mkv", "Kazemaru Shippu", 0, 47.0, None, "Absolutely (Kira Kira)"),
        ("[Mishiko] Kimiboku - He~The Final Weapon Trailer v2.avi (18.1MB) 90D910B4.avi", "Kimiboku", 0, 3.0, None, "He~The Final Weapon Trailer"),
        ("[Studio Lune] Dustrider - 007 - K.L.M..mkv", "Dustrider", 1, 7.0, None, "K.L.M."),
        ("[Studio Lune] Dustrider - 001 - R.W. [Creditless Opening].mkv", "Dustrider", 0, 1.0, None, "R.W."),
        ("[Studio Lune] The Last - Kazemaru The Movie 07 (2014).mkv", "Kazemaru Shippu", 7, 7.0, None, "The Last"),
        ("[GentleSubs] Bunshi Lost Cats - Dead Pear - 00 [1080p].mkv", "Bunshi lost cats", 1, 0.0, None, "Dead Pear"),
        ("[Lunar Judge] Septet Nine Kuuchuu Shoko to Akane no Maou - 00 - [1080p x264 - AAC].mkv", "Septet Nine - Endless Archive & Alchemy Girl", 1, 0.0, None, "Kuuchuu Shoko to Akane no Maou"),
        ("Shinkou no Kyoheki - The Final Season Part 3.mkv", "Siege on Colossi", 0, 3.0, None, "The Final Season Part 3"),
        ("[Group] Kaichuu Shotou - Movie.mkv", "The Isle of Giant Crabs", 1, 1.0, None, "Movie"),
        ("[Group] Kaichuu Shotou - OVA.mkv", "The Isle of Giant Crabs", 1, 2.0, None, "Episode 2"),
        ("Bubble Warriors - Offical Trailer 1.mkv", "Bubble Warriors", 2, 1.0, None, "Offical Trailer 1"),
        ("[QB]Shinjin Yuusha no Keiyaku Farewells_-_OVA_(Dual Audio_10bit_BD1080p_x265).mkv", "Shinjin Yuusha no Keiyaku", 0, 1.0, None, "Farewells"),
        ("[QB]Garasu no Meikyuu Kaprisu no Mayu 0_-_OVA_(10bit_BD1080p_x265).mkv", "Garasu", 4, 0.0, None, "Garasu no Meikyuu Kaprisu no Mayu 0"),
        // arc names before an ordinary number stay out, and markers never become names
        ("[Kumo_Otaku-Shiitake]_Hoshikage_Xtra_Xcursion_OVA_-_01_[BD][1280x720_H264-Flac][057C779B].mkv", "Hoshikage", 0, 1.0, None, "Special 1"),
        ("[LNE_kun] Youkai Musume no Iru Seikatsu OVA 1 [BDRip 1920x1080 x264 FLAC Dual Audio] [698B2438].mkv", "Youkai Musume OVA", 0, 1.0, None, "Special 1"),
        ("[Group] So Bright-Ru Twilight OAD - 01.mkv", "So Bright-Ru", 1, 1.0, None, "Episode 1"),
        ("[Group] Kaibutsuu 8 Gou - S02E00v2.mkv", "Kaibutsu 8", 2, 0.0, None, "Episode 0"),
        ("[Group] Glyndoria - S02E00.mkv", "Glyndoria", 2, 0.0, None, "Episode 0"),
        ("Chrono;Gate 0 1x24 Special.mkv", "Chrono;Gate", 1, 0.0, None, "Episode 0"),
        ("[Group] Kiseki no Katana - Yoru Kisha-hen - 01.mkv", "Kiseki no Katana", 1, 1.0, None, "Episode 1"),
        ("[Aurora] Duskreach- Hoshizora-hen - 01.mkv", "Duskreach Thousand Night War", 1, 1.0, None, "Episode 1"),
        // ranges
        ("[Group] Show - 21-22.mkv", "Show", 1, 21.0, None, "Episodes 21–22"),
        // NxN in the series name or the title, words that are also tags, a year or decimals
        // after the marker, a bare 話 count
        ("[G] 2x2 Wings - 01 - The Sacred Key.mkv", "2x2 Wings", 1, 1.0, None, "The Sacred Key"),
        ("Show - 05 - 4x4 Race.mkv", "Show", 1, 5.0, None, "4x4 Race"),
        ("Show - 03 - Web of Lies.mkv", "Show", 1, 3.0, None, "Web of Lies"),
        ("Show - 07 - Raw Power.mkv", "Show", 1, 7.0, None, "Raw Power"),
        ("Show - 12 - Magnum Opus.mkv", "Show", 1, 12.0, None, "Magnum Opus"),
        ("Show - 02 - The Spider-Web.mkv", "Show", 1, 2.0, None, "The Spider-Web"),
        ("Show - 04 - Summer of 1999.mkv", "Show", 1, 4.0, None, "Summer of 1999"),
        ("Show - 04 - Tokyo 2020.mkv", "Show", 1, 4.0, None, "Tokyo 2020"),
        ("Show - 12.25 - Title.mkv", "Show", 1, 12.25, None, "Title"),
        ("桃のしずく02話.mkv", "桃のしずく", 1, 2.0, None, "Episode 2"),
        // ...while the same words still go as tags beside other tags
        ("Show - 03 - Web of Lies WEB 1080p.mkv", "Show", 1, 3.0, None, "Web of Lies"),
        ("Show - 03 RAW 720p.mkv", "Show", 1, 3.0, None, "Episode 3"),
        ("Show - 03 (WEB).mkv", "Show", 1, 3.0, None, "Episode 3"),
        ("Show - 03 - Title WEB-DL.mkv", "Show", 1, 3.0, None, "Title"),
        ("Tsukimomo - 13 WEB.mkv", "Tsukimomo", 0, 14.0, None, "Special 14"),
        ("Show - 03 - Title RAW.mkv", "Show", 1, 3.0, None, "Title"),
    ];

    #[test]
    fn real_world_file_names() {
        let mut bad = Vec::new();
        for &(file, series, season, number, kind, want) in CASES {
            let end = if file.contains("21-22") { Some(22.0) } else { None };
            let got = display_title(file, series, season, number, end, kind);
            if got != want {
                bad.push(format!("{file}\n    got  {got:?}\n    want {want:?}"));
            }
        }
        assert!(bad.is_empty(), "{} of {} wrong:\n{}", bad.len(), CASES.len(), bad.join("\n"));
    }

    #[test]
    fn clean_title_says_when_there_is_none() {
        assert_eq!(clean_title("[Group] Aoba ga Strike! - 01.mkv", "Aoba ga Strike!", 1.0, None), None);
        assert_eq!(clean_title("Duskreach - 022 - The Man Who Hates Lamplighter.mkv", "Duskreach", 22.0, None).as_deref(), Some("The Man Who Hates Lamplighter"));
        assert_eq!(clean_title("", "X", 1.0, None), None);
        assert_eq!(clean_title("[Group] [1080p].mkv", "X", 1.0, None), None);
    }

    #[test]
    fn online_titles_replace_only_the_fallback() {
        let online = Some("The Devil of the Danube");
        // the file name has no title: the online one shows
        assert_eq!(display_title_or("[Group] Shoujo Senshi - S01E01.mkv", "Saga of Mira the Fierce", 1, 1.0, None, None, online), "The Devil of the Danube");
        // the file name's own title wins
        assert_eq!(
            display_title_or("Duskreach - 022 - The Man Who Hates Lamplighter.mkv", "Duskreach", 1, 22.0, None, None, Some("Wrong")),
            "The Man Who Hates Lamplighter"
        );
        // OP/ED never take one, blank ones are ignored, no online title is the plain fallback
        assert_eq!(display_title_or("[Group] Bakuchi - S01 NCED.mkv", "Bakuchi", 0, 1.0, None, Some("oped"), online), "Ending");
        assert_eq!(display_title_or("[Grp] X - 02.mkv", "X", 0, 2.0, None, Some("oped"), online), "Opening / Ending");
        assert_eq!(display_title_or("[Group] Aoba ga Strike! - 01.mkv", "Aoba ga Strike!", 1, 1.0, None, None, Some("  ")), "Episode 1");
        assert_eq!(display_title_or("[Group] Aoba ga Strike! - 01.mkv", "Aoba ga Strike!", 1, 1.0, None, None, None), "Episode 1");
    }

    #[test]
    fn fallbacks() {
        assert_eq!(fallback_title(1, 12.0, None, None), "Episode 12");
        assert_eq!(fallback_title(0, 3.0, None, None), "Special 3");
        assert_eq!(fallback_title(1, 13.5, None, None), "Episode 13.5");
        assert_eq!(fallback_title(1, 21.0, Some(22.0), None), "Episodes 21–22");
        assert_eq!(fallback_title(0, 2.0, None, Some("oped")), "Opening / Ending");
    }

    #[test]
    fn tech_tokens() {
        for t in ["1080p", "BD1080p", "x265", "x.264", "HEVC", "10bit", "10-Bit", "Dual-Audio", "WEB-DL", "BluRay", "FLAC2.0", "AAC2.0", "5CFD71D1", "x265-KIRAMEKI", "Bluray-1080p", "AT-X", "Un-Censored"] {
            assert!(is_tech(t), "{t} is a tag");
        }
        for t in ["Not", "Lamplighter", "Special", "Accepted", "Movie", "Arc", "2000", "deadbeef"] {
            assert!(!is_tech(t), "{t} is a word");
        }
    }
}
