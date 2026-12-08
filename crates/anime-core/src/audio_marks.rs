//! Openings and endings found by listening: an opening or ending song is the same recording in
//! every episode of a season, so the stretch two episodes' audio share near the start is the
//! opening, and near the end the ending. For files whose chapters don't mark them, before
//! AniSkip (which was timed on some other release).
//!
//! The audio is fingerprinted with Chromaprint (the pure-Rust port), the fingerprints of two
//! episodes are matched, and the longest shared stretch of a song's length wins. Reading the
//! audio is the app's job (libmpv); this module fingerprints, matches and keeps the results in
//! `audio_marks`, keyed by the episode's file (path key, size and modification time), so a
//! replaced file is listened to again.

use crate::library::Library;
use crate::skip_times::SkipWindow;
use rusqlite::OptionalExtension;
use rusty_chromaprint::{Configuration, Fingerprinter, match_fingerprints};

/// A shared stretch shorter than this is a jingle or a sound effect, not a song.
pub const MIN_SONG_S: f64 = 30.0;
/// A shared stretch longer than this is more than a song (a recap, a reused scene).
pub const MAX_SONG_S: f64 = 180.0;
/// Chromaprint's score for a stretch: the mean differing bits per item (0 identical, 32 none
/// alike). Matched songs score 0–4; above this it isn't the same recording.
const MAX_SCORE: f64 = 10.0;

fn config() -> Configuration {
    Configuration::preset_test2()
}

/// The sample rate audio should be read at for [`fingerprint`] (mono, 16-bit).
pub fn sample_rate() -> u32 {
    config().sample_rate()
}

/// A fingerprint of mono 16-bit audio at [`sample_rate`]: one item per ~0.124 s.
pub fn fingerprint(samples: &[i16]) -> Vec<u32> {
    let c = config();
    let mut p = Fingerprinter::new(&c);
    if p.start(c.sample_rate(), 1).is_err() {
        return Vec::new();
    }
    p.consume(samples);
    p.finish();
    p.fingerprint().to_vec()
}

/// The longest song-length stretch two fingerprints share: (start, end) seconds into each.
pub fn shared_song(a: &[u32], b: &[u32]) -> Option<((f64, f64), (f64, f64))> {
    let c = config();
    let item = c.item_duration_in_seconds() as f64;
    // an item stands for the audio from its start to `delay` (2.6 s) later, so a run of matching
    // items sits about half that ahead of the shared audio: measured on synthetic songs and on
    // chapter-marked endings, both ends land within ~0.5 s once shifted by it
    let lag = c.delay() as f64 / c.sample_rate() as f64 / 2.0 - item;
    let mut segs = match_fingerprints(a, b, &c).ok()?;
    segs.retain(|s| s.score <= MAX_SCORE);
    segs.sort_by_key(|s| s.offset1);
    // a song broken into pieces (a line sung differently, a sound effect over it) is one song:
    // join stretches at the same alignment with gaps under ~4 s
    let mut joined: Vec<(usize, usize, usize)> = Vec::new(); // (offset1, offset2, items)
    for s in &segs {
        if let Some(last) = joined.last_mut() {
            let same_shift = (last.0 as i64 - last.1 as i64 - (s.offset1 as i64 - s.offset2 as i64)).abs() <= 2;
            let gap = s.offset1 as i64 - (last.0 + last.2) as i64;
            if same_shift && (-2..=32).contains(&gap) {
                last.2 = (s.offset1 + s.items_count).max(last.0 + last.2) - last.0;
                continue;
            }
        }
        joined.push((s.offset1, s.offset2, s.items_count));
    }
    joined
        .into_iter()
        .map(|(o1, o2, n)| {
            let at = |o: usize| ((o as f64 * item + lag).max(0.0), (o + n) as f64 * item + lag);
            (at(o1), at(o2))
        })
        .filter(|(x, _)| (MIN_SONG_S..=MAX_SONG_S).contains(&(x.1 - x.0)))
        .max_by(|x, y| (x.0.1 - x.0.0).total_cmp(&(y.0.1 - y.0.0)))
}

/// How a part of an episode (its opening, its ending) stands with listening.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Found {
    /// Not listened for: its chapters already mark it, or the file is too short to have one.
    Chapters,
    /// Listened for, and found here.
    At(f64, f64),
    /// Listened for, not found (no other episode shares it, or none to compare with yet).
    Nothing,
}

impl Found {
    fn to_cols(self) -> (i64, Option<f64>, Option<f64>) {
        match self {
            Found::Chapters => (0, None, None),
            Found::At(a, b) => (1, Some(a), Some(b)),
            Found::Nothing => (2, None, None),
        }
    }
    fn from_cols(state: i64, a: Option<f64>, b: Option<f64>) -> Found {
        match (state, a, b) {
            (1, Some(a), Some(b)) => Found::At(a, b),
            (0, ..) => Found::Chapters,
            _ => Found::Nothing,
        }
    }
    pub fn window(self) -> Option<SkipWindow> {
        match self {
            Found::At(start, end) => Some(SkipWindow { start, end, timed_on: None }),
            _ => None,
        }
    }
}

