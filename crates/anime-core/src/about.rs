//! What AniList says about a show: its synopsis, genres, score, year and studio, for the
//! details page.
//!
//! Nothing here asks the network. The episode-title job ([`crate::online_titles`]) already
//! fetches every AniList entry it follows (the title's match, its sequel chain, what the chain
//! looks past), in full looks and counts-only passes alike; it keeps what those answers say in
//! `online_about`, keyed by AniList id. A title points at its match through
//! `online_title_state.about_anilist_id`, a season at its own entry through `online_season_map`,
//! and both are read through the usual path-key guard, so a reused title id never shows another
//! show's synopsis.
//!
//! AniList's text (`asHtml: false`) still carries `<br>`, `<i>`, entities and trailers such as
//! "(Source: Crunchyroll)" or "Note: …": [`clean_description`] turns it into plain paragraphs
//! when it is read, so better cleaning never needs a new fetch.

use crate::artfinder::MediaInfo;
use crate::types::About;
use once_cell::sync::Lazy;
use regex::Regex;

static BREAK: Lazy<Regex> = Lazy::new(|| Regex::new(r"(?i)<\s*br\s*/?\s*>|</\s*p\s*>|<\s*p\s*>").unwrap());
static TAG: Lazy<Regex> = Lazy::new(|| Regex::new(r"(?s)<[^<>]*>").unwrap());
static ENTITY: Lazy<Regex> = Lazy::new(|| Regex::new(r"&(#[0-9]{1,7}|#[xX][0-9a-fA-F]{1,6}|[a-zA-Z]{2,8});").unwrap());
static SPACE: Lazy<Regex> = Lazy::new(|| Regex::new(r"[ \t\u{a0}\u{3000}]+").unwrap());
/// A paragraph that is a credit or an editor's note, not the story.
static TRAILER: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?i)^[\(\[]?\s*(?:sources?\s*:|notes?\s*:|credits?\s*:|written\s+by\b|description\s+(?:from|by)\b)").unwrap());
/// A credit closing a paragraph: "… her rival. (Source: Crunchyroll)", "[Written by MAL Rewrite]".
static TRAILING_CREDIT: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?i)\s*[\(\[]\s*(?:sources?\s*:|written\s+by\b|credits?\s*:)[^\(\)\[\]]*[\)\]]\s*$").unwrap());
/// An unbracketed one: "… her rival. Source: Crunchyroll".
static TRAILING_SOURCE: Lazy<Regex> = Lazy::new(|| Regex::new(r"(?i)\s+sources?\s*:\s*[^.!?:]{1,60}$").unwrap());

fn entity(name: &str) -> Option<char> {
    if let Some(num) = name.strip_prefix('#') {
        let n = match num.strip_prefix(['x', 'X']) {
            Some(hex) => u32::from_str_radix(hex, 16).ok()?,
            None => num.parse().ok()?,
        };
        return char::from_u32(n).filter(|c| !c.is_control() || *c == '\n');
    }
    Some(match name {
        "amp" => '&',
        "lt" => '<',
        "gt" => '>',
        "quot" => '"',
        "apos" => '\'',
        "nbsp" => ' ',
        "mdash" => '—',
        "ndash" => '–',
        "hellip" => '…',
        "lsquo" => '‘',
        "rsquo" => '’',
        "ldquo" => '“',
        "rdquo" => '”',
        "laquo" => '«',
        "raquo" => '»',
        "middot" => '·',
        "bull" => '•',
        "times" => '×',
        "deg" => '°',
        "eacute" => 'é',
        "egrave" => 'è',
        "aacute" => 'á',
        "iacute" => 'í',
        "oacute" => 'ó',
        "uacute" => 'ú',
        "ouml" => 'ö',
        "uuml" => 'ü',
        "auml" => 'ä',
        "hearts" => '♥',
        "star" => '☆',
        _ => return None,
    })
}

/// AniList's synopsis as plain text: tags gone (a `<br>` or `<p>` breaks the line), entities
/// decoded, every line a paragraph with its spaces tidied, credits and editors' notes dropped
/// ("(Source: Crunchyroll)", "[Written by MAL Rewrite]", "Note: …"). Paragraphs are joined by
/// a blank line (`"\n\n"`). `None` when nothing of the story is left.
pub fn clean_description(raw: &str) -> Option<String> {
    let text = raw.replace("\r\n", "\n").replace('\r', "\n");
    let text = BREAK.replace_all(&text, "\n");
    let text = TAG.replace_all(&text, "");
    let text = ENTITY.replace_all(&text, |c: &regex::Captures| match entity(&c[1]) {
        Some(ch) => ch.to_string(),
        None => c[0].to_string(),
    });
    let mut paragraphs: Vec<String> = Vec::new();
    for line in text.split('\n') {
        let line = SPACE.replace_all(line.trim(), " ").trim().to_string();
        if line.is_empty() || TRAILER.is_match(&line) {
            continue;
        }
        let line = TRAILING_CREDIT.replace(&line, "");
        let line = TRAILING_SOURCE.replace(&line, "").trim().to_string();
        if !line.is_empty() {
            paragraphs.push(line);
        }
    }
    (!paragraphs.is_empty()).then(|| paragraphs.join("\n\n"))
}

/// Keep what AniList said about every entry a look fetched (one transaction with its counts).
pub(crate) fn store(tx: &rusqlite::Connection, fetched: &[MediaInfo], at: &str) -> Result<(), String> {
    for m in fetched {
        let genres = (!m.genres.is_empty()).then(|| serde_json::json!(m.genres).to_string());
        tx.execute(
            "INSERT OR REPLACE INTO online_about(anilist_id, description, genres, score, year, studio, fetched_at)
             VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            rusqlite::params![m.id, m.description, genres, m.average_score, m.year, m.studio, at],
        )
        .map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// Forget entries no title or season points at any more.
pub(crate) fn sweep(conn: &rusqlite::Connection) {
    let _ = conn.execute(
        "DELETE FROM online_about WHERE anilist_id NOT IN (
            SELECT about_anilist_id FROM online_title_state WHERE about_anilist_id IS NOT NULL
            UNION SELECT anilist_id FROM online_season_map WHERE anilist_id IS NOT NULL
            UNION SELECT count_anilist_id FROM online_season_map WHERE count_anilist_id IS NOT NULL)",
        [],
    );
}

/// An `online_about` row: description, genres (JSON), score, year, studio.
type AboutRow = (Option<String>, Option<String>, Option<i64>, Option<i64>, Option<String>);

/// One entry's about, cleaned; `None` when AniList had nothing to say.
pub(crate) fn about_of(conn: &rusqlite::Connection, anilist_id: i64) -> Option<About> {
    let (description, genres, score, year, studio): AboutRow = conn
        .query_row(
            "SELECT description, genres, score, year, studio FROM online_about WHERE anilist_id = ?1",
            [anilist_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .ok()?;
    let about = About {
        anilist_id,
        description: description.as_deref().and_then(clean_description),
        genres: genres.and_then(|g| serde_json::from_str::<Vec<String>>(&g).ok()).unwrap_or_default(),
        score: score.filter(|s| (1..=100).contains(s)),
        year,
        studio: studio.map(|s| s.trim().to_string()).filter(|s| !s.is_empty()),
    };
    let empty = about.description.is_none() && about.genres.is_empty() && about.score.is_none() && about.year.is_none() && about.studio.is_none();
    (!empty).then_some(about)
}

/// The title's about: its AniList match's, when the job has one for this very title.
pub(crate) fn title_about(conn: &rusqlite::Connection, title_id: i64) -> Option<About> {
    let id: i64 = conn
        .query_row(
            "SELECT s.about_anilist_id FROM online_title_state s JOIN titles t ON t.id = s.title_id AND t.path_key = s.title_path_key
             WHERE s.title_id = ?1",
            [title_id],
            |r| r.get::<_, Option<i64>>(0),
        )
        .ok()
        .flatten()?;
    about_of(conn, id)
}

#[cfg(test)]
mod tests {
    use super::clean_description as clean;

    #[test]
    fn tags_and_entities_go_and_paragraphs_stay() {
        let raw = "The <i>Bellhouse Crew</i> rows on.<br><br>\nOssin &amp; Mirelle&#039;s &quot;final&quot; voyage&mdash;or is it?<br>\n<b>Tide</b>&nbsp;&nbsp;turns &#x2665;";
        assert_eq!(
            clean(raw).as_deref(),
            Some("The Bellhouse Crew rows on.\n\nOssin & Mirelle's \"final\" voyage—or is it?\n\nTide turns ♥")
        );
        // plain line breaks are paragraphs too; stray spaces and blank lines tidy away
        assert_eq!(clean("  One.\r\n\r\n\r\n   Two   words.  \n").as_deref(), Some("One.\n\nTwo words."));
        // unknown entities and a lone ampersand stay as written
        assert_eq!(clean("Fish &chips; &bogus123; A & B").as_deref(), Some("Fish &chips; &bogus123; A & B"));
    }

    #[test]
    fn credits_and_notes_are_dropped() {
        let raw = "Pell keeps bees.<br><br>\n(Source: Crunchyroll)<br><br>\n<i>Note: The first episode aired early.</i>";
        assert_eq!(clean(raw).as_deref(), Some("Pell keeps bees."));
        assert_eq!(clean("A boy meets a girl. (Source: Funimation, edited)").as_deref(), Some("A boy meets a girl."));
        assert_eq!(clean("A boy meets a girl.\n\n[Written by MAL Rewrite]").as_deref(), Some("A boy meets a girl."));
        assert_eq!(clean("A boy meets a girl. Source: ANN").as_deref(), Some("A boy meets a girl."));
        assert_eq!(clean("Story here.<br><br>Notes: Season two.").as_deref(), Some("Story here."));
        // the story keeps words that merely look like trailers
        assert_eq!(
            clean("The source of every storm: an old map. Notes from the lighthouse follow him.").as_deref(),
            Some("The source of every storm: an old map. Notes from the lighthouse follow him.")
        );
        assert_eq!(clean("(Source: Crunchyroll)"), None, "nothing of the story left");
        assert_eq!(clean("<br><br>"), None);
    }
}
