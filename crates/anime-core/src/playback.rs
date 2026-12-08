//! Library side of playback — the rules the old `player.rs` / `play_episode`
//! applied around mpv, without mpv:
//!
//! - **One session at a time**: [`Library::start_playback`] refuses with
//!   [`Error::Busy`]`("already-running")` while another session is alive.
//! - **Playlist** (`play_episode`): every non-missing episode of the title
//!   whose file exists, ordered `season ASC, episode_number ASC`; the
//!   selected episode must itself be present.
//! - **Resume** (`load`): seek to the stored `position_ms` only when it is
//!   at least `resume_trigger_sec` (default 30 s).
//! - **Progress** (`progress_tick`): integer milliseconds, written at most
//!   once per second while playing (never while paused, never for
//!   position ≤ 0). Reaching the ending song marks the episode watched: its
//!   chapter's start when the file has one, else its last 2½ minutes (the
//!   last 15 % of a short), and never later than `watched_threshold_pct`
//!   (default 95 %) of the duration ([`watched_point_ms`]). That marks it watched, resets its position, and marks
//!   the title watched when no unwatched, present episode remains.
//!   Completion events fire once, on the unwatched → watched transition.
//! - **Navigation**: prev/next are bounded (no wrap; out of range is a
//!   no-op that saves nothing); genuine EOF advances to the next entry
//!   with a final save of the finished one first; a 5 s / 0.5 s guard
//!   swallows duplicate EOF reports while the next file starts. The final
//!   save is best effort: if it fails, the switch still happens and the
//!   error is kept in [`PlaybackSession::last_save_error`].
//! - **Skip filler** (setting `skip_filler`, off by default): next and previous, and the
//!   advance at the end of a file, pass over the episodes tagged filler or recap (as the show
//!   page tags them, [`crate::Episode::episode_type`]). Starting one deliberately still plays it.
//!   The setting and the tags are read at each decision, so a toggle or tags that arrive while
//!   a session plays apply to its next move.
//! - **Deliberate play re-admits** a hidden title to Continue Watching.
//! - **Volume** persists as setting `player_volume`, clamped 0–130.
//!
//! # Contract for the mpv integration
//!
//! The mpv crate owns the clock and the decoder. It calls:
//!
//! - [`PlaybackSession::on_position`] on every `time-pos` property change
//!   (from mpv's events, not from a cached value);
//! - [`PlaybackSession::record_duration`] whenever it knows the `duration`
//!   — on the property change and/or on every tick (cheap: repeated values
//!   are not rewritten);
//! - [`PlaybackSession::tick`] from its 1 Hz (or faster) loop;
//! - [`PlaybackSession::advance_on_eof`] on `eof-reached`, and
//!   [`PlaybackSession::step`] for prev/next;
//! - [`PlaybackSession::close`] on teardown.
//!
//! **After every switch** ([`PlaybackSession::load`], `step`,
//! `advance_on_eof`) the session is *gated*: `tick`, `final_save`,
//! `record_duration` (and the drop-time save) are ignored until
//! `on_position` reports a position consistent with the new file — at or
//! below its resume point plus [`FRESH_POSITION_SLACK`]. Values the player
//! still holds for the previous file therefore never land on the new
//! episode. When the player already had the current file open before the
//! session answered (the app starts mpv on the press), the integration calls
//! [`PlaybackSession::adopt`] with that file's path; the gate then opens on
//! the first [`PlaybackSession::on_position_in`] from that same file, however
//! far past the resume point it has played. Once the gate opens, a watched/threshold decision additionally
//! needs a `record_duration` call made after the switch; until then
//! progress is saved but never completes the episode.
//!
//! Every method that writes does a short blocking SQLite write: call from
//! the player's threads, not the UI thread. Dropping a session without
//! [`PlaybackSession::close`] saves the last known position (best effort,
//! a blocking write of up to SQLite's 5 s busy timeout).

use crate::db;
use crate::events::CoreEvent;
use crate::library::Library;
use crate::{Error, Result};
use std::path::Path;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

const WRITE_INTERVAL: Duration = Duration::from_secs(1);
/// The setting that makes next / previous pass over filler and recap episodes.
pub const SKIP_FILLER: &str = "skip_filler";
const EOF_GUARD: Duration = Duration::from_secs(5);
/// After a switch, the first position at or below `resume + this` opens
/// the gate (see the module docs).
pub const FRESH_POSITION_SLACK: Duration = Duration::from_secs(5);