/// One episode of a season, for the listening job.
#[derive(Debug, Clone)]
pub struct AudioEpisode {
    pub id: i64,
    pub path: String,
    pub number: f64,
    pub duration_ms: Option<i64>,
    /// What listening already knows of it (for this file), if anything.
    pub known: Option<(Found, Found, i64)>,
    /// One of its references ([`Library::audio_references`]) has found a song since it was
    /// listened to (specials and a lone episode only): a part not found may be found now.
    pub refs_newer: bool,
}

impl AudioEpisode {
    /// Whether it needs listening to: never done for this file, or a part not found yet while
    /// the season has since grown (a new episode to compare with) or a reference has since
    /// learned a song.
    pub fn due(&self, season_size: i64) -> bool {
        match self.known {
            None => true,
            Some((o, e, size)) => (size != season_size || self.refs_newer) && (o == Found::Nothing || e == Found::Nothing),
        }
    }
}

/// Where one episode stands with listening ([`Library::audio_place`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AudioPlace {
    pub title_id: i64,
    pub season: i64,
    /// Listening would try it now ([`AudioEpisode::due`]).
    pub due: bool,
    /// When its file's result was last saved (`None`: never listened to).
    pub checked_at: Option<i64>,
}

/// The file signature a result belongs to: path key, size, modification time.
const SIG: &str = "e.path_key = m.path_key AND coalesce(e.file_size, -1) = m.file_size AND coalesce(e.file_mtime, '') = m.file_mtime";

/// Whether episode `e`'s result `m` predates a song found in one of its references: `e` is a
/// special or the one episode of its season (compared with the first episode of each of the
/// show's other seasons), and such a first episode's result found an opening or ending at or
/// after `m` was checked. Listening to the specials before the seasons they lean on, or a
/// reference learned later, then tries the special once more, not forever: trying again
/// moves its `checked_at` on. A reference counts from when it last *found* a song
/// (`found_at`), not when it was last listened to: two lone seasons (two films) are each
/// other's reference, and listening to one again without finding anything new mustn't make the
/// other due, and so on round after round.
const REFS_NEWER: &str = "(m.checked_at IS NOT NULL
    AND (e.season = 0 OR (SELECT count(*) FROM episodes y WHERE y.title_id = e.title_id AND y.season = e.season
                          AND y.missing = 0 AND coalesce(y.kind, '') <> 'oped') < 2)
    AND EXISTS (SELECT 1 FROM episodes r JOIN audio_marks rm ON r.path_key = rm.path_key
                    AND coalesce(r.file_size, -1) = rm.file_size AND coalesce(r.file_mtime, '') = rm.file_mtime
                WHERE r.title_id = e.title_id AND r.season >= 1 AND r.season <> e.season
                  AND r.missing = 0 AND coalesce(r.kind, '') <> 'oped'
                  AND r.id = (SELECT x.id FROM episodes x WHERE x.title_id = r.title_id AND x.season = r.season
                              AND x.missing = 0 AND coalesce(x.kind, '') <> 'oped' ORDER BY x.episode_number, x.id LIMIT 1)
                  AND (rm.op_state = 1 OR rm.ed_state = 1) AND coalesce(rm.found_at, rm.checked_at) >= m.checked_at))";

impl Library {
    /// The opening and ending listening found in this episode's file, if any.
    pub fn audio_marks(&self, episode_id: i64) -> (Option<SkipWindow>, Option<SkipWindow>) {
        let Ok(conn) = self.db().conn() else { return (None, None) };
        conn.query_row(
            &format!(
                "SELECT m.op_state, m.op_start, m.op_end, m.ed_state, m.ed_start, m.ed_end
                 FROM episodes e JOIN audio_marks m ON {SIG} WHERE e.id = ?1"
            ),
            [episode_id],
            |r| {
                Ok((
                    Found::from_cols(r.get(0)?, r.get(1)?, r.get(2)?).window(),
                    Found::from_cols(r.get(3)?, r.get(4)?, r.get(5)?).window(),
                ))
            },
        )
        .optional()
        .ok()
        .flatten()
        .unwrap_or((None, None))
    }

