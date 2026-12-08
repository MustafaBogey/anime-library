//! Episode titles for display: a release file name made readable.
//!
//! `Brindlewick - 031 - Soup Day.mkv` becomes `Soup Day`:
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
        .or_else(|| online.filter(|t| kind != Some("oped") && !t.trim().is_empty()).map(|t| drop_own_number(t.trim(), number)))
        .unwrap_or_else(|| fallback_title(season, number, end, kind))
}

/// `Turn 12 - Love Letters`, `Stage 12 - …`, `Episode 12 - …`, `Ep 12 - …`, `#12 - …` on episode
/// 12: the number the title repeats goes. Another number stays (`Turn 3 - …` on episode 7 is
/// the title), and so does a title that is nothing else.
static OWN_NUMBER: Lazy<Regex> = Lazy::new(|| Regex::new(r"(?i)^(?:turn|stage|episode|ep\.?|#)\s*(?P<n>\d{1,4})\s*[-–—]\s*").unwrap());

fn drop_own_number(title: &str, number: f64) -> String {
    match OWN_NUMBER.captures(title) {
        Some(c) if num_of(&c).is_some_and(|n| (n - number).abs() < 1e-6) => {
            let rest = title[c.get(0).unwrap().end()..].trim();
            if rest.chars().any(|ch| ch.is_alphabetic()) { rest.to_string() } else { title.to_string() }
        }
        _ => title.to_string(),
    }
}

/// What a title falls back to: `Episode 12`, `Episodes 17–18`, `Special 3`, `Opening / Ending`.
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
    title_of(file_name, series, number, kind).map(|t| drop_own_number(&t, number))
}

fn title_of(file_name: &str, series: &str, number: f64, kind: Option<&str>) -> Option<String> {
    let s = normalize(file_name);
    if s.is_empty() {
        return None;
    }
    let oped = kind == Some("oped");
    // OP/ED first: "NCOP 03", "ED 01 - Song", "OP 03v2", a lone "OP"
    if let Some((label, end)) = op_ed_marker(&s, oped) {
        return meaningful(&rest_after(&s, end), series).or(Some(label));
    }
    if let Some(mut end) = episode_marker(&s, series, number) {
        // a release that repeats its whole name after the marker:
        // `Show - S02E05 [tags] Show 2nd Season - 05 [tags]`
        while let Some(e) = repeat_marker(&s[end..], number) {
            end += e;
        }
        let rest = rest_after(&s, end);
        let rest = if VERSIONED_END.is_match(&s[..end]) { drop_lead_ova(&rest) } else { rest };
        return meaningful(&rest, series).or_else(|| name_before(&s, end, series, number));
    }
    // no marker: what's left once the series name and release tail go (a movie's subtitle,
    // where a trailing year is the release's: `Lost at the Fair 2030`), and a leading track number
    // (`33 - Paper Moon`, `11 -Kite Day`, `15v2 OVA Lantern Night`)
    let body = strip_series_prefix(&s, series);
    let body = &body[lead_number_end(body)..];
    meaningful(&cut_tech_tail(body, true), series)
}

static LEAD_NUM: Lazy<Regex> = Lazy::new(|| Regex::new(r"^\d{1,4}\s*-\s+").unwrap());
/// A leading number glued to its title by a dash (`11 -Kite Day`), or with a version and an OVA
/// word (`15v2 OVA Lantern Night`): the release's numbering, not the title.
static LEAD_NUM_GLUED: Lazy<Regex> = Lazy::new(|| Regex::new(r"^\d{1,4}\s*-\p{L}").unwrap());
static LEAD_NUM_OVA: Lazy<Regex> = Lazy::new(|| Regex::new(r"(?i)^\d{1,4}(?:v\d+)?\s+(?:OVA|OAD|OAV)\b[\s-]*").unwrap());

/// Where the title starts after a leading track number (0 when there is none).
fn lead_number_end(body: &str) -> usize {
    if let Some(m) = LEAD_NUM.find(body).or_else(|| LEAD_NUM_OVA.find(body)) {
        return m.end();
    }
    // the dash, then the letter it touches
    LEAD_NUM_GLUED.find(body).map(|m| m.end() - m.as_str().chars().next_back().map_or(0, char::len_utf8)).unwrap_or(0)
}

/// A marker that is a number with a version (`15v2`): an OVA word after it is the release's.
static VERSIONED_END: Lazy<Regex> = Lazy::new(|| Regex::new(r"(?:^|\s)\d{1,4}v\d+\s*$").unwrap());
/// An OVA word left at the front of a title (`OVA Lantern Night` after `15v2`); alone it stays,
/// for [`meaningful`] to call noise. `OAD - Title` after `S00E23` keeps its word.
static LEAD_OVA: Lazy<Regex> = Lazy::new(|| Regex::new(r"(?i)^[\s-]*(?:OVA|OAD|OAV)\b[\s-]+").unwrap());

fn drop_lead_ova(rest: &str) -> String {
    match LEAD_OVA.find(rest) {
        Some(m) if rest[m.end()..].chars().any(|c| c.is_alphabetic()) => rest[m.end()..].to_string(),
        _ => rest.to_string(),
    }
}

/// The end of a second marker for the same number in `rest`, if the name repeats after one.
fn repeat_marker(rest: &str, number: f64) -> Option<usize> {
    [&*SXXEYY, &*DASH_NUM, &*PREFIXED].iter().find_map(|re| {
        re.captures_iter(rest).filter(|c| num_of(c).is_some_and(|n| (n - number).abs() < 1e-6)).last().map(|c| c.get(0).unwrap().end())
    })
}