/// One playable file of the current title.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct PlaylistEntry {
    pub episode_id: i64,
    pub season: i64,
    #[serde(serialize_with = "crate::types::ser_num")]
    pub episode_number: f64,
    /// The last episode a multi-episode file holds (`Velmora - 07-08.mkv`), if any.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub episode_end: Option<f64>,
    pub file_name: String,
    pub file_path: String,
    /// See [`crate::Episode::display_title`].
    pub display_title: String,
}

/// What a progress write did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProgressOutcome {
    /// Position stored (integer ms) with a fresh `last_played_at`.
    Saved { position_ms: i64 },
    /// Threshold reached: episode marked watched and its position reset.
    /// `title_completed` is true when this write finished the title.
    Completed { title_completed: bool },
}

/// The file to hand to mpv, and where to start it.
#[derive(Debug, Clone, PartialEq)]
pub struct LoadedEpisode {
    pub index: usize,
    pub entry: PlaylistEntry,
    /// Seek target in seconds, `None` to start from the beginning.
    pub resume_seconds: Option<f64>,
}

/// Waiting for the player to report the newly loaded file.
#[derive(Debug, Clone, Copy)]
struct Gate {
    resume_ms: i64,
    /// The player already has this file open (see [`PlaybackSession::adopt`]): any position
    /// from it is fresh.
    adopted: bool,
}

/// Paths compared the way Windows does: separators and case don't matter.
fn same_path(a: &str, b: &str) -> bool {
    let n = |p: &str| p.replace('\\', "/").to_lowercase();
    n(a) == n(b)
}

/// One playback session over a title's playlist. Create with
/// [`Library::start_playback`]. While it lives, [`Library::is_playing`] is
/// true and no other session can start. [`PlaybackSession::close`] ends it
/// with a final save; dropping it saves the last known position.
pub struct PlaybackSession {
    lib: Library,
    title_id: i64,
    title_name: String,
    playlist: Vec<PlaylistEntry>,
    index: usize,
    threshold: f64,
    trigger_ms: i64,
    start_position_ms: i64,
    last_write: Option<Instant>,
    advancing_until: Option<Instant>,
    gate: Option<Gate>,
    /// a duration was reported for the current file (always true for the
    /// session's first file)
    duration_fresh: bool,
    recorded_duration_ms: Option<i64>,
    last_position_s: f64,
    last_duration_s: f64,
    /// Where the current file's ending song starts (s), from its chapters (`set_ending`).
    ending_s: Option<f64>,
    last_save_error: Option<Error>,
    closed: bool,
}

/// The episodes of a file that holds several ("E01-E02"): the file has a row per episode, and
/// only the first, which carries the whole range, shows and plays. Fed rows in order (season,
/// number), [`covered`](Self::covered) says which rows a file's earlier row already holds.
#[derive(Default)]
pub(crate) struct FileSpans(std::collections::HashMap<String, (i64, f64, f64)>);

impl FileSpans {
    pub(crate) fn covered(&mut self, path: &str, season: i64, number: f64, end: Option<f64>) -> bool {
        let key = crate::parser::normalize_path(path);
        if let Some(&(s, lo, hi)) = self.0.get(&key) {
            if s == season && number > lo && number <= hi {
                return true;
            }
        }
        self.0.insert(key, (season, number, end.unwrap_or(number).max(number)));
        false
    }
}

/// Where an episode counts as watched, in ms of `dur_ms`: the ending song's start (`ending_ms`,
/// when a chapter marks it in the episode's last 40 %), else the start of its last 2½ minutes
/// (the last 15 % of a short), and never later than `threshold` of it. Stopping at the
/// credits, as most people do, finishes an episode.
pub fn watched_point_ms(dur_ms: f64, threshold: f64, ending_ms: Option<f64>) -> f64 {
    let tail = dur_ms - (150_000.0_f64).min(dur_ms * 0.15);
    let ending = ending_ms.filter(|e| *e >= dur_ms * 0.6 && *e < dur_ms).unwrap_or(f64::INFINITY);
    (dur_ms * threshold).min(tail).min(ending)
}

fn file_name_of(path: &str) -> String {
    Path::new(path)
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// Releases the single-session slot if `start_playback` fails half-way.
struct SlotGuard<'a>(&'a Library, bool);

impl Drop for SlotGuard<'_> {
    fn drop(&mut self) {
        if !self.1 {
            self.0.inner.active_sessions.fetch_sub(1, Ordering::SeqCst);
        }
    }
}

impl Library {
    /// (watched threshold as a fraction, resume trigger in ms), clamped to
    /// 50–100 % and ≥ 0 s.
    fn thresholds(&self) -> (f64, i64) {
        let (pct, trigger) = crate::library::clamped_thresholds(self.db());
        (pct as f64 / 100.0, trigger * 1000)
    }