    /// Where an episode stands with listening: its title and season, whether it is due (by the
    /// same rule as the listening job, [`AudioEpisode::due`]: never listened to, or a part not
    /// found while the season grew or a reference learned a song) and when its file's result
    /// was last saved (a retry is done once that moves on).
    pub fn audio_place(&self, episode_id: i64) -> Option<AudioPlace> {
        let conn = self.db().conn().ok()?;
        let (title_id, season, checked_at): (i64, i64, Option<i64>) = conn
            .query_row(
                &format!(
                    "SELECT e.title_id, e.season, m.checked_at
                     FROM episodes e LEFT JOIN audio_marks m ON {SIG} WHERE e.id = ?1"
                ),
                [episode_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()
            .ok()
            .flatten()?;
        let eps = self.audio_season(title_id, season);
        let due = eps.iter().find(|e| e.id == episode_id).is_some_and(|e| e.due(eps.len() as i64));
        Some(AudioPlace { title_id, season, due, checked_at })
    }

    /// A season's episodes on disk (regular episodes, not OP/ED), in order, with what listening
    /// knows of each.
    pub fn audio_season(&self, title_id: i64, season: i64) -> Vec<AudioEpisode> {
        self.audio_episodes(
            "e.title_id = ?1 AND e.season = ?2 AND e.missing = 0 AND coalesce(e.kind, '') <> 'oped'
             ORDER BY e.episode_number, e.id",
            title_id,
            season,
        )
    }

    /// What a show's specials (season 0), or a season of one episode, are compared with besides
    /// each other: the first episode of each of the show's other seasons, the nearest seasons
    /// first, at most `max` (an OVA often has its series' opening or ending).
    pub fn audio_references(&self, title_id: i64, season: i64, max: usize) -> Vec<AudioEpisode> {
        let mut refs = self.audio_episodes(
            "e.title_id = ?1 AND e.season >= 1 AND e.season <> ?2 AND e.missing = 0 AND coalesce(e.kind, '') <> 'oped'
             AND e.id = (SELECT x.id FROM episodes x WHERE x.title_id = e.title_id AND x.season = e.season
                         AND x.missing = 0 AND coalesce(x.kind, '') <> 'oped' ORDER BY x.episode_number, x.id LIMIT 1)
             ORDER BY abs(e.season - ?2), e.season",
            title_id,
            season,
        );
        refs.truncate(max);
        refs
    }

    fn audio_episodes(&self, filter: &str, title_id: i64, season: i64) -> Vec<AudioEpisode> {
        let Ok(conn) = self.db().conn() else { return Vec::new() };
        let Ok(mut stmt) = conn.prepare(&format!(
            "SELECT e.id, e.file_path, e.episode_number, e.duration_ms, m.op_state, m.op_start, m.op_end,
                    m.ed_state, m.ed_start, m.ed_end, m.season_size, {REFS_NEWER}
             FROM episodes e LEFT JOIN audio_marks m ON {SIG}
             WHERE {filter}"
        )) else {
            return Vec::new();
        };
        stmt.query_map(rusqlite::params![title_id, season], |r| {
            let known = match r.get::<_, Option<i64>>(4)? {
                Some(op) => Some((
                    Found::from_cols(op, r.get(5)?, r.get(6)?),
                    Found::from_cols(r.get::<_, Option<i64>>(7)?.unwrap_or(2), r.get(8)?, r.get(9)?),
                    r.get::<_, Option<i64>>(10)?.unwrap_or(0),
                )),
                None => None,
            };
            let refs_newer = r.get::<_, Option<bool>>(11)?.unwrap_or(false);
            Ok(AudioEpisode { id: r.get(0)?, path: r.get(1)?, number: r.get(2)?, duration_ms: r.get(3)?, known, refs_newer })
        })
        .map(|rows| rows.flatten().collect())
        .unwrap_or_default()
    }

    /// Keeps what listening found in an episode's file. `found_at` moves on only when a part is
    /// found that this file's last result hadn't (see [`REFS_NEWER`]).
    pub fn save_audio_marks(&self, episode_id: i64, opening: Found, ending: Found, season_size: i64) -> bool {
        let Ok(conn) = self.db().conn() else { return false };
        let (os, oa, ob) = opening.to_cols();
        let (es, ea, eb) = ending.to_cols();
        conn.execute(
            &format!(
                "INSERT OR REPLACE INTO audio_marks(path_key, file_size, file_mtime, op_state, op_start, op_end,
                                                    ed_state, ed_start, ed_end, season_size, checked_at, found_at)
                 SELECT e.path_key, coalesce(e.file_size, -1), coalesce(e.file_mtime, ''), ?2, ?3, ?4, ?5, ?6, ?7, ?8,
                        strftime('%s', 'now'),
                        CASE WHEN (?2 = 1 AND coalesce(m.op_state, 0) <> 1) OR (?5 = 1 AND coalesce(m.ed_state, 0) <> 1)
                             THEN strftime('%s', 'now')
                             ELSE coalesce(m.found_at, m.checked_at) END
                 FROM episodes e LEFT JOIN audio_marks m ON {SIG} WHERE e.id = ?1"
            ),
            rusqlite::params![episode_id, os, oa, ob, es, ea, eb, season_size],
        )
        .is_ok_and(|n| n == 1)
    }

    /// Seasons with an episode due for listening (see [`AudioEpisode::due`]), the most recently
    /// played shows first: (title id, season). A season of two or more episodes, and also the
    /// specials (season 0) or a season of one when the show has episodes in another season to
    /// compare with ([`Library::audio_references`]). A show's specials come after its seasons
    /// (their references are learned first); a miss a reference has since outdated is due again.
    pub fn audio_work(&self) -> Vec<(i64, i64)> {
        let Ok(conn) = self.db().conn() else { return Vec::new() };
        let Ok(mut stmt) = conn.prepare(&format!(
            "WITH s AS (
               SELECT g.title_id, g.season, count(*) AS size FROM episodes g
               WHERE g.missing = 0 AND coalesce(g.kind, '') <> 'oped' AND g.season >= 0
               GROUP BY g.title_id, g.season
               HAVING count(*) >= 2
                   OR EXISTS (SELECT 1 FROM episodes x WHERE x.title_id = g.title_id AND x.season >= 1 AND x.season <> g.season
                              AND x.missing = 0 AND coalesce(x.kind, '') <> 'oped'))
             SELECT s.title_id, s.season FROM s
             JOIN episodes e ON e.title_id = s.title_id AND e.season = s.season AND e.missing = 0 AND coalesce(e.kind, '') <> 'oped'
             LEFT JOIN audio_marks m ON {SIG}
             WHERE m.path_key IS NULL OR ((m.season_size <> s.size OR {REFS_NEWER}) AND (m.op_state = 2 OR m.ed_state = 2))
             GROUP BY s.title_id, s.season
             ORDER BY max(coalesce((SELECT max(last_played_at) FROM episodes x WHERE x.title_id = s.title_id), '')) DESC,
                      s.title_id, s.season = 0, s.season"
        )) else {
            return Vec::new();
        };
        stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?))).map(|rows| rows.flatten().collect()).unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A tone that changes pitch every quarter second: `seed` picks the melody.
    fn melody(seed: u64, secs: f64) -> Vec<i16> {
        let rate = sample_rate() as f64;
        let mut x = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        let mut out = Vec::new();
        let mut phase = 0.0f64;
        for _ in 0..(secs * 4.0) as usize {
            x = x.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            let f = 220.0 * 2f64.powf(((x >> 33) % 24) as f64 / 12.0);
            for _ in 0..(rate / 4.0) as usize {
                phase += f / rate;
                out.push(((phase * std::f64::consts::TAU).sin() * 8000.0) as i16);
            }
        }
        out
    }

    #[test]
    fn the_song_two_episodes_share_is_found_where_it_plays() {
        // episode A: 40 s of its own, the song (90 s), 20 s of preview; B: 70 s, the song, 25 s
        let song = melody(7, 90.0);
        let a: Vec<i16> = [melody(1, 40.0), song.clone(), melody(2, 20.0)].concat();
        let b: Vec<i16> = [melody(3, 70.0), song, melody(4, 25.0)].concat();
        let ((a0, a1), (b0, b1)) = shared_song(&fingerprint(&a), &fingerprint(&b)).expect("the song");
        eprintln!("A: {a0:.2}-{a1:.2}  B: {b0:.2}-{b1:.2}");
        assert!((a0 - 40.0).abs() < 1.0 && (a1 - 130.0).abs() < 1.0, "A: {a0:.1}-{a1:.1}");
        assert!((b0 - 70.0).abs() < 1.0 && (b1 - 160.0).abs() < 1.0, "B: {b0:.1}-{b1:.1}");
    }

    #[test]
    fn nothing_shared_or_only_a_jingle_is_no_song() {
        let a = fingerprint(&melody(1, 120.0));
        let b = fingerprint(&melody(2, 120.0));
        assert_eq!(shared_song(&a, &b), None);
        let jingle = melody(9, 8.0);
        let a = fingerprint(&[melody(1, 50.0), jingle.clone(), melody(2, 50.0)].concat());
        let b = fingerprint(&[melody(3, 30.0), jingle, melody(4, 60.0)].concat());
        assert_eq!(shared_song(&a, &b), None, "an 8 s eyecatch jingle");
    }

    #[test]
    fn a_result_is_due_again_only_when_the_season_grew_and_something_is_missing() {
        let ep = |known| AudioEpisode { id: 1, path: String::new(), number: 1.0, duration_ms: None, known, refs_newer: false };
        assert!(ep(None).due(12));
        assert!(!ep(Some((Found::At(80.0, 170.0), Found::At(1300.0, 1390.0), 12))).due(13));
        assert!(!ep(Some((Found::Nothing, Found::Chapters, 12))).due(12));
        assert!(ep(Some((Found::Nothing, Found::Chapters, 12))).due(13));
    }
}