static MOVIE_TAIL: Lazy<Regex> = Lazy::new(|| Regex::new(r"(?i)\s*-?\s*\b(?:the\s+)?(?:movie|film)\b.*$").unwrap());
static OVA_TAIL: Lazy<Regex> = Lazy::new(|| Regex::new(r"(?i)\s*-?\s*\b(?:ova|oad|oav)$").unwrap());
/// Season markers that must never become a name: `S03E00v2`, `2x31`.
static MARKERISH: Lazy<Regex> = Lazy::new(|| Regex::new(r"(?i)\bS\d{1,2}[\s._-]?E|\b\d{1,2}x\d{1,3}\b").unwrap());
/// Particles a name can't start with: stripping the series off `Nagi no Hama` leaves one.
const PARTICLES: &[&str] = &["no", "to", "wa", "ga", "ni", "de", "wo", "o"];
static ZERO_TAIL: Lazy<Regex> = Lazy::new(|| Regex::new(r"[\s-]*0+[\s-]*$").unwrap());
static NAMED_PART: Lazy<Regex> = Lazy::new(|| Regex::new(r"(?i)\b(?:part|trailer|pv|cm|teaser|preview)\s*\d{1,2}\s*$").unwrap());

/// When nothing follows the marker, the name before it, for files that are named rather than
/// numbered: a movie (`Evening Tide - Rookery The Movie 05`, `Usagi Ramen - Movie`), an episode 0
/// (`Pocket Gardeners - Bean Festival - 00`), a part or trailer (`Winter Story Part 2`).
/// Arc names before an ordinary episode number (`Kanpai-hen - 01`) never count.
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
        // `Nagi no Hama 0` keeps its whole name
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
        // one segment, the file's own series name, unless it starts with ours: `Willowmere
        // Sunken Library` under `Willowmere - Paper Cranes…`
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
/// A second extension inside the name: `Spring Teaser.mp4 [copy].mkv`.
static INNER_EXT: Lazy<Regex> = Lazy::new(|| Regex::new(r"(?i)\.(?:mkv|mp4|avi)\b").unwrap());
/// A name that ends in an abbreviation: `P.Q.Z.`, `J.T.`.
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

/// Bracketed tags gone. One letter in square brackets that a letter touches (`to [B]e`,
/// `e[S]cape`) is the title's own stylised letter and stays; spaced (`33 [B] - …`, `03 [B]`) it
/// is a tag like any other.
fn strip_brackets(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut last = 0;
    for m in SQUARE.find_iter(s) {
        out.push_str(&s[last..m.start()]);
        let t = m.as_str();
        let one_letter = t.starts_with('[') && {
            let mut inner = t[1..t.len() - 1].chars();
            matches!((inner.next(), inner.next()), (Some(c), None) if c.is_alphabetic())
        };
        let touched = s[..m.start()].chars().next_back().is_some_and(char::is_alphabetic) || s[m.end()..].chars().next().is_some_and(char::is_alphabetic);
        out.push_str(if one_letter && touched { t } else { " " });
        last = m.end();
    }
    out.push_str(&s[last..]);
    out
}

/// Extension, bracketed tags and technical parentheses gone; separators made spaces.
fn normalize(file_name: &str) -> String {
    let s = strip_ext(file_name.trim());
    let s = strip_brackets(s);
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
/// `(2019)`, `(1080p)`, `(BD 1920x1080 HEVC softSub(PGS(chi+eng)))`. `(Reprise)` stays.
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
        // `(WEB)` and `(Opus 2.0 1080p)` are tags; `(Web of Pebbles)` is a title
        let tech = YEAR.is_match(inner)
            || is_tech(inner)
            || inner.split(|ch: char| ch.is_whitespace() || ",+/_.()".contains(ch)).any(is_strict_tech);
        out.push_str(if tech { " " } else { &rest[open..=close] });
        rest = &rest[close + 1..];
    }
    out.push_str(rest);
    out
}

/// `Snail.Mail.Office.S01E01` → `Snail Mail Office S01E01`, keeping `5.20` and `11.5`.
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

/// Tags that are also ordinary words (`Web of Pebbles`, `Raw Tidings`, `Velvet Opus`): they count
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
    // a CRC32 like 0CB9D3E4 (eight hex digits with at least one digit)
    if t.len() == 8 && t.chars().all(|c| c.is_ascii_hexdigit()) && t.chars().any(|c| c.is_ascii_digit()) {
        return true;
    }
    // `x265-GROUP`, `Bluray-1080p`: a tag glued to a release group (not `Cotton-Web`)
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
/// `pankoro01`: a single word with the number glued on.
static GLUED: Lazy<Regex> = Lazy::new(|| Regex::new(r"(?i)^[a-z]+(?P<n>\d{1,4})(?:v\d)?$").unwrap());
static SEASON_X: Lazy<Regex> = Lazy::new(|| Regex::new(r"\b\d{1,2}x(?P<n>\d{1,3})\b").unwrap());
static KANJI: Lazy<Regex> = Lazy::new(|| Regex::new(r"第\s*(?P<n>\d{1,4})\s*[話回]").unwrap());
/// `ゆびわ屋さん03話`: only when it is this episode's number (a title may say `3話目`).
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

/// Where the episode marker ends: `S01E05`, ` - 031 `, `E01`, `Ep. 01`, `OVA 2`, `3x17`, `第03話`,
/// or a bare `01`. A marker that is this episode's number wins over a stronger-looking one that
/// isn't (`Show - 06 - 5x5 Grid`); otherwise the strongest kind wins. A bare `3x3` that is part
/// of the series name (`3x3 Bakery`) is not a marker.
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
/// A trailing year stays: after the marker it belongs to the title (`Winter of 1987`).
fn rest_after(s: &str, end: usize) -> String {
    cut_tech_tail(&s[end..], false)
}