    /// Build a playback session starting at `episode_id`: validates the
    /// file, builds the playlist, reads the watched threshold / resume
    /// trigger, and re-admits the title to Continue Watching.
    ///
    /// Refused with [`Error::Busy`]`("already-running")` while another
    /// session is alive.
    pub fn start_playback(&self, episode_id: i64) -> Result<PlaybackSession> {
        if self
            .inner
            .active_sessions
            .compare_exchange(0, 1, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            return Err(Error::Busy("already-running".into()));
        }
        let mut slot = SlotGuard(self, false);
        let conn = self.db().conn()?;
        let ep: (i64, String, i64, i64) = conn
            .query_row(
                "SELECT title_id, file_path, missing, position_ms FROM episodes WHERE id = ?1",
                [episode_id],
                |r| {
                    Ok((
                        r.get(0)?,
                        r.get(1)?,
                        r.get(2)?,
                        r.get::<_, Option<i64>>(3)?.unwrap_or(0),
                    ))
                },
            )
            .map_err(|_| Error::NotFound("episode not found".into()))?;
        let mut guard = crate::GuardCache::default();
        if guard.file_protected(Path::new(&ep.1)) {
            return Err(Error::Protected("file belongs to another app's data".into()));
        }
        if ep.2 != 0 || !Path::new(&ep.1).exists() {
            return Err(Error::FileMissing("file missing on disk".into()));
        }
        let title_name: String = conn
            .query_row("SELECT name FROM titles WHERE id = ?1", [ep.0], |r| {
                r.get(0)
            })
            .unwrap_or_default();
        let mut stmt = conn.prepare(
            "SELECT id, season, episode_number, file_path, episode_end, kind FROM episodes
             WHERE title_id = ?1 AND missing = 0 AND season >= 0 ORDER BY season ASC, episode_number ASC",
        )?;
        #[allow(clippy::type_complexity)]
        let rows: Vec<(i64, i64, f64, String, Option<f64>, Option<String>)> = stmt
            .query_map([ep.0], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)))?
            .flatten()
            .collect();
        drop(stmt);
        let mut rows = rows;
        if let Some(shift) = crate::online_titles::season_shift_for(&conn, ep.0) {
            for r in rows.iter_mut() {
                (r.1, r.2, r.4) = shift.apply(r.1, r.2, r.4, r.5.as_deref() == Some("oped"));
            }
            rows.sort_by(|a, b| (a.1, a.2).partial_cmp(&(b.1, b.2)).unwrap_or(std::cmp::Ordering::Equal));
        }
        let online = crate::online_titles::titles_for(&conn, ep.0);
        let mut start_index = 0usize;
        let mut playlist = Vec::new();
        // a file holding several episodes plays once, as its first row (the one the list shows)
        let mut spans = FileSpans::default();
        for (id, season, num, path, end, kind) in rows {
            if guard.file_protected(Path::new(&path)) || !Path::new(&path).exists() {
                continue; // missing-file filtering (legacy law)
            }
            if spans.covered(&path, season, num, end) {
                // the file's own entry, wherever it sits (an `E01.5` file may come between)
                if id == episode_id {
                    let key = crate::parser::normalize_path(&path);
                    start_index = playlist
                        .iter()
                        .rposition(|e: &PlaylistEntry| crate::parser::normalize_path(&e.file_path) == key)
                        .unwrap_or(playlist.len().saturating_sub(1));
                }
                continue;
            }
            if id == episode_id {
                start_index = playlist.len();
            }
            let file_name = file_name_of(&path);
            playlist.push(PlaylistEntry {
                episode_id: id,
                season,
                episode_number: num,
                episode_end: end,
                display_title: crate::episode_title::display_title_or(
                    &file_name,
                    &title_name,
                    season,
                    num,
                    end,
                    kind.as_deref(),
                    crate::online_titles::lookup(&online, season, num, end),
                ),
                file_name,
                file_path: path,
            });
        }
        if playlist.is_empty() {
            return Err(Error::FileMissing(
                "selected episode file is missing on disk".into(),
            ));
        }
        let (threshold, trigger_ms) = self.thresholds();
        // deliberate play re-admits the title to Continue Watching
        conn.execute(
            "UPDATE titles SET continue_hidden = 0 WHERE id = ?1",
            [ep.0],
        )?;
        slot.1 = true; // the session owns the slot now
        self.emit(CoreEvent::ContinueChanged);
        Ok(PlaybackSession {
            lib: self.clone(),
            title_id: ep.0,
            title_name,
            playlist,
            index: start_index,
            threshold,
            trigger_ms,
            start_position_ms: ep.3,
            last_write: None,
            advancing_until: None,
            gate: None,
            duration_fresh: true,
            recorded_duration_ms: None,
            last_position_s: 0.0,
            last_duration_s: 0.0,
            ending_s: None,
            last_save_error: None,
            closed: false,
        })
    }

    /// Stored resume position for an episode, or 0 when it is below the
    /// `resume_trigger_sec` threshold.
    pub fn resume_position_ms(&self, episode_id: i64) -> Result<i64> {
        let (_, trigger_ms) = self.thresholds();
        let pos = self.stored_position_ms(episode_id)?;
        Ok(if pos >= trigger_ms { pos } else { 0 })
    }

    fn stored_position_ms(&self, episode_id: i64) -> Result<i64> {
        let conn = self.db().conn()?;
        conn.query_row(
            "SELECT position_ms FROM episodes WHERE id = ?1",
            [episode_id],
            |r| r.get::<_, Option<i64>>(0).map(|v| v.unwrap_or(0)),
        )
        .map_err(|_| Error::NotFound("episode not found".into()))
    }

    /// One progress write under the Legacy contract, with the threshold
    /// from settings. `position_ms`/`duration_ms` may be fractional (mpv
    /// seconds × 1000); the stored value is truncated to integer ms.
    /// Returns `None` when nothing was written (position ≤ 0).
    pub fn record_progress(
        &self,
        episode_id: i64,
        position_ms: f64,
        duration_ms: f64,
    ) -> Result<Option<ProgressOutcome>> {
        let (threshold, _) = self.thresholds();
        self.progress_write(episode_id, None, None, position_ms, duration_ms, threshold, None)
    }

    /// Mark an episode completed exactly as crossing the watched threshold
    /// does (watched, position reset, title roll-up).
    pub fn mark_episode_completed(&self, episode_id: i64) -> Result<ProgressOutcome> {
        let conn = self.db().conn()?;
        let title_id: i64 = conn
            .query_row(
                "SELECT title_id FROM episodes WHERE id = ?1",
                [episode_id],
                |r| r.get(0),
            )
            .map_err(|_| Error::NotFound("episode not found".into()))?;
        self.complete_episode(&conn, episode_id, title_id)
    }

    /// Completion write. Events (and the title roll-up) happen only on the
    /// unwatched → watched transition; re-reaching the threshold of an
    /// already watched episode just keeps its position reset.
    fn complete_episode(
        &self,
        conn: &rusqlite::Connection,
        episode_id: i64,
        title_id: i64,
    ) -> Result<ProgressOutcome> {
        let changed = conn.execute(
            "UPDATE episodes SET watched = 1, watched_at = ?1, position_ms = 0
             WHERE id = ?2 AND watched = 0",
            rusqlite::params![db::now_iso(), episode_id],
        )?;
        if changed > 0 {
            crate::library::mirror_watched(conn, episode_id)?;
        }
        if changed == 0 {
            conn.execute(
                "UPDATE episodes SET position_ms = 0 WHERE id = ?1 AND position_ms != 0",
                [episode_id],
            )?;
            return Ok(ProgressOutcome::Completed {
                title_completed: false,
            });
        }
        let remaining: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM episodes WHERE title_id = ?1 AND watched = 0 AND missing = 0",
                [title_id],
                |r| r.get(0),
            )
            .unwrap_or(1);
        let title_completed = remaining == 0
            && conn.execute(
                "UPDATE titles SET watched = 1 WHERE id = ?1 AND watched = 0",
                [title_id],
            )? > 0;
        self.emit(CoreEvent::EpisodeCompleted {
            episode_id,
            title_id,
            title_completed,
        });
        self.emit(CoreEvent::TitleChanged { title_id });
        self.emit(CoreEvent::ContinueChanged);
        Ok(ProgressOutcome::Completed { title_completed })
    }

    // private, with two callers that pass the same seven values in the same order: a struct
    // only for them would add a type without making either call clearer
    #[allow(clippy::too_many_arguments)]
    fn progress_write(
        &self,
        episode_id: i64,
        title_id: Option<i64>,
        file_path: Option<&str>,
        pos_ms: f64,
        dur_ms: f64,
        threshold: f64,
        ending_ms: Option<f64>,
    ) -> Result<Option<ProgressOutcome>> {
        if pos_ms <= 0.0 || !pos_ms.is_finite() {
            return Ok(None);
        }
        let conn = self.db().conn()?;
        // a scan re-created the row under a new id while it played (a folder renamed): the
        // file finds it again, and its title with it
        let gone = file_path.is_some() && conn.query_row("SELECT 1 FROM episodes WHERE id = ?1", [episode_id], |_| Ok(())).is_err();
        let (episode_id, title_id) = match file_path.filter(|_| gone).and_then(|p| {
            conn.query_row(
                "SELECT id, title_id FROM episodes WHERE path_key = ?1 ORDER BY id LIMIT 1",
                [crate::parser::normalize_path(p)],
                |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)),
            )
            .ok()
        }) {
            Some((id, t)) => (id, Some(t)),
            None => (episode_id, title_id),
        };
        let title_id = match title_id {
            Some(t) => t,
            None => conn
                .query_row(
                    "SELECT title_id FROM episodes WHERE id = ?1",
                    [episode_id],
                    |r| r.get(0),
                )
                .map_err(|_| Error::NotFound("episode not found".into()))?,
        };
        let pos_ms = pos_ms as i64; // INTEGER ms contract
        if dur_ms > 0.0 && dur_ms.is_finite() && pos_ms as f64 >= watched_point_ms(dur_ms, threshold, ending_ms) {
            return self.complete_episode(&conn, episode_id, title_id).map(Some);
        }
        conn.execute(
            "UPDATE episodes SET position_ms = ?1, last_played_at = ?2 WHERE id = ?3",
            rusqlite::params![pos_ms, db::now_iso(), episode_id],
        )?;
        self.emit(CoreEvent::PlaybackProgress {
            episode_id,
            title_id,
            position_ms: pos_ms,
        });
        Ok(Some(ProgressOutcome::Saved {
            position_ms: pos_ms,
        }))
    }

    /// Store the player's duration when the episode has none yet, or when the stored one is off
    /// by more than 10 s (a wrong one carried from the old app was never corrected before).
    pub fn record_duration(&self, episode_id: i64, duration_ms: i64) -> Result<()> {
        if duration_ms <= 0 {
            return Ok(());
        }
        let conn = self.db().conn()?;
        conn.execute(
            "UPDATE episodes SET duration_ms = ?1 WHERE id = ?2 AND (duration_ms IS NULL OR duration_ms = 0 OR abs(duration_ms - ?1) > 10000)",
            rusqlite::params![duration_ms, episode_id],
        )?;
        Ok(())
    }

    /// Persisted player volume (0–130, default 100).
    pub fn volume(&self) -> i64 {
        self.db()
            .get_setting_i64("player_volume", 100)
            .clamp(0, 130)
    }

    /// Persist the player volume (clamped 0–130); returns the stored value.
    /// It applies across episodes and sessions.
    pub fn set_volume(&self, volume: i64) -> Result<i64> {
        let v = volume.clamp(0, 130);
        self.db()
            .set_setting_json("player_volume", &serde_json::Value::from(v))?;
        Ok(v)
    }
}

impl PlaybackSession {
    pub fn title_id(&self) -> i64 {
        self.title_id
    }

    pub fn title_name(&self) -> &str {
        &self.title_name
    }

    pub fn entries(&self) -> &[PlaylistEntry] {
        &self.playlist
    }

    pub fn index(&self) -> usize {
        self.index
    }

    pub fn count(&self) -> usize {
        self.playlist.len()
    }

    pub fn current(&self) -> &PlaylistEntry {
        &self.playlist[self.index]
    }

    pub fn has_prev(&self) -> bool {
        self.prev_index().is_some()
    }

    pub fn has_next(&self) -> bool {
        self.next_index().is_some()
    }

    /// The entry next plays: the one after the current, past any filler or recap the session
    /// skips (see the module docs); `None` at the end.
    pub fn next_index(&self) -> Option<usize> {
        self.after(self.index, &self.skipped())
    }

    /// The entry previous plays, past any filler or recap the session skips; `None` at the start.
    pub fn prev_index(&self) -> Option<usize> {
        self.before(self.index, &self.skipped())
    }

    /// [`prev_index`](Self::prev_index) and [`next_index`](Self::next_index) in one read of the
    /// setting and the tags.
    pub fn neighbours(&self) -> (Option<usize>, Option<usize>) {
        let skipped = self.skipped();
        (self.before(self.index, &skipped), self.after(self.index, &skipped))
    }