/// Everything from the first technical token on goes (`1080p BluRay 10-Bit x265-GROUP`), then,
/// with `drop_year`, a trailing year (`Lost at the Fair 2030`). A word that is also a tag (`Web`, `Raw`,
/// `Opus`) starts the tail only beside tags: before one (`WEB 1080p`, not `Web of Pebbles`), or
/// last when nothing comes before it or it is in capitals (`10 WEB`, `Title RAW`; not `Velvet
/// Opus`).
fn cut_tech_tail(s: &str, drop_year: bool) -> String {
    let toks: Vec<&str> = s.split_whitespace().collect();
    let mut out: Vec<&str> = Vec::new();
    for (i, &tok) in toks.iter().enumerate() {
        let tag = if is_ambiguous_tech(tok) {
            match toks.get(i + 1) {
                Some(n) => is_tech(n) || is_version(&n.to_ascii_lowercase()),
                // last: a tag when it is all that's left (`10 WEB`) or shouted (`Title RAW`)
                None => i == 0 || tok.chars().all(|c| !c.is_lowercase()),
            }
        } else {
            is_tech(tok)
        };
        if tag || is_version(&tok.to_ascii_lowercase()) {
            break;
        }
        // a tag glued on with a dot: `29.DVD`, `2030.1080p`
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
    // a title wrapped whole in brackets or quotes: (Special), 「テガミ」
    for (a, b) in [('(', ')'), ('「', '」'), ('『', '』'), ('"', '"')] {
        if t.starts_with(a) && t.ends_with(b) && t.chars().count() > 2 && t[a.len_utf8()..t.len() - b.len_utf8()].find([a, b]).is_none() {
            t = t[a.len_utf8()..t.len() - b.len_utf8()].trim().to_string();
        }
    }
    let mut t = SPACES.replace_all(&t, " ").into_owned();
    if t.matches('~').count() % 2 == 1 {
        // an unbalanced wave dash: "Rooftop Garden ~"
        t = t.trim_matches(|c: char| c == '~' || c.is_whitespace()).to_string();
    }
    if !t.chars().any(|c| c.is_alphabetic()) || BARE_MARKER.is_match(&t) || LEADING_MARKER.is_match(&t) {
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

/// A name that opens with another episode's marker is the release's note, not a title:
/// `S01E09 (S01E08 cont.)`.
static LEADING_MARKER: Lazy<Regex> = Lazy::new(|| Regex::new(r"(?i)^S\d{1,2}\s*E\d{1,4}\b").unwrap());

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
    // a shorter form of the series before " - ": "Pinecone Relay - Leg 14.07" under
    // "Pinecone Relay Grand Circuit"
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
            // only on a word boundary: "Ostrel" must not eat into "Ostrelwood"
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
    #[test]
    fn a_note_naming_another_episode_is_not_a_title() {
        assert_eq!(clean_title("[Grp] Saltmarsh Wardens - S01E09 (S01E08 cont.).mkv", "Saltmarsh Wardens", 9.0, None), None);
        assert_eq!(
            display_title_or("[Grp] Saltmarsh Wardens - S01E09 (S01E08 cont.).mkv", "Saltmarsh Wardens", 1, 9.0, None, None, Some("Ferry Crossing / The Lamp Fair")),
            "Ferry Crossing / The Lamp Fair"
        );
    }

    use super::*;

    /// (file name, series, season, number, kind, expected display title)
    type Case = (&'static str, &'static str, i64, f64, Option<&'static str>, &'static str);
    const CASES: &[Case] = &[
        // the series and number the file name repeats go
        ("Brindlewick - 031 - Soup Day.mkv", "Brindlewick", 1, 31.0, None, "Soup Day"),
        ("Brindlewick - 001 - A Ladder Too Short.mkv", "Brindlewick", 1, 1.0, None, "A Ladder Too Short"),
        ("Turnip Town - S01E01 - Seeds First!.mkv", "Turnip Town!", 1, 1.0, None, "Seeds First!"),
        ("Bramble Street - S00E03 - Grandma's Jam Recipe.mkv", "Bramble Street", 0, 3.0, None, "Grandma's Jam Recipe"),
        ("[Group] Quillmoor - 01 - Rainy Tuesday.mkv", "Quillmoor", 1, 1.0, None, "Rainy Tuesday"),
        ("[Lanternfish] Gearbloom Junior Edition - 000 - Before the Bell.mkv", "Gearbloom - Junior Edition", 1, 0.0, None, "Before the Bell"),
        ("[Lanternfish] Marrowgate - 001 - A Debt of $$1,250 and a Goat.mkv", "Marrowgate", 1, 1.0, None, "A Debt of $$1,250 and a Goat"),
        ("[Lanternfish] Velvet Harpoon - 002 -  Was It Raining? Nobody Brought An Umbrella.mkv", "Velvet Harpoon", 1, 2.0, None, "Was It Raining? Nobody Brought An Umbrella"),
        ("Corvalis - 04 - Morning Drizzle [10bit] [HEVC] [DUAL-AUDIO] [720p].mkv", "Corvalis", 1, 4.0, None, "Morning Drizzle"),
        ("[Tinyhorn] Gale Fishers -01- Salt × Pepper.mkv", "Gale Fishers", 1, 1.0, None, "Salt × Pepper"),
        ("Spindrift ENCORE - Ep. 03 - Harbour Lights, Once More (BluRay 720p - Dual Audio).mkv", "SPINDRIFT ENCORE", 1, 3.0, None, "Harbour Lights, Once More"),
        ("Ostrel 01 - Pancakes For Breakfast.mkv", "Ostrel", 1, 1.0, None, "Pancakes For Breakfast"),
        ("07 - Midnight Errand (Reprise).mkv", "Tobiume", 1, 7.0, None, "Midnight Errand (Reprise)"),
        ("02. Lost Mittens ~a winter tale~.mkv", "Ostrel", 1, 2.0, None, "Lost Mittens ~a winter tale~"),
        ("19. Rooftop Garden ~.mkv", "Ostrel", 1, 19.0, None, "Rooftop Garden"),
        ("[Tidal]_Mirrowell_Snow_Special_Ep04_Subbed_(036260E0).mkv", "Mirrowell", 0, 4.0, None, "Special 4"),
        ("Bramble Street - S01E15 - Lost Umbrella (Part 2).mkv", "Bramble Street", 1, 15.0, None, "Lost Umbrella (Part 2)"),
        ("[Fennel] Tanpopo Kissa - NCED 01 - Hinageshi [Dual Audio] [BDRip] [1080p].mkv", "Tanpopo Kissa", 0, 1.0, Some("oped"), "Hinageshi"),
        ("Brindlewick - The Movie 1 - The Cardboard Castle.mkv", "Brindlewick", 0, 1.0, None, "The Cardboard Castle"),
        ("[Group] Pinecone Relay - Leg 14.07.mkv", "Pinecone Relay Grand Circuit", 0, 3.0, None, "Leg 14.07"),
        ("03 -Snowed in at the cabin [OVA][720p].mkv", "Hanabira Notes", 0, 3.0, None, "Snowed in at the cabin"),
        ("Gull Market - S00E27 - Picnic Shorts! 3Rd Batch Of 15 Sandwiches.mkv", "Gull Market", 0, 27.0, None, "Picnic Shorts! 3Rd Batch Of 15 Sandwiches"),
        // SxxEyy with the title glued on
        ("S01E01-Morning Bells [A316DC1D].mkv", "Tamagusu Relay", 1, 1.0, None, "Morning Bells"),
        ("S01E01- Quiet Rooftops [E030EF48].mkv", "Hollin Spires", 1, 1.0, None, "Quiet Rooftops"),
        ("S01E01-Questions nobody asked. [5E1C2FAA].mkv", "Tessellate", 1, 1.0, None, "Questions nobody asked"),
        ("S01E01-Paper... Boats [07093575].mkv", "Mistral", 1, 1.0, None, "Paper... Boats"),
        ("S01OVA-Rainy Day Detour [7A6097FD].mkv", "Quarrel Bells", 1, 14.0, None, "Rainy Day Detour"),
        ("S01SP05-Kitchen Chatter [C3F58F85].mkv", "Nemuhana", 0, 5.0, None, "Kitchen Chatter"),
        ("[Wsp] S01E01 - Muddy Boots.mkv", "Velloran Gate", 1, 1.0, None, "Muddy Boots"),
        ("[Tansy] Lemon Yard! - S03E04 - Thunder at Lunch [1080p WEBRip][HEVC][AAC][Multi Audio].mkv", "Lemon Yard!", 3, 4.0, None, "Thunder at Lunch"),
        ("[Tansy] Hollyhock Inquiries - S01E03 - file2 Missing Spoon [1080p][x265][FLAC][BD].mkv", "Hollyhock Inquiries", 1, 3.0, None, "file2 Missing Spoon"),
        ("Kettle Crew - Harvest Run - S01E06 - Pumpkin Weather Bluray-1080p.mkv", "Kettle Crew", 1, 6.0, None, "Pumpkin Weather"),
        // dots and underscores as spaces, release tails
        ("Copperleaf.Inn.S01E03.The.Flour.Shortage.mkv", "Copperleaf Inn", 1, 3.0, None, "The Flour Shortage"),
        ("Pinwheel.Harbour.Movie.02-Snowfall.Market.1080p.BDRip.x265-BRAMBLE.mkv", "Pinwheel Harbour", 0, 2.0, None, "Snowfall Market"),
        ("[Gannet].Orchidra.5.20.Night.Ferry[BD.1080p.x265].mkv", "Orchidra 5.20 Night Ferry", 1, 1.0, None, "Episode 1"),
        ("[Gannet].Orchidra.5.20.Night.Ferry[BD.1080p.x265].mkv", "Orchidra", 1, 1.0, None, "5.20 Night Ferry"),
        ("[Thistlewood]_Ostrel_Ova3_-_Pebble_Beach_Picnic_[DVD][D9F0C8FB].avi", "Ostrel", 0, 3.0, None, "Pebble Beach Picnic"),
        // only the series and the number: the fallback
        ("[Group] Mikan Street - 01.mkv", "Mikan Street", 1, 1.0, None, "Episode 1"),
        ("[Group] 404 - S02E04.mkv", "404", 2, 4.0, None, "Episode 4"),
        ("[Group] 404 - Lantern Street - SP04.mkv", "404", 0, 4.0, None, "Special 4"),
        ("[Wren] Sakamichi Radio - 147v2 (1080p) [6BB46747].mkv", "Sakamichi Radio", 1, 147.0, None, "Episode 147"),
        ("[Tansy] Pylon 8 - 11 END [BD 1280x720 x.264 AAC].mkv", "Pylon 8", 1, 11.0, None, "Episode 11"),
        ("[Tansy] Pylon 8 - 04 [BD 1280x720 x.264 AAC].mkv", "Pylon 8", 1, 4.0, None, "Episode 4"),
        ("[Gnat]Fizzwick_-_01_(BD720p_x264_8bit_Dual Audio).mkv", "Fizzwick", 1, 1.0, None, "Episode 1"),
        ("[Gnat]Dr.Pudding_-_001_(DVD576p_x264_Dual Audio).mkv", "Dr.Pudding", 1, 1.0, None, "Episode 1"),
        ("[Thistlewood] Gloomspire - E04 [Dual-Audio][720p][HEVC].mkv", "Gloomspire", 1, 4.0, None, "Episode 4"),
        ("Kelpie_Run_07[v2].BluRay_[x264_FLAC]-Tern.mkv", "Kelpie Run", 1, 7.0, None, "Episode 7"),
        ("Kelpie_Run_18.BluRay_[x264_FLAC]-Tern.mkv", "Kelpie Run", 1, 41.0, None, "Episode 41"),
        ("[GNAT]_Saltmire_04_(h.264)_[E517F3A3].mkv", "Saltmire", 1, 4.0, None, "Episode 4"),
        ("Snail.Mail.Office.S01E02.720p.WEB-DL.AAC2.0.x264-MARMOT.mkv", "Snail Mail Office", 1, 2.0, None, "Episode 2"),
        ("Tumbleweed.Diner.After.Hours.S01E03.v2.720p.WEB-DL.AAC2.0.x264-MARMOT.mkv", "Tumbleweed Diner", 1, 3.0, None, "Episode 3"),
        ("Lantern Quay S01E08 1080p BDRip HEVC 10-Bit Dual Audio -ZV-.mkv", "Lantern Quay", 1, 8.0, None, "Episode 8"),
        ("[Cardamom] Thimble Row - Second Voyage - 07.mkv", "Thimble Row - Second Voyage", 1, 7.0, None, "Episode 7"),
        ("[Cardamom] Thimble Row - Second Voyage - 11.5.mkv", "Thimble Row - Second Voyage", 1, 11.5, None, "Episode 11.5"),
        ("Brass Compass Recut 004 [640x480] (2).mkv", "Brass Compass", 1, 4.0, None, "Episode 4"),
        ("[Hazel] Kotatsu Club - 12 END [AT-X 720p HEVC AAC].mkv", "Kotatsu Club", 1, 12.0, None, "Episode 12"),
        ("Clockwork Postman S01E04 [Uncensored][WEB 720p].mkv", "Clockwork Postman", 1, 4.0, None, "Episode 4"),
        ("[Sazanka]_Puffin_Point_-_23[848x480_x264][F1F6A88F].mkv", "Puffin Point", 1, 23.0, None, "Episode 23"),
        ("[VRN]_Copper_Kite_Couriers_-_03v2_[BD12827E].mkv", "Copper Kite Couriers", 1, 3.0, None, "Episode 3"),
        ("[Fogbell]_Pudding_Lane_Ep_4v3_[04CE9C0C].mkv", "Pudding Lane", 1, 4.0, None, "Episode 4"),
        ("Quirkle+ Episode 6.mkv", "Quirkle+", 1, 6.0, None, "Episode 6"),
        ("Pumpkin Brigade 3x17.mkv", "Pumpkin Brigade", 3, 17.0, None, "Episode 17"),
        ("pankoro01.avi", "Pankoro", 1, 1.0, None, "Episode 1"),
        ("[Grey Heron] Willowmere Lantern Archive - 00 - [720p HEVC - FLAC].mkv", "Willowmere", 0, 0.0, None, "Lantern Archive"),
        ("[Tumbler] Suzuran Hanabi S1 - 13 (OVA) [43BD9D1A].mkv", "Suzuran Hanabi", 1, 13.0, None, "Episode 13"),
        ("S01E24.5-SP.mkv", "Kobo-Bot", 1, 24.5, None, "Episode 24.5"),
        ("[Wsp] Moldvane - S01E01v2 [1080p].mkv", "Moldvane", 1, 1.0, None, "Episode 1"),
        // specials, movies, OVAs
        ("[Group] Ombrevale Movie 01 - Ohanami-hen.mkv", "Ombrevale", 0, 1.0, None, "Ohanami-hen"),
        ("[Cobalt Den] Puddleby - Movie 03 - Rain Check.mkv", "Puddleby", 8, 3.0, None, "Rain Check"),
        ("[Group] Pinecone Relay OVA04 - Petra and the Clock.mkv", "Pinecone Relay Grand Circuit", 6, 9.0, None, "Petra and the Clock"),
        ("[Group] Riverhouse - OAV - Ferrymen at Dusk.mkv", "Riverhouse", 1, 14.0, None, "Ferrymen at Dusk"),
        ("Duckweed pond - Movie - Fireflies Again.mkv", "Duckweed Pond", 0, 1.0, None, "Fireflies Again"),
        ("[Group] Okonomi Corner - OVA.mkv", "Pancake Corner", 0, 6.0, None, "Special 6"),
        ("Lunchbox! S01 - OVA2.mkv", "Lunchbox! Extra Large", 0, 2.0, None, "Special 2"),
        ("[Group] Paper Airplane - OVA 01.mkv", "Paper Airplane", 0, 1.0, None, "Special 1"),
        ("[Group] Ladle Squad - S01SP1.mkv", "Ladle Squad", 1, 27.0, None, "Episode 27"),
        ("[Group] Sunny Garage - S01S04.mkv", "Sunny Garage", 0, 7.0, None, "Special 7"),
        ("[Saffron] Kurumi Bakery - Last Batch Before Dawn (Movie) [1080p] [HEVC WEBRip].mkv", "Kurumi Bakery", 1, 1.0, None, "Last Batch Before Dawn (Movie)"),
        ("Biscuit.Patrol.Lost.at.the.Fair.2030.1080p.AMZN.WEB-DL.DUAL.DDP5.1.H.265.MSubs-Quokka.mkv", "Biscuit Patrol", 1, 14.0, None, "Lost at the Fair"),
        ("[Fennel] Tanpopo Kissa Natsu Matsuri - Rina Special [Dual Audio] [BDRip] [1080p].mkv", "Tanpopo Kissa", 0, 20.0, None, "Natsu Matsuri - Rina Special"),
        ("Kettle Hill Chronicle I.mkv", "Kettle Hill Collection", 1, 1.0, None, "Kettle Hill Chronicle I"),
        ("[Thimbleworks] Gumbridge - Lost Mitten [Dual-Audio][BD 720p][HEVC 10bit].mkv", "gumbrdge", 1, 1.0, None, "Gumbridge - Lost Mitten"),
        ("[Gannet] Orchidra 4.06 Lighthouse Keeper (2015) [BD 1080p x265].mkv", "Orchidra 4.06 Lighthouse Keeper", 1, 1.0, None, "Episode 1"),
        ("Paper Market (1994) (BDRip 1440x1080 x265 FLACx2)(Dual Audio)[mossdrop].mkv", "Paper Market", 1, 1.0, None, "Episode 1"),
        ("Cobblestone OVA.mkv", "Cobblestone", 1, 15.0, None, "Episode 15"),
        ("[Group] Gale Fishers - Movie 1 - Tin Whistle.mkv", "Gale Fishers Returns", 0, 1.0, None, "Tin Whistle"),
        ("[Tessera] Tin Gull HD Remaster - 21 - Fog on the Pier [BD 720p HEVC FLAC][58D7DE13].mkv", "Tin Gull", 1, 21.0, None, "Fog on the Pier"),
        // Japanese numbering
        ("[ネジ] ゆびわ屋さん 第03話「テガミ」[1280x720 AVC AAC sub(ass(jpn))].mkv", "ゆびわ屋さん", 1, 3.0, None, "テガミ"),
        // OP / ED
        ("[Cobweb] Mikan Street - NCOP3 [955F7C40].mkv", "Mikan Street", 0, 5.0, Some("oped"), "Opening 3"),
        ("[Group] Sorakaze - NCED01.mkv", "Weather Report", 0, 1.0, Some("oped"), "Ending 1"),
        ("[Group] Ombrevale - S01 NCOP 03.mkv", "Ombrevale", 0, 5.0, Some("oped"), "Opening 3"),
        ("[Group] Lighthouse Diner - S01 NCED.mkv", "Lighthouse Diner", 0, 1.0, Some("oped"), "Ending"),
        ("OP.mkv", "Kurayami No Shoten", 0, 4.0, Some("oped"), "Opening"),
        ("OP 03v2.mkv", "Grandma Lake", 0, 31.0, Some("oped"), "Opening 3"),
        ("[Group] Zubora Dojo - NCOP 06c.mkv", "Zubora Dojo", 0, 52.0, None, "Opening 6"),
        ("[Group] Pantaro - NCOP04a.mkv", "The Hungry Baker", 0, 37.0, None, "Opening 4"),
        ("[Gnat]Dr.Pudding_-_NCOP03_(DVD576p_x264).mkv", "Dr.Pudding", 0, 11.0, Some("oped"), "Opening 3"),
        ("[Cobalt Den] Ashwood Pier ED 01  - Pillow Fort.mkv", "Ashwood Pier", 0, 1.0, None, "Pillow Fort"),
        ("[Cobalt Den] Ashwood Pier OP 01 - Morning Toast.mkv", "Ashwood Pier", 0, 2.0, None, "Morning Toast"),
        ("[wisp] Okome Neko no Hirune - NCOP - Sunlit Window (BD 1080p HEVC Opus) [F3307F6B].mkv", "Rice Cat Nap", 0, 1.0, Some("oped"), "Sunlit Window"),
        ("[Group] Ferris Gloam - NCOP02 (Uncensored).mkv", "Ferris Gloam", 0, 1.0, Some("oped"), "Opening 2"),
        ("[Group] Tidepool Wardens - Clean Opening.mkv", "Tidepool Wardens", 0, 2.0, Some("oped"), "Opening"),
        ("Clockmaker Lane OP (BDRip 1920x1080 HEVC FLAC Rus + Jap + Eng).mkv", "Clockmaker Lane", 0, 1.0, Some("oped"), "Opening"),
        // found in a full library scan
        ("Hanagasa Yashiki S2 - 05 (WEB 720p AVC) {Copper Moth} Hanagasa Yashiki Season 2 - Ep05 [Dual Audio][2F7C1D0B].mkv", "Umbrella House", 2, 5.0, None, "Episode 5"),
        ("pankoro01.avi", "Mori no Pankoro", 1, 1.0, None, "Episode 1"),
        ("[Fen] Oden Yatai S0301.mkv", "The Oden Cart", 3, 1.0, None, "Episode 1"),
        ("[Gnat]Ginger_Parade_-_S1_(DVD576p_x264_Dual Audio).mkv", "Ginger Parade", 1, 16.0, None, "Episode 16"),
        ("[ネジ] ゆびわ屋さん 第09話(終)「ツミキ」[1280x720 AVC AAC sub(ass(jpn))].mkv", "ゆびわ屋さん", 1, 9.0, None, "ツミキ"),
        ("[Group] Hoshigane Arcade - NCED 03 (ep 22).mkv", "Hoshigane Arcade", 0, 3.0, Some("oped"), "Ending 3"),
        ("33 [B] - Paper Moon.mkv", "Rookery Chronicle", 0, 38.0, None, "Paper Moon"),
        ("[Gourd] Pankoro - Spring Teaser.mp4 [copy].mkv", "Pankoro", 0, 3.0, None, "Spring Teaser"),
        ("[Cobalt Den] Marrowgate - 006 - P.Q.Z..mkv", "Marrowgate", 1, 6.0, None, "P.Q.Z."),
        ("[Cobalt Den] Marrowgate - 014 - K.O. [Clean Opening][720p].mkv", "Marrowgate", 0, 1.0, None, "K.O."),
        ("[Cobalt Den] Evening Tide - Rookery The Movie 05 (2016).mkv", "Rookery Chronicle", 5, 5.0, None, "Evening Tide"),
        ("[Larkspur] Pocket Gardeners - Bean Festival - 00 [1080p].mkv", "Pocket gardeners", 1, 0.0, None, "Bean Festival"),
        ("[Grey Heron] Willowmere Lantern Archive - 00 - [720p HEVC - FLAC].mkv", "Willowmere - Paper Cranes & Clockwork", 1, 0.0, None, "Lantern Archive"),
        ("Onigiri Hut - Winter Story Part 2.mkv", "Rice Ball Hut", 0, 2.0, None, "Winter Story Part 2"),
        ("[Group] Usagi Ramen - Movie.mkv", "Bunny Noodles", 1, 1.0, None, "Movie"),
        ("[Group] Usagi Ramen - OVA.mkv", "Bunny Noodles", 1, 2.0, None, "Episode 2"),
        ("Sock Puppet Theatre - Promo Trailer 2.mkv", "Sock Puppet Theatre", 2, 2.0, None, "Promo Trailer 2"),
        ("[Gnat]Pudding Cup Leftovers_-_OVA_(BD720p_x264_8bit_Dual Audio).mkv", "Pudding Cup", 0, 1.0, None, "Leftovers"),
        ("[Gnat]Nagi no Hama 0_-_OVA_(BD720p_x264).mkv", "Nagi", 3, 0.0, None, "Nagi no Hama 0"),
        // arc names before an ordinary number stay out, and markers never become names
        ("[MossWren]_Saltmire_Harbour_Tales_OVA_-_03_(BD_1080p_HEVC_AAC)_[D8F3F5AA].mkv", "Saltmire", 0, 3.0, None, "Special 3"),
        ("[Bumble] Tanuki Shoutengai OVA 1 (DVD 480p).mkv", "Tanuki OVA", 0, 1.0, None, "Special 1"),
        ("[Group] Mint-Candle Club Holiday OAD - 01.mkv", "Mint-Candle Club", 1, 1.0, None, "Episode 1"),
        ("[Group] Kawazoi 6 Chome - S03E00v2.mkv", "Kawazoi 6", 3, 0.0, None, "Episode 0"),
        ("[Group] Pemberrow - S04E00.mkv", "Pemberrow", 4, 0.0, None, "Episode 0"),
        ("Duckweed Pond 2x31 Special.mkv", "Duckweed Pond", 2, 0.0, None, "Episode 0"),
        ("[Group] Hoshigane Arcade - Kanpai-hen - 01.mkv", "Hoshigane Arcade", 1, 1.0, None, "Episode 1"),
        ("[Teasel] Brindlewick- Ensoku-hen - 01.mkv", "Brindlewick Ash Accord", 1, 1.0, None, "Episode 1"),
        // ranges
        ("[Group] Show - 17-18.mkv", "Show", 1, 17.0, None, "Episodes 17–18"),
        // NxN in the series name or the title, words that are also tags, a year or decimals
        // after the marker, a bare 話 count
        ("[G] 3x3 Bakery - 01 - Oven Mitts.mkv", "3x3 Bakery", 1, 1.0, None, "Oven Mitts"),
        ("Show - 06 - 5x5 Grid.mkv", "Show", 1, 6.0, None, "5x5 Grid"),
        ("Show - 03 - Web of Pebbles.mkv", "Show", 1, 3.0, None, "Web of Pebbles"),
        ("Show - 07 - Raw Tidings.mkv", "Show", 1, 7.0, None, "Raw Tidings"),
        ("Show - 12 - Velvet Opus.mkv", "Show", 1, 12.0, None, "Velvet Opus"),
        ("Show - 02 - The Cotton-Web.mkv", "Show", 1, 2.0, None, "The Cotton-Web"),
        ("Show - 04 - Winter of 1987.mkv", "Show", 1, 4.0, None, "Winter of 1987"),
        ("Show - 04 - Harbor 2031.mkv", "Show", 1, 4.0, None, "Harbor 2031"),
        ("Show - 8.25 - Title.mkv", "Show", 1, 8.25, None, "Title"),
        ("ゆびわ屋さん03話.mkv", "ゆびわ屋さん", 1, 3.0, None, "Episode 3"),
        // ...while the same words still go as tags beside other tags
        ("Show - 03 - Web of Pebbles WEB 1080p.mkv", "Show", 1, 3.0, None, "Web of Pebbles"),
        ("Show - 03 RAW 720p.mkv", "Show", 1, 3.0, None, "Episode 3"),
        ("Show - 03 (WEB).mkv", "Show", 1, 3.0, None, "Episode 3"),
        ("Show - 03 - Title WEB-DL.mkv", "Show", 1, 3.0, None, "Title"),
        ("Kiriboshi - 10 WEB.mkv", "Kiriboshi", 0, 11.0, None, "Special 11"),
        ("Show - 03 - Title RAW.mkv", "Show", 1, 3.0, None, "Title"),
        // one bracketed letter a letter touches is the title's own; spaced it is a tag
        ("Glasswing Ballad - S01E01 - not a [G]host.mkv", "Glasswing Ballad", 1, 1.0, None, "not a [G]host"),
        ("Glasswing Ballad - S01E02 - wint[E]r road.mkv", "Glasswing Ballad", 1, 2.0, None, "wint[E]r road"),
        ("Show - 03 [B].mkv", "Show", 1, 3.0, None, "Episode 3"),
        ("[Grp]Fernhollow - 04 - Moss Lanterns.mkv", "Fernhollow", 1, 4.0, None, "Moss Lanterns"),
        // the episode's own number repeated at the front of its title goes; another stays
        ("[Grp] Brassbell - 12 - Stage 12 - Rooftop Rehearsal.mkv", "Brassbell", 1, 12.0, None, "Rooftop Rehearsal"),
        ("[Grp] Brassbell - 07 - Turn 3 - The Kite Contest.mkv", "Brassbell", 1, 7.0, None, "Turn 3 - The Kite Contest"),
        ("[Grp] Brassbell - 09 - 404.mkv", "Brassbell", 1, 9.0, None, "Episode 9"),
        // the release's numbering at the front of a special: with a version and an OVA word, or
        // glued to the title by a dash
        ("[Gull] Saltmere 15v2 OVA Lantern Night [1080p BluRay][AV1].mkv", "Saltmere", 0, 2.0, None, "Lantern Night"),
        ("[Gull] Saltmere 15v2 OVA Lantern Night [1080p BluRay][AV1].mkv", "Saltmere", 0, 15.0, None, "Lantern Night"),
        ("09 -Kite day on the bluff [OVA].mkv", "Hanabira Notes", 0, 2.0, None, "Kite day on the bluff"),
        ("Saltmere - S00E04 - OAD - Lantern Night.mkv", "Saltmere", 0, 4.0, None, "OAD - Lantern Night"),
    ];

    #[test]
    fn real_world_file_names() {
        let mut bad = Vec::new();
        for &(file, series, season, number, kind, want) in CASES {
            let end = if file.contains("17-18") { Some(18.0) } else { None };
            let got = display_title(file, series, season, number, end, kind);
            if got != want {
                bad.push(format!("{file}\n    got  {got:?}\n    want {want:?}"));
            }
        }
        assert!(bad.is_empty(), "{} of {} wrong:\n{}", bad.len(), CASES.len(), bad.join("\n"));
    }

    #[test]
    fn clean_title_says_when_there_is_none() {
        assert_eq!(clean_title("[Group] Mikan Street - 01.mkv", "Mikan Street", 1.0, None), None);
        assert_eq!(clean_title("Brindlewick - 031 - Soup Day.mkv", "Brindlewick", 31.0, None).as_deref(), Some("Soup Day"));
        assert_eq!(clean_title("", "X", 1.0, None), None);
        assert_eq!(clean_title("[Group] [1080p].mkv", "X", 1.0, None), None);
    }

    #[test]
    fn online_titles_replace_only_the_fallback() {
        let online = Some("Snow on the Signal Tower");
        // the file name has no title: the online one shows
        assert_eq!(display_title_or("[Group] Okashi Shop - S01E01.mkv", "The Sweet Shop", 1, 1.0, None, None, online), "Snow on the Signal Tower");
        // the file name's own title wins
        assert_eq!(
            display_title_or("Brindlewick - 031 - Soup Day.mkv", "Brindlewick", 1, 31.0, None, None, Some("Wrong")),
            "Soup Day"
        );
        // OP/ED never take one, blank ones are ignored, no online title is the plain fallback
        assert_eq!(display_title_or("[Group] Lighthouse Diner - S01 NCED.mkv", "Lighthouse Diner", 0, 1.0, None, Some("oped"), online), "Ending");
        assert_eq!(display_title_or("[Grp] X - 02.mkv", "X", 0, 2.0, None, Some("oped"), online), "Opening / Ending");
        assert_eq!(display_title_or("[Group] Mikan Street - 01.mkv", "Mikan Street", 1, 1.0, None, None, Some("  ")), "Episode 1");
        assert_eq!(display_title_or("[Group] Mikan Street - 01.mkv", "Mikan Street", 1, 1.0, None, None, None), "Episode 1");
    }

    #[test]
    fn online_titles_lose_only_their_own_number() {
        let at = |n: f64, online: &str| display_title_or("[Group] Okashi Shop - 12.mkv", "The Sweet Shop", 1, n, None, None, Some(online));
        assert_eq!(at(12.0, "Turn 12 - The Kite Contest"), "The Kite Contest");
        assert_eq!(at(12.0, "Stage 12 – Rooftop Rehearsal"), "Rooftop Rehearsal");
        assert_eq!(at(12.0, "Ep 12 - Paper Boats"), "Paper Boats");
        assert_eq!(at(12.0, "#12 - Paper Boats"), "Paper Boats");
        assert_eq!(at(7.0, "Turn 3 - The Kite Contest"), "Turn 3 - The Kite Contest", "another number is the title's");
        assert_eq!(at(12.0, "Episode 12"), "Episode 12", "nothing after it: as it was");
        assert_eq!(at(12.0, "Turn 12 - 13"), "Turn 12 - 13");
    }

    #[test]
    fn fallbacks() {
        assert_eq!(fallback_title(1, 12.0, None, None), "Episode 12");
        assert_eq!(fallback_title(0, 3.0, None, None), "Special 3");
        assert_eq!(fallback_title(1, 11.5, None, None), "Episode 11.5");
        assert_eq!(fallback_title(1, 17.0, Some(18.0), None), "Episodes 17–18");
        assert_eq!(fallback_title(0, 2.0, None, Some("oped")), "Opening / Ending");
    }

    #[test]
    fn tech_tokens() {
        for t in ["1080p", "BD1080p", "x265", "x.264", "HEVC", "10bit", "10-Bit", "Dual-Audio", "WEB-DL", "BluRay", "FLAC2.0", "AAC2.0", "0CB9D3E4", "x265-MARMOT", "Bluray-1080p", "AT-X", "Un-Censored"] {
            assert!(is_tech(t), "{t} is a tag");
        }
        for t in ["Not", "Mittens", "Special", "Accepted", "Movie", "Arc", "2000", "deadbeef"] {
            assert!(!is_tech(t), "{t} is a word");
        }
    }
}