    /// The episodes next / previous pass over now: the title's filler and recap while the
    /// `skip_filler` setting is on, else none.
    fn skipped(&self) -> std::collections::HashSet<i64> {
        if !self.lib.db().get_setting_bool(SKIP_FILLER, false) {
            return Default::default();
        }
        self.lib.db().conn().map(|c| crate::library::filler_and_recap(&c, self.title_id)).unwrap_or_default()
    }

    fn after(&self, at: usize, skipped: &std::collections::HashSet<i64>) -> Option<usize> {
        (at + 1..self.playlist.len()).find(|&i| !skipped.contains(&self.playlist[i].episode_id))
    }

    fn before(&self, at: usize, skipped: &std::collections::HashSet<i64>) -> Option<usize> {
        (0..at).rev().find(|&i| !skipped.contains(&self.playlist[i].episode_id))
    }

    /// Watched threshold as a fraction (0.95 by default).
    pub fn watched_threshold(&self) -> f64 {
        self.threshold
    }

    pub fn resume_trigger_ms(&self) -> i64 {
        self.trigger_ms
    }

    /// Raw stored position of the starting episode when the session began
    /// (what `play_episode` reported as `resume_position_ms`).
    pub fn start_position_ms(&self) -> i64 {
        self.start_position_ms
    }

    /// True after a switch until the player reports the new file's position
    /// (see the module docs). While gated, progress is not written.
    pub fn awaiting_position(&self) -> bool {
        self.gate.is_some()
    }

    /// The most recent best-effort save that failed (final save before a
    /// switch, or the Continue re-admission), if any.
    pub fn last_save_error(&self) -> Option<&Error> {
        self.last_save_error.as_ref()
    }

    fn loaded_at(&self, index: usize) -> Result<LoadedEpisode> {
        let entry = self.playlist[index].clone();
        let pos = self.lib.stored_position_ms(entry.episode_id)?;
        Ok(LoadedEpisode {
            index,
            resume_seconds: if pos >= self.trigger_ms && pos > 0 {
                Some(pos as f64 / 1000.0)
            } else {
                None
            },
            entry,
        })
    }

    /// The file to play for the current index and its resume point
    /// (`load()` semantics, without re-admitting or resetting timers).
    pub fn current_load(&self) -> Result<LoadedEpisode> {
        self.loaded_at(self.index)
    }

    /// Switch to playlist `index` (`load()` semantics: resume lookup, write
    /// timer reset, Continue re-admission, then gated until the player
    /// reports the new file). Does not save the previous episode — use
    /// [`step`](Self::step) / [`advance_on_eof`](Self::advance_on_eof) for
    /// navigation. On error nothing changes (index, timers, gate).
    pub fn load(&mut self, index: usize) -> Result<LoadedEpisode> {
        if index >= self.playlist.len() {
            return Err(Error::Invalid("playlist index out of bounds".into()));
        }
        let loaded = self.loaded_at(index)?;
        // re-admission is best effort: never block the switch on it
        if let Err(e) = self.lib.db().conn().map_err(Error::from).and_then(|c| {
            c.execute(
                "UPDATE titles SET continue_hidden = 0 WHERE id = ?1",
                [self.title_id],
            )
            .map(|_| ())
            .map_err(Error::from)
        }) {
            self.last_save_error = Some(e);
        }
        // commit only after everything fallible succeeded
        self.index = index;
        self.last_write = None;
        self.gate = Some(Gate {
            resume_ms: loaded
                .resume_seconds
                .map(|s| (s * 1000.0) as i64)
                .unwrap_or(0),
            adopted: false,
        });
        self.duration_fresh = false;
        self.recorded_duration_ms = None;
        self.last_position_s = 0.0;
        self.last_duration_s = 0.0;
        self.ending_s = None;
        Ok(loaded)
    }

    /// Final save before a switch: best effort (kept in `last_save_error`).
    fn final_save_best_effort(&mut self, position_s: f64, duration_s: f64) {
        if let Err(e) = self.final_save(position_s, duration_s) {
            self.last_save_error = Some(e);
        }
    }

    /// Prev (`-1`) / next (`+1`), `delta` entries away, counting only the entries the session
    /// doesn't skip ([`next_index`](Self::next_index)). Out of bounds is a no-op returning
    /// `Ok(None)` (nothing saved). Otherwise the current episode gets a
    /// best-effort final save at (`position_s`, `duration_s`) before
    /// switching; an error means the new entry could not be loaded and the
    /// session stays where it was.
    pub fn step(
        &mut self,
        delta: i64,
        position_s: f64,
        duration_s: f64,
    ) -> Result<Option<LoadedEpisode>> {
        let skipped = self.skipped();
        let mut at = self.index;
        for _ in 0..delta.unsigned_abs() {
            let found = if delta < 0 { self.before(at, &skipped) } else { self.after(at, &skipped) };
            let Some(i) = found else {
                return Ok(None); // bounds law
            };
            at = i;
        }
        if at == self.index {
            return Ok(None);
        }
        self.final_save_best_effort(position_s, duration_s);
        self.load(at).map(Some)
    }

    /// The playlist index of an episode of the session.
    pub fn index_of(&self, episode_id: i64) -> Option<usize> {
        self.playlist.iter().position(|e| e.episode_id == episode_id)
    }

    /// Switch to `index` (an entry the player showed as previous or next, by [`index_of`](Self::index_of)):
    /// exactly that one, whatever skipping decides now. Final save first, as [`step`](Self::step);
    /// the current entry or out of bounds is a no-op returning `Ok(None)`.
    pub fn step_to(&mut self, index: usize, position_s: f64, duration_s: f64) -> Result<Option<LoadedEpisode>> {
        if index == self.index || index >= self.playlist.len() {
            return Ok(None);
        }
        self.final_save_best_effort(position_s, duration_s);
        self.load(index).map(Some)
    }

    /// Genuine end of file, going on to `index` (the entry the player showed as next):
    /// [`advance_on_eof`](Self::advance_on_eof) to exactly that one. `Ok(None)` for a duplicate
    /// EOF, the current entry or out of bounds.
    pub fn advance_on_eof_to(&mut self, index: usize, position_s: f64, duration_s: f64) -> Result<Option<LoadedEpisode>> {
        self.advance_at(Instant::now(), Some(index), position_s, duration_s)
    }

    /// Genuine end of file: final save, then load the next entry. Returns
    /// `None` at the end of the playlist or while a previous advance is
    /// still starting (duplicate EOF guard).
    pub fn advance_on_eof(
        &mut self,
        position_s: f64,
        duration_s: f64,
    ) -> Result<Option<LoadedEpisode>> {
        self.advance_on_eof_at(Instant::now(), position_s, duration_s)
    }

    pub fn advance_on_eof_at(
        &mut self,
        now: Instant,
        position_s: f64,
        duration_s: f64,
    ) -> Result<Option<LoadedEpisode>> {
        self.advance_at(now, None, position_s, duration_s)
    }

    /// End of file to `target`, else to [`next_index`](Self::next_index).
    fn advance_at(&mut self, now: Instant, target: Option<usize>, position_s: f64, duration_s: f64) -> Result<Option<LoadedEpisode>> {
        if let Some(until) = self.advancing_until {
            if now < until {
                return Ok(None);
            }
            self.advancing_until = None;
        }
        let next = match target {
            Some(i) => Some(i).filter(|&i| i != self.index && i < self.playlist.len()),
            None => self.next_index(),
        };
        let Some(next) = next else {
            return Ok(None);
        };
        // final save BEFORE switching rows (wrong-episode law), best effort
        self.final_save_best_effort(position_s, duration_s);
        let loaded = self.load(next)?;
        self.advancing_until = Some(now + EOF_GUARD);
        Ok(Some(loaded))
    }

    /// Feed mpv's `time-pos`: clears the EOF guard once the new file
    /// really plays (> 0.5 s) or the guard expired, and opens the
    /// post-switch gate when the position fits the new file.
    pub fn on_position(&mut self, position_s: f64) {
        self.on_position_at(Instant::now(), position_s)
    }

    pub fn on_position_at(&mut self, now: Instant, position_s: f64) {
        self.position_from(now, None, position_s)
    }

    /// The player already had the current file open when the session loaded it (a load started
    /// before the session existed, then adopted). Until the gate opens, a position reported
    /// through [`on_position_in`](Self::on_position_in) from `path` opens it whatever its
    /// value: mpv may have played on well past the resume point while the session started.
    /// Returns false (and changes nothing) when `path` isn't the current file or the session
    /// isn't waiting. The next switch (`load`, `step`, `advance_on_eof`) gates normally again.
    pub fn adopt(&mut self, path: &str) -> bool {
        match &mut self.gate {
            Some(g) if same_path(path, &self.playlist[self.index].file_path) => {
                g.adopted = true;
                true
            }
            _ => false,
        }
    }

    /// [`on_position`](Self::on_position) for a position the player reports for `path`: opens
    /// an [adopted](Self::adopt) gate when `path` is the current file.
    pub fn on_position_in(&mut self, path: &str, position_s: f64) {
        self.position_from(Instant::now(), Some(path), position_s)
    }

    pub fn on_position_in_at(&mut self, now: Instant, path: &str, position_s: f64) {
        self.position_from(now, Some(path), position_s)
    }

    fn position_from(&mut self, now: Instant, path: Option<&str>, position_s: f64) {
        if let Some(until) = self.advancing_until {
            if position_s > 0.5 || now > until {
                self.advancing_until = None;
            }
        }
        if !position_s.is_finite() || position_s < 0.0 {
            return;
        }
        if let Some(gate) = self.gate {
            let limit_ms = gate.resume_ms + FRESH_POSITION_SLACK.as_millis() as i64;
            let adopted = gate.adopted && path.is_some_and(|p| same_path(p, &self.playlist[self.index].file_path));
            if adopted || (position_s * 1000.0) as i64 <= limit_ms {
                self.gate = None;
            } else {
                return; // still the previous file's position
            }
        }
        self.last_position_s = position_s;
    }

    /// Store mpv's `duration` for the current episode if none is known, and
    /// mark the duration fresh for threshold decisions. Ignored while gated.
    pub fn record_duration(&mut self, duration_s: f64) -> Result<()> {
        if self.gate.is_some() || !(duration_s > 0.0 && duration_s.is_finite()) {
            return Ok(());
        }
        let ms = (duration_s * 1000.0) as i64;
        self.duration_fresh = true;
        self.last_duration_s = duration_s;
        if self.recorded_duration_ms == Some(ms) {
            return Ok(());
        }
        self.lib.record_duration(self.current().episode_id, ms)?;
        self.recorded_duration_ms = Some(ms);
        Ok(())
    }

    /// The 1 Hz progress writer. Call as often as you like (e.g. every
    /// 100 ms); it writes at most once per second, never while paused and
    /// never while gated after a switch.
    pub fn tick(
        &mut self,
        position_s: f64,
        duration_s: f64,
        paused: bool,
    ) -> Result<Option<ProgressOutcome>> {
        self.tick_at(Instant::now(), position_s, duration_s, paused)
    }

    pub fn tick_at(
        &mut self,
        now: Instant,
        position_s: f64,
        duration_s: f64,
        paused: bool,
    ) -> Result<Option<ProgressOutcome>> {
        if paused || self.gate.is_some() {
            return Ok(None);
        }
        self.note_position(position_s, duration_s);
        let due = match self.last_write {
            Some(t) => now.duration_since(t) >= WRITE_INTERVAL,
            None => true,
        };
        if !due {
            return Ok(None);
        }
        self.last_write = Some(now);
        self.write(position_s, duration_s)
    }

    fn note_position(&mut self, position_s: f64, duration_s: f64) {
        if position_s.is_finite() && position_s > 0.0 {
            self.last_position_s = position_s;
        }
        if duration_s.is_finite() && duration_s > 0.0 {
            self.last_duration_s = duration_s;
        }
    }

    /// Last-known-position save (before advance/close). No-op at position
    /// ≤ 0 and while gated after a switch.
    pub fn final_save(&self, position_s: f64, duration_s: f64) -> Result<Option<ProgressOutcome>> {
        if position_s <= 0.0 || self.gate.is_some() {
            return Ok(None);
        }
        self.write(position_s, duration_s)
    }

    fn write(&self, position_s: f64, duration_s: f64) -> Result<Option<ProgressOutcome>> {
        // no watched/threshold decision on a duration that may belong to
        // the previous file
        let duration_s = if self.duration_fresh { duration_s } else { 0.0 };
        self.lib.progress_write(
            self.current().episode_id,
            Some(self.title_id),
            Some(&self.current().file_path),
            position_s * 1000.0,
            duration_s * 1000.0,
            self.threshold,
            self.ending_s.filter(|_| self.duration_fresh).map(|e| e * 1000.0),
        )
    }

    /// Where the current file's ending song starts (seconds), from its chapters; cleared by
    /// every file switch, and ignored until the player has reported this file's position.
    pub fn set_ending(&mut self, ending_s: Option<f64>) {
        if !self.awaiting_position() {
            self.ending_s = ending_s.filter(|e| e.is_finite() && *e > 0.0);
        }
    }

    /// End the session with a final save of the current episode.
    pub fn close(mut self, position_s: f64, duration_s: f64) -> Result<Option<ProgressOutcome>> {
        let r = self.final_save(position_s, duration_s);
        self.closed = true;
        r
        // Drop ends the session
    }
}

impl Drop for PlaybackSession {
    fn drop(&mut self) {
        if !self.closed {
            // dropped without close(): keep the last known position (best
            // effort; a no-op while gated or at position 0)
            let _ = self.final_save(self.last_position_s, self.last_duration_s);
        }
        self.lib
            .inner
            .active_sessions
            .fetch_sub(1, Ordering::SeqCst);
        self.lib.emit(CoreEvent::TitleChanged {
            title_id: self.title_id,
        });
        self.lib.emit(CoreEvent::ContinueChanged);
    }
}
