//! The typed library service — port of the Tauri commands in the old
//! `lib.rs` (`get_library`, `get_title`, …) and of its setup code.
//!
//! # Threading contract (read this before calling from a UI thread)
//!
//! [`Library`] is `Clone + Send + Sync` (an `Arc` inside); clone it into
//! worker threads freely. Background work (scanner, watcher, thumbnails,
//! art backfill, periodic reconciliation) runs on engine-owned threads.
//!
//! **Non-blocking, safe on the UI thread** (in-memory, no I/O):
//! [`Library::subscribe`], [`Library::on_event`], [`Library::remove_listener`],
//! [`Library::scan_status`], [`Library::art_queue_status`],
//! [`Library::is_scanning`], [`Library::rescan`], [`Library::art_backfill`]
//! with `retry_missed = false`, [`Library::set_fullscreen`],
//! [`Library::data_dir`], [`Library::thumbs_dir`].
//!
//! **Everything else does blocking SQLite and/or filesystem I/O** and must
//! run off the UI thread. Reads are usually a few milliseconds, but a write
//! can wait up to SQLite's 5 s busy timeout while the scanner holds the
//! write lock, `get_title` stats one thumbnail per episode, and
//! [`Library::art_next`] performs network requests (seconds). The intended
//! pattern: the UI posts a request to its own worker thread, which calls
//! the method and sends the typed result back; [`crate::CoreEvent`]s say
//! when to refetch.
//!
//! # Lifetime and coexistence
//!
//! [`Library::shutdown`] signals every worker and joins its thread (the
//! scanner abandons a walk at the next folder, ffmpeg is killed, the
//! watcher wakes at once). It also runs when the last handle (including
//! every [`crate::PlaybackSession`]) is dropped, so that drop can block for
//! a moment.
//!
//! A library opened with `background_workers: true` holds an exclusive
//! lock on `<data_dir>/animerune.lock`. A second such open of the same data
//! dir — from another process or this one — fails with
//! [`crate::Error::Busy`]. Opens with `background_workers: false` take no
//! lock and can coexist with a running app (SQLite WAL handles concurrent
//! access); [`Library::migrate_legacy`] takes the lock for its duration.

use crate::backfill::ArtBackfill;
use crate::db::{self, Db, SharedDb};
use crate::events::{CoreEvent, EventBus, ListenerId};
use crate::scanner::Scanner;
use crate::thumbs::ThumbnailWorker;
use crate::types::*;
use crate::watcher::Watcher;
use crate::{Error, Result, APP_VERSION};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::Receiver;
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// The episode columns [`EpRow::read`] reads, in its order.
const EP_COLS: &str = "id, season, episode_number, episode_end, file_path, watched, position_ms, duration_ms, missing, kind, favorite, title_id";

/// One `episodes` row, as the details page and the episode tracker read it.
struct EpRow {
    id: i64,
    season: i64,
    number: f64,
    end: Option<f64>,
    path: String,
    watched: i64,
    pos: i64,
    dur: i64,
    missing: i64,
    kind: Option<String>,
    favorite: i64,
    title: i64,
}

impl EpRow {
    fn read(r: &rusqlite::Row) -> rusqlite::Result<EpRow> {
        Ok(EpRow {
            id: r.get(0)?,
            season: r.get(1)?,
            number: r.get(2)?,
            end: r.get(3)?,
            path: r.get(4)?,
            watched: r.get(5)?,
            pos: r.get::<_, Option<i64>>(6)?.unwrap_or(0),
            dur: r.get::<_, Option<i64>>(7)?.unwrap_or(0),
            missing: r.get(8)?,
            kind: r.get(9)?,
            favorite: r.get(10)?,
            title: r.get(11)?,
        })
    }

    fn counted(&self) -> crate::online_titles::CountEp {
        crate::online_titles::CountEp::new(self.season, self.number, self.end, self.missing != 0, self.kind.as_deref()).with_file(&self.path)
    }
}

/// A title's rows (season, number ascending) where its details page shows them: moved by its
/// season shift (see `online_titles::SeasonShift`), and a file holding several episodes
/// ("E01-E02", a row per episode) only once, as its first row, which carries the whole range.
fn place_rows(rows: &mut Vec<EpRow>, shift: Option<&crate::online_titles::SeasonShift>) {
    if let Some(shift) = shift {
        for r in rows.iter_mut() {
            (r.season, r.number, r.end) = shift.apply(r.season, r.number, r.end, r.kind.as_deref() == Some("oped"));
        }
        rows.sort_by(|a, b| (a.season, a.number).partial_cmp(&(b.season, b.number)).unwrap_or(std::cmp::Ordering::Equal));
    }
    // only a row with a range covers others (most titles have none: skip the path work)
    if rows.iter().any(|r| r.end.is_some_and(|e| e > r.number)) {
        let mut spans = crate::playback::FileSpans::default();
        rows.retain(|r| !spans.covered(&r.path, r.season, r.number, r.end));
    }
}

/// A title's rows as its details page lists them ([`place_rows`]).
fn title_rows(conn: &rusqlite::Connection, title_id: i64) -> Result<Vec<EpRow>> {
    let mut stmt = conn.prepare(&format!("SELECT {EP_COLS} FROM episodes WHERE title_id = ?1 AND season >= 0 ORDER BY season, episode_number"))?;
    let mut rows: Vec<EpRow> = stmt.query_map([title_id], EpRow::read)?.flatten().collect();
    drop(stmt);
    place_rows(&mut rows, crate::online_titles::season_shift_for(conn, title_id).as_ref());
    Ok(rows)
}

/// The ids of a title's episodes tagged filler or recap, as its details page tags them
/// ([`Episode::episode_type`], [`crate::episode_kinds::kinds_of`]), from its counts and rows
/// alone: no titles, synopses or thumbnails. Nothing marked: no episode rows read.
pub(crate) fn filler_and_recap(conn: &rusqlite::Connection, title_id: i64) -> std::collections::HashSet<i64> {
    let counts = crate::online_titles::title_counts(conn, title_id);
    let seasons: Vec<(i64, &crate::types::EpisodeCount)> = counts.seasons.iter().map(|(s, c, _)| (*s, c)).collect();
    if seasons.iter().map(|(_, c)| *c).chain(counts.whole.as_ref()).all(|c| c.kinds.is_empty()) {
        return Default::default();
    }
    let Ok(rows) = title_rows(conn, title_id) else { return Default::default() };
    let counted: Vec<crate::online_titles::CountEp> = rows.iter().map(EpRow::counted).collect();
    rows.iter()
        .zip(crate::episode_kinds::kinds_of(&seasons, counts.whole.as_ref(), &counted))
        .filter(|(_, k)| matches!(k.as_deref(), Some("filler" | "recap")))
        .map(|(r, _)| r.id)
        .collect()
}

/// [`Library::missing_counts`] on a connection: the library's episodes and counts in four
/// queries, each title's rows placed as [`Library::get_title`] places them.
fn missing_by_title(conn: &rusqlite::Connection) -> Result<std::collections::HashMap<i64, i64>> {
    let mut counts = crate::online_titles::all_counts(conn);
    if counts.is_empty() {
        return Ok(Default::default());
    }
    let shifts = crate::online_titles::all_season_shifts(conn);
    let mut stmt = conn.prepare(&format!(
        "SELECT {EP_COLS} FROM episodes WHERE season >= 0 ORDER BY title_id, season, episode_number"
    ))?;
    let mut by_title: std::collections::HashMap<i64, Vec<EpRow>> = Default::default();
    for r in stmt.query_map([], EpRow::read)?.flatten() {
        if counts.contains_key(&r.title) {
            by_title.entry(r.title).or_default().push(r);
        }
    }
    let mut out = std::collections::HashMap::new();
    for (title, tc) in counts.iter_mut() {
        let mut rows = by_title.remove(title).unwrap_or_default();
        place_rows(&mut rows, shifts.get(title));
        let eps: Vec<crate::online_titles::CountEp> = rows.iter().map(EpRow::counted).collect();
        let n = crate::online_titles::missing_total(tc, &eps);
        if n > 0 {
            out.insert(*title, n);
        }
    }
    Ok(out)
}

/// File in the data dir that a worker-running library locks exclusively.
pub const LOCK_FILE: &str = "animerune.lock";
/// How long [`Library::shutdown`] (and the last drop) waits for workers.
pub const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(30);

/// Options for [`Library::open_with`].
#[derive(Debug, Clone)]
pub struct OpenOptions {
    /// Start the background workers: thumbnail worker, art backfill, the
    /// folder watcher and, on a brand-new data dir, the first-run full scan.
    /// (The old app never started its watcher; AnimeRune does.)
    ///
    /// The watcher reacts to folder changes per `watch_react`, and
    /// reconciles with a full scan per `reconcile_cadence` while running.
    /// At startup it reconciles only when the last completed full scan is
    /// older than 24 h, never right after the first-run scan, and never
    /// while a full scan is already queued or running.
    ///
    /// Requires the data dir's exclusive lock (see the [module
    /// docs](crate::library)): a second worker-running open fails with
    /// [`crate::Error::Busy`].
    ///
    /// When false only the (idle) scanner thread runs, so `rescan()` still
    /// works, and no lock is taken; useful for tools, tests and
    /// [`Library::migrate_legacy`]. Default: true.
    pub background_workers: bool,
}

impl Default for OpenOptions {
    fn default() -> Self {
        Self {
            background_workers: true,
        }
    }
}

/// Defaults seeded into a new database (`default_settings` in the old app).
pub fn default_settings() -> Value {
    json!({
        "library_roots": [],
        "watched_threshold_pct": 95,
        "resume_trigger_sec": 30,
        "mpc_port": 13579,
        "mpc_path": "",
        "http_port": 8000,
        "art_fetch_enabled": true,
        "episode_titles_enabled": true,
        "intro_enabled": "on",
        "sticky_continue": true,
        "skip_filler": false,
        "reconcile_cadence": "24h",
        "watch_react": "quiet30m",
    })
}

/// "m:ss" / "h:mm:ss" resume label from milliseconds.
pub fn resume_label(ms: i64) -> String {
    let seconds = ms / 1000;
    let h = seconds / 3600;
    let m = (seconds % 3600) / 60;
    let s = seconds % 60;
    if h > 0 {
        format!("{}:{:02}:{:02}", h, m, s)
    } else {
        format!("{}:{:02}", m, s)
    }
}

pub(crate) struct Inner {
    pub(crate) data_dir: PathBuf,
    pub(crate) db: SharedDb,
    pub(crate) thumbs_dir: PathBuf,
    pub(crate) scanner: Arc<Scanner>,
    pub(crate) watcher: Option<Arc<Watcher>>,
    pub(crate) thumbs: Option<Arc<ThumbnailWorker>>,
    pub(crate) artback: Option<Arc<ArtBackfill>>,
    pub(crate) events: EventBus,
    pub(crate) active_sessions: AtomicUsize,
    pub(crate) fullscreen: AtomicBool,
    pub(crate) workers: bool,
    /// Exclusive data-dir lock (worker-running opens only); released on drop.
    _lock: Option<std::fs::File>,
    scanner_thread: parking_lot::Mutex<Option<JoinHandle<()>>>,
    /// `Some(all_joined)` once shutdown ran.
    shut_down: parking_lot::Mutex<Option<bool>>,
    rejected_roots: Vec<String>,
}

impl Inner {
    fn shutdown(&self, timeout: Duration) -> bool {
        let mut done = self.shut_down.lock();
        if let Some(all) = *done {
            return all;
        }
        if let Some(w) = &self.watcher {
            w.stop();
        }
        if let Some(t) = &self.thumbs {
            t.stop();
        }
        if let Some(a) = &self.artback {
            a.stop();
        }
        self.scanner.stop();
        let mut handles: Vec<JoinHandle<()>> = Vec::new();
        if let Some(w) = &self.watcher {
            handles.extend(w.take_threads());
        }
        handles.extend(self.thumbs.as_ref().and_then(|t| t.take_thread()));
        handles.extend(self.artback.as_ref().and_then(|a| a.take_thread()));
        handles.extend(self.scanner_thread.lock().take());
        let me = std::thread::current().id();
        let deadline = Instant::now() + timeout;
        let mut all = true;
        for h in handles {
            if h.thread().id() == me {
                // last handle dropped on a worker thread: it exits by itself
                continue;
            }
            while !h.is_finished() && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(10));
            }
            if h.is_finished() {
                let _ = h.join();
            } else {
                all = false; // detached; it stops at its next check
            }
        }
        *done = Some(all);
        all
    }
}

impl Drop for Inner {
    fn drop(&mut self) {
        // `_lock` is released when its File drops, after the workers stopped
        self.shutdown(SHUTDOWN_TIMEOUT);
    }
}

/// Try to take the data dir's exclusive lock. `Ok(None)` when another
/// handle holds it.
fn try_lock_data_dir(data_dir: &Path) -> Result<Option<std::fs::File>> {
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(data_dir.join(LOCK_FILE))
        .map_err(|e| Error::Storage(format!("lock file: {}", e)))?;
    match file.try_lock() {
        Ok(()) => Ok(Some(file)),
        Err(std::fs::TryLockError::WouldBlock) => Ok(None),
        Err(std::fs::TryLockError::Error(e)) => Err(Error::Storage(format!("lock file: {}", e))),
    }
}

fn busy_dir(data_dir: &Path) -> Error {
    Error::Busy(format!(
        "{} is in use by another AnimeRune instance (its background workers hold {})",
        data_dir.display(),
        LOCK_FILE
    ))
}

/// (watched threshold %, resume trigger s), clamped to 50–100 and ≥ 0.
pub(crate) fn clamped_thresholds(db: &Db) -> (i64, i64) {
    (
        db.get_setting_i64("watched_threshold_pct", 95).clamp(50, 100),
        db.get_setting_i64("resume_trigger_sec", 30).max(0),
    )
}

#[derive(Clone, Copy, PartialEq)]
enum SettingKind {
    Roots,
    Int,
    Str,
    Bool,
}

/// The typed settings `get_settings` surfaces, with their expected shapes.
const SETTING_KINDS: &[(&str, SettingKind)] = &[
    ("library_roots", SettingKind::Roots),
    ("watched_threshold_pct", SettingKind::Int),
    ("resume_trigger_sec", SettingKind::Int),
    ("mpc_port", SettingKind::Int),
    ("mpc_path", SettingKind::Str),
    ("http_port", SettingKind::Int),
    ("art_fetch_enabled", SettingKind::Bool),
    ("episode_titles_enabled", SettingKind::Bool),
    ("intro_enabled", SettingKind::Str),
    ("sticky_continue", SettingKind::Bool),
    ("skip_filler", SettingKind::Bool),
    ("reconcile_cadence", SettingKind::Str),
    ("watch_react", SettingKind::Str),
];

fn setting_kind(key: &str) -> Option<SettingKind> {
    SETTING_KINDS.iter().find(|(k, _)| *k == key).map(|(_, t)| *t)
}

fn as_whole_i64(v: &Value) -> Option<i64> {
    v.as_i64().or_else(|| {
        v.as_f64()
            .filter(|f| f.is_finite() && f.fract() == 0.0 && f.abs() < 9.0e15)
            .map(|f| f as i64)
    })
}

/// (value shown to the UI, stored value was malformed)
fn displayed_setting(raw: Option<String>, kind: SettingKind, default: &Value) -> (Value, bool) {
    let Some(raw) = raw else {
        return (default.clone(), false);
    };
    let Ok(v) = serde_json::from_str::<Value>(&raw) else {
        return (default.clone(), true);
    };
    match kind {
        SettingKind::Roots => match v.as_array() {
            Some(a) => {
                let strs: Vec<Value> = a.iter().filter(|x| x.is_string()).cloned().collect();
                let bad = strs.len() != a.len();
                (Value::Array(strs), bad)
            }
            None => (default.clone(), true),
        },
        SettingKind::Int => match as_whole_i64(&v) {
            Some(n) => (json!(n), false),
            None => (default.clone(), true),
        },
        SettingKind::Str if v.is_string() => (v, false),
        SettingKind::Bool if v.is_boolean() => (v, false),
        _ => (default.clone(), true),
    }
}

/// Handle to an open library. Cheap to clone; the background workers stop
/// when the last clone (and every [`crate::PlaybackSession`]) is dropped.
#[derive(Clone)]
pub struct Library {
    pub(crate) inner: Arc<Inner>,
}

fn seed_defaults(db: &Db) {
    if let Some(obj) = default_settings().as_object() {
        for (k, v) in obj {
            if db.get_setting_raw(k).is_none() {
                let _ = db.set_setting_json(k, v);
            }
        }
    }
}

#[cfg(windows)]
fn mtime_key(meta: &std::fs::Metadata) -> String {
    use std::os::windows::fs::MetadataExt;
    meta.last_write_time().to_string()
}

#[cfg(not(windows))]
fn mtime_key(meta: &std::fs::Metadata) -> String {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_nanos().to_string())
        .unwrap_or_else(|| "0".into())
}

impl Library {
    /// Open (creating if needed) the library in `data_dir` and start the
    /// background workers. Blocking (schema setup); call off the UI thread.
    pub fn open(data_dir: impl AsRef<Path>) -> Result<Library> {
        Self::open_with(data_dir, OpenOptions::default())
    }

    pub fn open_with(data_dir: impl AsRef<Path>, opts: OpenOptions) -> Result<Library> {
        let data_dir = data_dir.as_ref().to_path_buf();
        if crate::is_protected_path(&data_dir) {
            return Err(Error::Protected(format!(
                "{} belongs to another app; AnimeRune will not open it",
                data_dir.display()
            )));
        }
        let thumbs_dir = data_dir.join("thumbs");
        std::fs::create_dir_all(&thumbs_dir).map_err(|e| Error::Storage(e.to_string()))?;
        // the lock comes first: a second worker-running instance must not
        // touch anything
        let lock = if opts.background_workers {
            match try_lock_data_dir(&data_dir)? {
                Some(f) => Some(f),
                None => return Err(busy_dir(&data_dir)),
            }
        } else {
            None
        };
        let db = Db::new(data_dir.join("library.db"))?;
        seed_defaults(&db);
        let shared: SharedDb = Arc::new(db);
        // roots already stored are re-checked by the guard; rejected ones
        // are kept in the DB untouched but never scanned or watched
        let (_, rejected_roots) = crate::partition_roots(shared.get_library_roots());
        let events = EventBus::new();
        let (scanner, scanner_thread) = Scanner::start(shared.clone(), events.clone());

        let (mut watcher, mut thumbs, mut artback) = (None, None, None);
        if opts.background_workers {
            // same order as the old setup: scanner, thumbs, art backfill,
            // then the watcher
            thumbs = Some(ThumbnailWorker::start(
                shared.clone(),
                thumbs_dir.clone(),
                Some(scanner.clone()),
                events.clone(),
            ));
            let (ab, _kick) =
                crate::backfill::start(shared.clone(), thumbs_dir.clone(), events.clone());
            artback = Some(ab);
            // first-run full scan, decided BEFORE the watcher starts so its
            // startup reconciliation never follows it. (The old app also
            // auto-adopted a Legacy library here; that is deliberately
            // removed — migration is an explicit call only.)
            let first_run = shared.get_setting_raw("first_run_done").is_none();
            if first_run {
                let _ = shared.set_setting_json("first_run_done", &json!(true));
                scanner.enqueue_full("first_run");
            }
            watcher = Some(crate::watcher::start_with(
                shared.clone(),
                scanner.clone(),
                !first_run,
            ));
        }

        Ok(Library {
            inner: Arc::new(Inner {
                data_dir,
                db: shared,
                thumbs_dir,
                scanner,
                watcher,
                thumbs,
                artback,
                events,
                active_sessions: AtomicUsize::new(0),
                fullscreen: AtomicBool::new(false),
                workers: opts.background_workers,
                _lock: lock,
                scanner_thread: parking_lot::Mutex::new(Some(scanner_thread)),
                shut_down: parking_lot::Mutex::new(None),
                rejected_roots,
            }),
        })
    }

    /// Stop the background workers and join their threads (waits up to
    /// [`SHUTDOWN_TIMEOUT`]; returns false if a worker had to be left to
    /// finish on its own). Idempotent. Reads and writes keep working
    /// afterwards; scans, thumbnails and art no longer run. Also called when
    /// the last handle drops. Blocking: call off the UI thread.
    pub fn shutdown(&self) -> bool {
        self.inner.shutdown(SHUTDOWN_TIMEOUT)
    }

    /// Stored library roots the protected-directory guard rejected when the
    /// library was opened. They stay in the settings untouched but are
    /// never scanned or watched. Non-blocking.
    pub fn rejected_library_roots(&self) -> &[String] {
        &self.inner.rejected_roots
    }

    /// True when this handle runs the background workers. Non-blocking.
    pub fn has_background_workers(&self) -> bool {
        self.inner.workers
    }

    pub(crate) fn db(&self) -> &Db {
        &self.inner.db
    }

    pub(crate) fn emit(&self, ev: CoreEvent) {
        self.inner.events.emit(ev);
    }

    // -- events ----------------------------------------------------------

    /// Channel of [`CoreEvent`]s; poll with `try_recv` from the UI loop.
    pub fn subscribe(&self) -> Receiver<CoreEvent> {
        self.inner.events.subscribe()
    }

    /// Callback on every event, run on the emitting engine thread. Use it
    /// to wake the UI loop; do no real work inside.
    pub fn on_event(&self, f: impl Fn(&CoreEvent) + Send + Sync + 'static) -> ListenerId {
        self.inner.events.on_event(f)
    }

    pub fn remove_listener(&self, id: ListenerId) {
        self.inner.events.remove_listener(id)
    }

    /// The shared bus (for crates that want to emit or bridge events).
    pub fn events(&self) -> &EventBus {
        &self.inner.events
    }

    // -- paths -------------------------------------------------------------

    pub fn data_dir(&self) -> &Path {
        &self.inner.data_dir
    }

    pub fn thumbs_dir(&self) -> &Path {
        &self.inner.thumbs_dir
    }

    pub fn db_path(&self) -> &Path {
        &self.inner.db.path
    }

    fn file_version(path: &Path) -> Option<String> {
        std::fs::metadata(path).ok().map(|m| mtime_key(&m))
    }

    /// (url, absolute path) for a title poster given its `art_path` column.
    fn title_art(&self, id: i64, art_path: Option<&str>) -> (String, Option<String>) {
        let mut v = "0".to_string();
        let mut abs = None;
        if let Some(rel) = art_path {
            let full = self.inner.thumbs_dir.join(rel);
            if let Some(ver) = Self::file_version(&full) {
                v = ver;
                abs = Some(full.to_string_lossy().into_owned());
            }
        }
        (
            format!("http://althumb.localhost/title/{}?v={}", id, v),
            abs,
        )
    }

    /// (url, absolute path) for a title's banner given its `banner_path` column.
    fn title_banner(&self, id: i64, banner_path: Option<&str>) -> (String, Option<String>) {
        let mut v = "0".to_string();
        let mut abs = None;
        if let Some(rel) = banner_path {
            let full = self.inner.thumbs_dir.join(rel);
            if let Some(ver) = Self::file_version(&full) {
                v = ver;
                abs = Some(full.to_string_lossy().into_owned());
            }
        }
        (format!("http://althumb.localhost/banner/{}?v={}", id, v), abs)
    }

    /// (url, absolute path) for an episode thumbnail (webp, then jpg; an empty file, which
    /// ffmpeg once wrote and called done, is no still).
    fn episode_thumb(&self, id: i64) -> (String, Option<String>) {
        for ext in ["webp", "jpg"] {
            let p = self
                .inner
                .thumbs_dir
                .join("episode")
                .join(format!("{}.{}", id, ext));
            let written = std::fs::metadata(&p).is_ok_and(|m| m.len() > 0);
            if let Some(ver) = Self::file_version(&p).filter(|_| written) {
                return (
                    format!("http://althumb.localhost/episode/{}?v={}", id, ver),
                    Some(p.to_string_lossy().into_owned()),
                );
            }
        }
        (format!("http://althumb.localhost/episode/{}?v=0", id), None)
    }

    /// Absolute path of a title's poster file, if present.
    pub fn title_art_path(&self, title_id: i64) -> Result<Option<PathBuf>> {
        let conn = self.db().conn()?;
        let art: Option<String> = conn
            .query_row(
                "SELECT art_path FROM titles WHERE id = ?1",
                [title_id],
                |r| r.get(0),
            )
            .map_err(|_| Error::NotFound("title not found".into()))?;
        Ok(art
            .map(|p| self.inner.thumbs_dir.join(p))
            .filter(|p| p.is_file()))
    }

    /// Absolute path of an episode thumbnail, if present.
    pub fn episode_thumb_path(&self, episode_id: i64) -> Option<PathBuf> {
        self.episode_thumb(episode_id).1.map(PathBuf::from)
    }

    // -- library views -------------------------------------------------------

    fn scan_info(&self) -> ScanInfo {
        let scan = self.inner.scanner.status();
        ScanInfo {
            app_version: APP_VERSION.to_string(),
            running: scan.running,
            titles_found: scan.titles_found,
            episodes_indexed: scan.episodes_indexed,
        }
    }

    /// Poster wall: every title, name-sorted (case-insensitive).
    pub fn get_library(&self) -> Result<LibraryView> {
        let conn = self.db().conn()?;
        let mut stmt = conn.prepare(
            "SELECT t.id, t.name, t.watched,
                    SUM(CASE WHEN e.missing = 0 THEN 1 ELSE 0 END) AS episodes_total,
                    SUM(CASE WHEN e.missing = 0 THEN e.watched ELSE 0 END) AS episodes_watched,
                    SUM(e.favorite) AS favorite_count,
                    MAX(e.last_played_at) AS last_played_at,
                    t.art_path, t.banner_path,
                    SUM(CASE WHEN e.missing = 0 AND e.season > 0 THEN 1 ELSE 0 END) AS main_total,
                    SUM(CASE WHEN e.missing = 0 AND e.season > 0 THEN e.watched ELSE 0 END) AS main_watched,
                    EXISTS (SELECT 1 FROM online_season_map m WHERE m.title_id = t.id AND (m.airing = 1 OR m.count_airing = 1))
                      OR EXISTS (SELECT 1 FROM online_title_state o WHERE o.title_id = t.id AND o.count_airing = 1) AS airing,
                    t.celebrated_at, t.missing_hidden
             FROM titles t LEFT JOIN episodes e ON e.title_id = t.id
             GROUP BY t.id ORDER BY t.name COLLATE NOCASE",
        )?;
        let rows = stmt
            .query_map([], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, i64>(2)?,
                    r.get::<_, Option<i64>>(3)?.unwrap_or(0),
                    r.get::<_, Option<i64>>(4)?.unwrap_or(0),
                    r.get::<_, Option<i64>>(5)?.unwrap_or(0),
                    r.get::<_, Option<String>>(6)?,
                    r.get::<_, Option<String>>(7)?,
                    r.get::<_, Option<String>>(8)?,
                    r.get::<_, Option<i64>>(9)?.unwrap_or(0),
                    r.get::<_, Option<i64>>(10)?.unwrap_or(0),
                    r.get::<_, Option<i64>>(11)?.unwrap_or(0) != 0,
                    r.get::<_, Option<i64>>(12)?,
                    r.get::<_, i64>(13)? != 0,
                ))
            })?
            .flatten()
            .collect::<Vec<_>>();
        drop(stmt);
        // the episode tracker's gaps, for the Missing wall: a few milliseconds for the whole
        // library, so every refetch (scans and online-titles updates included) carries them fresh
        let missing = missing_by_title(&conn)?;
        let titles = rows
            .into_iter()
            .map(|(id, name, watched, total, watched_n, fav, last, art, banner, main_total, main_watched, airing, celebrated_at, missing_hidden)| {
                let progress_pct = if total > 0 {
                    (100 * watched_n / total).min(100)
                } else {
                    0
                };
                let (art_url, art_path) = self.title_art(id, art.as_deref());
                let (banner_url, banner_path) = self.title_banner(id, banner.as_deref());
                TitleCard {
                    id,
                    name,
                    art_url,
                    art_path,
                    banner_path,
                    banner_url,
                    watched: watched != 0,
                    favorite_count: fav,
                    episodes_total: total,
                    episodes_watched: watched_n,
                    main_total,
                    main_watched,
                    progress_pct,
                    last_played_at: last,
                    airing,
                    celebrated_at,
                    missing: missing.get(&id).copied().unwrap_or(0),
                    missing_hidden,
                }
            })
            .collect();
        Ok(LibraryView {
            titles,
            scan: self.scan_info(),
        })
    }

    /// Detail page: the title and all its episodes (season, number ascending).
    pub fn get_title(&self, title_id: i64) -> Result<TitleDetail> {
        let conn = self.db().conn()?;
        #[allow(clippy::type_complexity)]
        let title: (String, String, i64, Option<String>, Option<String>, Option<String>) = conn
            .query_row(
                "SELECT name, folder_path, watched, season_labels, art_path, banner_path FROM titles WHERE id = ?1",
                [title_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)),
            )
            .map_err(|_| Error::NotFound("title not found".into()))?;
        let rows = title_rows(&conn, title_id)?;
        let online = crate::online_titles::titles_for(&conn, title_id);
        let mut season_mappings = crate::online_titles::season_mappings(&conn, title_id);
        let mut title_count = crate::online_titles::title_count(&conn, title_id);
        let about = crate::about::title_about(&conn, title_id);
        let mut episodes: Vec<Episode> = rows
            .into_iter()
            .map(
                |EpRow { id, season, number: num, end, path: file_path, watched, pos, dur, missing, kind, favorite, .. }| {
                    let file_name = Path::new(&file_path)
                        .file_name()
                        .map(|s| s.to_string_lossy().into_owned())
                        .unwrap_or_default();
                    let progress_pct = if dur > 0 {
                        (100 * pos / dur).min(100)
                    } else {
                        0
                    };
                    let (thumb_url, thumb_path) = self.episode_thumb(id);
                    let display_title = crate::episode_title::display_title_or(
                        &file_name,
                        &title.0,
                        season,
                        num,
                        end,
                        kind.as_deref(),
                        crate::online_titles::lookup(&online, season, num, end),
                    );
                    Episode {
                        id,
                        season,
                        episode_number: num,
                        episode_end: end,
                        file_name,
                        file_path,
                        display_title,
                        watched: watched != 0,
                        position_ms: pos,
                        duration_ms: dur,
                        progress_pct,
                        resume_label: if pos > 0 {
                            Some(resume_label(pos))
                        } else {
                            None
                        },
                        thumb_url,
                        thumb_path,
                        missing: missing != 0,
                        kind,
                        favorite: favorite != 0,
                        episode_type: None,
                    }
                },
            )
            .collect();
        let counted: Vec<crate::online_titles::CountEp> = episodes.iter().map(Into::into).collect();
        crate::online_titles::finish_counts(&mut season_mappings, &mut title_count, &title.1, &counted);
        crate::episode_kinds::tag(&mut episodes, &season_mappings, title_count.as_ref(), &counted);
        let season_labels: BTreeMap<String, String> = title
            .3
            .and_then(|s| serde_json::from_str::<BTreeMap<String, Value>>(&s).ok())
            .map(|m| {
                m.into_iter()
                    .filter_map(|(k, v)| match v {
                        Value::String(s) => Some((k, s)),
                        Value::Null => None,
                        other => Some((k, other.to_string())),
                    })
                    .collect()
            })
            .unwrap_or_default();
        let (art_url, art_path) = self.title_art(title_id, title.4.as_deref());
        let (banner_url, banner_path) = self.title_banner(title_id, title.5.as_deref());
        Ok(TitleDetail {
            id: title_id,
            name: title.0,
            folder_path: title.1,
            watched: title.2 != 0,
            art_url,
            art_path,
            banner_path,
            banner_url,
            episodes,
            season_labels,
            season_mappings,
            title_count,
            about,
        })
    }

    /// Continue Watching: per title, the most recently played episode whose
    /// position is at least `resume_trigger_sec`; newest first, max 20;
    /// hidden titles and missing files excluded.
    pub fn get_continue(&self) -> Result<Vec<ContinueItem>> {
        let trigger_ms = clamped_thresholds(self.db()).1 * 1000;
        let conn = self.db().conn()?;
        let mut stmt = conn.prepare(
            "SELECT * FROM (
                SELECT e.id AS episode_id, e.season, e.episode_number,
                       e.position_ms, e.duration_ms, e.last_played_at,
                       t.id AS title_id, t.name AS title_name,
                       e.file_path, e.episode_end, e.kind, t.banner_path,
                       ROW_NUMBER() OVER (
                           PARTITION BY e.title_id
                           ORDER BY e.last_played_at DESC, e.episode_number DESC) AS rn
                FROM episodes e JOIN titles t ON t.id = e.title_id
                WHERE e.position_ms >= ?1 AND e.missing = 0 AND e.season >= 0 AND t.continue_hidden = 0
            ) WHERE rn = 1
            ORDER BY last_played_at DESC LIMIT 20",
        )?;
        let rows = stmt
            .query_map([trigger_ms], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, f64>(2)?,
                    r.get::<_, Option<i64>>(3)?.unwrap_or(0),
                    r.get::<_, Option<i64>>(4)?.unwrap_or(0),
                    r.get::<_, Option<String>>(5)?,
                    r.get::<_, i64>(6)?,
                    r.get::<_, String>(7)?,
                    r.get::<_, String>(8)?,
                    r.get::<_, Option<f64>>(9)?,
                    r.get::<_, Option<String>>(10)?,
                    r.get::<_, Option<String>>(11)?,
                ))
            })?
            .flatten()
            .collect::<Vec<_>>();
        drop(stmt);
        Ok(rows
            .into_iter()
            .map(
                |(ep_id, season, num, pos, dur, last, title_id, title_name, file_path, end, kind, banner)| {
                    let (season, num, end) = match crate::online_titles::season_shift_for(&conn, title_id) {
                        Some(shift) => shift.apply(season, num, end, kind.as_deref() == Some("oped")),
                        None => (season, num, end),
                    };
                    let (thumb_url, thumb_path) = self.episode_thumb(ep_id);
                    let (banner_url, banner_path) = self.title_banner(title_id, banner.as_deref());
                    let file_name = Path::new(&file_path).file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
                    let online = crate::online_titles::title_for(&conn, title_id, season, num, end);
                    let display_title =
                        crate::episode_title::display_title_or(&file_name, &title_name, season, num, end, kind.as_deref(), online.as_deref());
                    ContinueItem {
                        episode_id: ep_id,
                        title_id,
                        title_name,
                        season,
                        episode_number: num,
                        episode_end: end,
                        position_ms: pos,
                        duration_ms: dur,
                        resume_label: resume_label(pos),
                        thumb_url,
                        thumb_path,
                        last_played_at: last,
                        file_path,
                        display_title,
                        banner_path,
                        banner_url,
                    }
                },
            )
            .collect())
    }

    // -- status ----------------------------------------------------------------

    /// In-memory scanner status. Non-blocking.
    pub fn scan_status(&self) -> ScanStatusInfo {
        let scan = self.inner.scanner.status();
        ScanStatusInfo {
            app_version: APP_VERSION.to_string(),
            running: scan.running,
            titles_found: scan.titles_found,
            episodes_indexed: scan.episodes_indexed,
            last_error: scan.last_error,
            current_path: scan.current_path,
            heartbeat_at: scan.heartbeat_at,
            walk_error_count: scan.walk_error_count,
            walk_errors: scan.walk_errors,
        }
    }

    /// Non-blocking.
    pub fn is_scanning(&self) -> bool {
        self.inner.scanner.is_busy()
    }

    /// In-memory art backfill status. Non-blocking.
    pub fn art_queue_status(&self) -> ArtQueueStatus {
        match &self.inner.artback {
            Some(a) => {
                let st = a.status.lock();
                ArtQueueStatus {
                    running: st.running,
                    pending: st.pending,
                    matched: st.matched,
                    missed: st.missed,
                    current: st.current.clone(),
                    banner_pending: st.banner_pending,
                    titles_pending: st.titles_pending,
                }
            }
            None => ArtQueueStatus {
                running: false,
                pending: 0,
                matched: 0,
                missed: 0,
                current: None,
                banner_pending: 0,
                titles_pending: 0,
            },
        }
    }

    /// UI-reported fullscreen flag, echoed in [`Status`]. Non-blocking.
    pub fn set_fullscreen(&self, on: bool) {
        self.inner.fullscreen.store(on, Ordering::Relaxed);
    }

    /// True while any [`crate::PlaybackSession`] is alive. Non-blocking.
    pub fn is_playing(&self) -> bool {
        self.inner.active_sessions.load(Ordering::Relaxed) > 0
    }

    pub fn get_status(&self) -> Result<Status> {
        let conn = self.db().conn()?;
        let count = |sql: &str| -> i64 { conn.query_row(sql, [], |r| r.get(0)).unwrap_or(0) };
        let thumb_queue = ThumbQueueStatus {
            pending: count("SELECT COUNT(*) FROM thumb_jobs WHERE status IN ('pending','claimed')"),
            failed: count("SELECT COUNT(*) FROM thumb_jobs WHERE status = 'failed'"),
            worker_alive: self.inner.thumbs.is_some(),
            worker_error: self
                .inner
                .thumbs
                .as_ref()
                .and_then(|t| t.last_error.lock().clone()),
            titles_missing_art: count("SELECT COUNT(*) FROM titles WHERE art_path IS NULL"),
        };
        Ok(Status {
            scan: self.scan_status(),
            fullscreen: self.inner.fullscreen.load(Ordering::Relaxed),
            player: PlayerStatus {
                active: self.is_playing(),
            },
            art_queue: self.art_queue_status(),
            thumb_queue,
        })
    }

    // -- settings ----------------------------------------------------------------

    /// Displayed values of the typed settings, and the keys whose stored
    /// value is malformed (shown as the default, or for `library_roots` as
    /// its string entries).
    fn displayed_settings(&self) -> (serde_json::Map<String, Value>, Vec<String>) {
        let d = default_settings();
        let mut shown = serde_json::Map::new();
        let mut malformed = Vec::new();
        for (key, kind) in SETTING_KINDS {
            let (v, bad) = displayed_setting(self.db().get_setting_raw(key), *kind, &d[*key]);
            if bad {
                malformed.push(key.to_string());
            }
            shown.insert(key.to_string(), v);
        }
        (shown, malformed)
    }

    /// Persisted settings with defaults filled in. A stored value of the
    /// wrong type is shown as the default (listed in
    /// [`Settings::malformed`]) but left untouched in the database:
    /// [`Library::save_settings`] does not overwrite it unless the UI sends a
    /// different value. `watched_threshold_pct` is clamped to 50–100 and
    /// `resume_trigger_sec` to ≥ 0 (as playback uses them).
    pub fn get_settings(&self) -> Result<Settings> {
        let (shown, malformed) = self.displayed_settings();
        let get = |k: &str| shown.get(k).cloned().unwrap_or(Value::Null);
        let int = |k: &str| as_whole_i64(&get(k)).unwrap_or(0);
        let string = |k: &str| get(k).as_str().unwrap_or_default().to_string();
        let boolean = |k: &str| get(k).as_bool().unwrap_or(false);
        let conn = self.db().conn()?;
        let mut unparsed = Vec::new();
        if let Ok(mut stmt) = conn.prepare(
            "SELECT e.id, t.name, e.file_path FROM episodes e JOIN titles t ON t.id = e.title_id
             WHERE e.parse_confidence = 'low' ORDER BY t.name, e.file_path",
        ) {
            for row in stmt
                .query_map([], |r| {
                    Ok((
                        r.get::<_, i64>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                    ))
                })?
                .flatten()
            {
                unparsed.push(UnparsedFile {
                    episode_id: row.0,
                    title: row.1,
                    file: row.2,
                });
            }
        }
        let mut thumb_failures = Vec::new();
        if let Ok(mut stmt) = conn.prepare(
            "SELECT j.target_type, j.target_id, j.error, t.name, e.episode_number
             FROM thumb_jobs j
             LEFT JOIN episodes e ON e.id = j.target_id AND j.target_type = 'episode'
             LEFT JOIN titles t ON t.id = e.title_id
             WHERE j.status = 'failed' AND j.error IS NOT NULL
             ORDER BY j.updated_at DESC LIMIT 10",
        ) {
            for row in stmt
                .query_map([], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, i64>(1)?,
                        r.get::<_, Option<String>>(2)?,
                        r.get::<_, Option<String>>(3)?,
                        r.get::<_, Option<f64>>(4)?,
                    ))
                })?
                .flatten()
            {
                let target = match (&row.3, row.4) {
                    (Some(t), Some(ep)) => format!("{} — ep {}", t, format_episode_number(ep)),
                    (Some(t), None) => t.clone(),
                    _ => format!("{}/{}", row.0, row.1),
                };
                thumb_failures.push(ThumbFailure {
                    target,
                    error: row.2.unwrap_or_default(),
                });
            }
        }
        Ok(Settings {
            library_roots: serde_json::from_value(get("library_roots")).unwrap_or_default(),
            watched_threshold_pct: int("watched_threshold_pct").clamp(50, 100),
            resume_trigger_sec: int("resume_trigger_sec").max(0),
            mpc_port: int("mpc_port"),
            mpc_path: string("mpc_path"),
            http_port: int("http_port"),
            art_fetch_enabled: boolean("art_fetch_enabled"),
            episode_titles_enabled: boolean("episode_titles_enabled"),
            intro_enabled: string("intro_enabled"),
            sticky_continue: boolean("sticky_continue"),
            skip_filler: boolean("skip_filler"),
            reconcile_cadence: string("reconcile_cadence"),
            watch_react: string("watch_react"),
            unparsed,
            thumb_failures,
            malformed,
        })
    }

    /// Persist the given settings (only the `Some` fields).
    pub fn save_settings(&self, patch: &SettingsPatch) -> Result<()> {
        let v = serde_json::to_value(patch).map_err(|e| Error::Invalid(e.to_string()))?;
        self.save_settings_json(&v)
    }

    /// Untyped variant of [`Library::save_settings`]: every key of the JSON
    /// object is stored, with the old command's validation plus:
    /// - library roots that are, contain or are inside a protected app
    ///   directory are refused ([`Error::Protected`]);
    /// - known keys must have their type ([`Error::Invalid`]); `null` values
    ///   are skipped;
    /// - `watched_threshold_pct` is clamped to 50–100, `resume_trigger_sec`
    ///   to ≥ 0;
    /// - a key whose stored value is malformed is not overwritten with the
    ///   value `get_settings` displayed for it (the UI did not change it).
    pub fn save_settings_json(&self, body: &Value) -> Result<()> {
        let obj = body
            .as_object()
            .ok_or_else(|| Error::Invalid("settings body must be an object".into()))?;
        let check = |key: &str, allowed: &[&str], msg: &str| -> Result<()> {
            if let Some(v) = obj.get(key) {
                match v.as_str() {
                    Some(c) if allowed.contains(&c) => {}
                    Some(_) => return Err(Error::Invalid(msg.into())),
                    None if v.is_null() => {}
                    None => return Err(Error::Invalid(msg.into())),
                }
            }
            Ok(())
        };
        check(
            "reconcile_cadence",
            &["off", "1h", "6h", "24h"],
            "reconcile_cadence must be off/1h/6h/24h",
        )?;
        check(
            "watch_react",
            &["instant", "quiet30m", "manual"],
            "watch_react must be instant/quiet30m/manual",
        )?;
        check(
            "intro_enabled",
            &["on", "off"],
            "intro_enabled must be on/off",
        )?;
        if let Some(roots) = obj.get("library_roots") {
            let arr = roots
                .as_array()
                .ok_or_else(|| Error::Invalid("library_roots must be a list of folders".into()))?;
            for r in arr {
                let s = r.as_str().ok_or_else(|| {
                    Error::Invalid("library_roots must be a list of folders".into())
                })?;
                crate::check_library_root(Path::new(s))?;
            }
        }
        for (k, v) in obj {
            if v.is_null() {
                continue;
            }
            let ok = match setting_kind(k) {
                Some(SettingKind::Int) => as_whole_i64(v).is_some(),
                Some(SettingKind::Str) => v.is_string(),
                Some(SettingKind::Bool) => v.is_boolean(),
                _ => true,
            };
            if !ok {
                return Err(Error::Invalid(format!("{} has the wrong type", k)));
            }
        }
        let (shown, malformed) = self.displayed_settings();
        for (k, v) in obj {
            // computed, read-only surfaces of get_settings are never stored
            if k == "unparsed" || k == "thumb_failures" || k == "malformed" || v.is_null() {
                continue;
            }
            // never write the displayed default back over stored data the
            // UI could not show (and so did not change)
            if malformed.contains(k) && shown.get(k) == Some(v) {
                continue;
            }
            let v = match k.as_str() {
                "watched_threshold_pct" => json!(as_whole_i64(v).unwrap_or(95).clamp(50, 100)),
                "resume_trigger_sec" => json!(as_whole_i64(v).unwrap_or(30).max(0)),
                _ => v.clone(),
            };
            self.db().set_setting_json(k, &v)?;
        }
        self.emit(CoreEvent::SettingsChanged);
        Ok(())
    }

    // -- scanning / art ------------------------------------------------------------

    /// Queue a full rescan (single-flight: a no-op while one is queued).
    /// Non-blocking.
    pub fn rescan(&self) {
        self.inner.scanner.enqueue_full("button");
    }

    /// Kick the art backfill; with `retry_missed`, titles previously
    /// recorded as clean misses ('miss') or set aside after repeated
    /// download failures ('dlfail') are retried (one DB write).
    pub fn art_backfill(&self, retry_missed: bool) -> Result<()> {
        if retry_missed {
            let conn = self.db().conn()?;
            conn.execute(
                "UPDATE titles SET art_source = NULL WHERE art_source IN ('miss', 'dlfail')",
                [],
            )?;
            conn.execute(
                "UPDATE titles SET banner_source = NULL WHERE banner_source IN ('miss', 'dlfail')",
                [],
            )?;
        }
        if let Some(a) = &self.inner.artback {
            a.kick();
        }
        Ok(())
    }

    /// Look at every title's online episode titles and season mappings again soon (one DB
    /// write; the art backfill worker does the looking, after posters and banners).
    pub fn episode_titles_refresh(&self) -> Result<()> {
        let conn = self.db().conn()?;
        crate::online_titles::requeue_all(&conn)?;
        if let Some(a) = &self.inner.artback {
            a.kick();
        }
        Ok(())
    }

    /// How a title's seasons map to AniList / MyAnimeList (also on
    /// [`TitleDetail::season_mappings`]). Season ascending; empty until the episode-title job
    /// has looked at the title.
    pub fn season_mappings(&self, title_id: i64) -> Result<Vec<SeasonMapping>> {
        // owned and missing need the episodes: the detail page has them
        Ok(self.get_title(title_id)?.season_mappings)
    }

    /// Cover switcher: cycle to the next AniList candidate poster.
    /// **Network I/O — can take many seconds.**
    pub fn art_next(&self, title_id: i64) -> Result<ArtNextResult> {
        let conn = self.db().conn()?;
        let title: (String, i64, Option<i64>) = conn
            .query_row(
                "SELECT name, art_choice, anilist_pin FROM titles WHERE id = ?1",
                [title_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .map_err(|_| Error::NotFound("no such title".into()))?;
        // a pinned match keeps its own cover ("Fix this show"): cycling would show another
        // entry's art beside the pinned match
        if title.2.is_some() {
            return Ok(ArtNextResult { changed: false, reason: Some("pinned".into()), picked: None, of: None });
        }
        let finder = crate::artfinder::ArtFinder::new(self.inner.thumbs_dir.clone());
        let candidates = finder.search_candidates(&title.0);
        if candidates.is_empty() {
            return Ok(ArtNextResult {
                changed: false,
                reason: Some("no candidates found".into()),
                picked: None,
                of: None,
            });
        }
        let choice = (title.1 + 1) as usize;
        let choice = if choice >= candidates.len() {
            0
        } else {
            choice
        };
        let pick = &candidates[choice];
        let Some(rel) = finder.download(title_id, &pick.cover_url) else {
            return Ok(ArtNextResult {
                changed: false,
                reason: Some("download failed".into()),
                picked: None,
                of: None,
            });
        };
        conn.execute(
            "UPDATE titles SET art_path = ?1, art_source = 'anilist', art_choice = ?2 WHERE id = ?3",
            rusqlite::params![rel, choice as i64, title_id],
        )?;
        // the banner follows the chosen match (a wrong cover usually meant a wrong banner)
        let banner = pick.banner_url.as_deref().and_then(|u| finder.download_banner(title_id, u));
        match &banner {
            Some(b) => {
                conn.execute(
                    "UPDATE titles SET banner_path = ?1, banner_source = 'anilist' WHERE id = ?2",
                    rusqlite::params![b, title_id],
                )?;
            }
            // no banner for this match, or its download failed: the old match's banner goes
            // (it isn't this poster's), and a failed one goes back to the banner queue
            None => {
                crate::artfinder::remove_banners(&self.inner.thumbs_dir, title_id, None);
                let source = if pick.banner_url.is_none() { Some("none") } else { None };
                conn.execute(
                    "UPDATE titles SET banner_path = NULL, banner_source = ?1 WHERE id = ?2",
                    rusqlite::params![source, title_id],
                )?;
            }
        }
        self.emit(CoreEvent::ArtUpdated { title_id });
        Ok(ArtNextResult {
            changed: true,
            reason: None,
            picked: Some(pick.title.clone()),
            of: Some(candidates.len()),
        })
    }

    // -- watch state -----------------------------------------------------------------

    fn title_of_episode(conn: &rusqlite::Connection, episode_id: i64) -> Result<i64> {
        conn.query_row(
            "SELECT title_id FROM episodes WHERE id = ?1",
            [episode_id],
            |r| r.get(0),
        )
        .map_err(|_| Error::NotFound("episode not found".into()))
    }

    /// Mark one episode watched/unwatched (resets its resume position).
    /// Marking the last unwatched episode also marks the title watched.
    pub fn set_episode_watched(&self, episode_id: i64, watched: bool) -> Result<()> {
        let conn = self.db().conn()?;
        let title_id = Self::title_of_episode(&conn, episode_id)?;
        if watched {
            conn.execute(
                "UPDATE episodes SET watched = 1, watched_at = ?1, position_ms = 0 WHERE id = ?2",
                rusqlite::params![db::now_iso(), episode_id],
            )?;
            mirror_watched(&conn, episode_id)?;
            let left: i64 = conn
                .query_row(
                    "SELECT COUNT(*) FROM episodes WHERE title_id = ?1 AND watched = 0 AND missing = 0",
                    [title_id],
                    |r| r.get(0),
                )
                .unwrap_or(1);
            if left == 0 {
                conn.execute("UPDATE titles SET watched = 1 WHERE id = ?1", [title_id])?;
            }
        } else {
            conn.execute(
                "UPDATE episodes SET watched = 0, watched_at = NULL, position_ms = 0 WHERE id = ?1",
                [episode_id],
            )?;
            mirror_watched(&conn, episode_id)?;
            // an episode left to watch: the show isn't watched any more (as the bulk reset does)
            conn.execute("UPDATE titles SET watched = 0 WHERE id = ?1", [title_id])?;
        }
        self.emit(CoreEvent::TitleChanged { title_id });
        self.emit(CoreEvent::ContinueChanged);
        Ok(())
    }

    pub fn set_episode_favorite(&self, episode_id: i64, favorite: bool) -> Result<()> {
        let conn = self.db().conn()?;
        let title_id = Self::title_of_episode(&conn, episode_id)?;
        conn.execute(
            "UPDATE episodes SET favorite = ?1 WHERE id = ?2",
            rusqlite::params![favorite as i64, episode_id],
        )?;
        self.emit(CoreEvent::TitleChanged { title_id });
        Ok(())
    }

    /// Bulk watched toggle for a whole title, or one season of it. The
    /// title flag is then recomputed (watched iff no unwatched, present
    /// episodes remain).
    pub fn set_title_watched_bulk(
        &self,
        title_id: i64,
        watched: bool,
        season: Option<i64>,
    ) -> Result<()> {
        let conn = self.db().conn()?;
        let exists: i64 = conn.query_row(
            "SELECT COUNT(*) FROM titles WHERE id = ?1",
            [title_id],
            |r| r.get(0),
        )?;
        if exists == 0 {
            return Err(Error::NotFound("title not found".into()));
        }
        let stamp = db::now_iso();
        // a season as shown: with a season shift, some of its files are stored under another
        if let (Some(s), Some(shift)) = (season, crate::online_titles::season_shift_for(&conn, title_id)) {
            let mut stmt = conn.prepare("SELECT id, season, episode_number, kind FROM episodes WHERE title_id = ?1")?;
            let ids: Vec<i64> = stmt
                .query_map([title_id], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?, r.get::<_, f64>(2)?, r.get::<_, Option<String>>(3)?)))?
                .flatten()
                .filter(|(_, season, n, kind)| shift.apply(*season, *n, None, kind.as_deref() == Some("oped")).0 == s)
                .map(|(id, ..)| id)
                .collect();
            drop(stmt);
            for id in ids {
                if watched {
                    conn.execute("UPDATE episodes SET watched = 1, watched_at = COALESCE(watched_at, ?2), position_ms = 0 WHERE id = ?1", rusqlite::params![id, stamp])?;
                } else {
                    conn.execute("UPDATE episodes SET watched = 0, watched_at = NULL, position_ms = 0 WHERE id = ?1", [id])?;
                }
            }
        } else {
            match (watched, season) {
                (true, Some(s)) => conn.execute(
                    "UPDATE episodes SET watched = 1, watched_at = COALESCE(watched_at, ?3), position_ms = 0
                     WHERE title_id = ?1 AND season = ?2",
                    rusqlite::params![title_id, s, stamp],
                )?,
                (true, None) => conn.execute(
                    "UPDATE episodes SET watched = 1, watched_at = COALESCE(watched_at, ?2), position_ms = 0 WHERE title_id = ?1",
                    rusqlite::params![title_id, stamp],
                )?,
                (false, Some(s)) => conn.execute(
                    "UPDATE episodes SET watched = 0, watched_at = NULL, position_ms = 0
                     WHERE title_id = ?1 AND season = ?2",
                    rusqlite::params![title_id, s],
                )?,
                (false, None) => conn.execute(
                    "UPDATE episodes SET watched = 0, watched_at = NULL, position_ms = 0 WHERE title_id = ?1",
                    rusqlite::params![title_id],
                )?,
            };
        }
        if !watched && season.is_none() {
            // the whole series reset: a fresh start, so finishing it again earns its finale again
            conn.execute("UPDATE titles SET celebrated_at = NULL WHERE id = ?1", [title_id])?;
        }
        let remaining: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM episodes WHERE watched = 0 AND missing = 0 AND title_id = ?1",
                [title_id],
                |r| r.get(0),
            )
            .unwrap_or(1);
        conn.execute(
            "UPDATE titles SET watched = ?1 WHERE id = ?2",
            rusqlite::params![(remaining == 0) as i64, title_id],
        )?;
        self.emit(CoreEvent::TitleChanged { title_id });
        self.emit(CoreEvent::ContinueChanged);
        Ok(())
    }

    /// Remember that the title's series-complete finale played, at `episodes` episodes: it
    /// plays once per title, again only after a whole-series reset or once the title has grown
    /// (a new season) and is finished again. No event: the app keeps its own copy in step.
    pub fn set_celebrated(&self, title_id: i64, episodes: i64) -> Result<()> {
        let conn = self.db().conn()?;
        conn.execute(
            "UPDATE titles SET celebrated_at = ?1 WHERE id = ?2",
            rusqlite::params![episodes, title_id],
        )?;
        Ok(())
    }

    /// The title's watch state as it is now, for [`restore_watch`](Self::restore_watch).
    pub fn watch_snapshot(&self, title_id: i64) -> Result<crate::types::WatchSnapshot> {
        let conn = self.db().conn()?;
        let (watched, celebrated_at) = conn
            .query_row("SELECT watched, celebrated_at FROM titles WHERE id = ?1", [title_id], |r| {
                Ok((r.get::<_, i64>(0)? != 0, r.get::<_, Option<i64>>(1)?))
            })
            .map_err(|_| Error::NotFound("title not found".into()))?;
        let mut stmt = conn.prepare("SELECT id, watched, watched_at, position_ms FROM episodes WHERE title_id = ?1")?;
        let episodes = stmt
            .query_map([title_id], |r| {
                Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)? != 0, r.get::<_, Option<String>>(2)?, r.get::<_, Option<i64>>(3)?.unwrap_or(0)))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(crate::types::WatchSnapshot { title_id, watched, celebrated_at, episodes })
    }

    /// Put a title's watch state back as [`watch_snapshot`](Self::watch_snapshot) took it
    /// (the Undo after a bulk change). Episodes gone since are skipped.
    pub fn restore_watch(&self, snap: &crate::types::WatchSnapshot) -> Result<()> {
        let conn = self.db().conn()?;
        let tx = conn.unchecked_transaction()?;
        for (id, watched, at, pos) in &snap.episodes {
            tx.execute(
                "UPDATE episodes SET watched = ?1, watched_at = ?2, position_ms = ?3 WHERE id = ?4",
                rusqlite::params![*watched as i64, at, pos, id],
            )?;
        }
        tx.execute(
            "UPDATE titles SET watched = ?1, celebrated_at = ?2 WHERE id = ?3",
            rusqlite::params![snap.watched as i64, snap.celebrated_at, snap.title_id],
        )?;
        tx.commit()?;
        self.emit(CoreEvent::TitleChanged { title_id: snap.title_id });
        self.emit(CoreEvent::ContinueChanged);
        Ok(())
    }

    /// Set only the title-level watched flag (episodes untouched).
    pub fn set_title_flag_watched(&self, title_id: i64, watched: bool) -> Result<()> {
        let conn = self.db().conn()?;
        conn.execute(
            "UPDATE titles SET watched = ?1 WHERE id = ?2",
            rusqlite::params![watched as i64, title_id],
        )?;
        self.emit(CoreEvent::TitleChanged { title_id });
        Ok(())
    }

    /// Hide a title from Continue Watching until it is deliberately played again.
    pub fn hide_continue(&self, title_id: i64) -> Result<()> {
        let conn = self.db().conn()?;
        conn.execute(
            "UPDATE titles SET continue_hidden = 1 WHERE id = ?1",
            [title_id],
        )?;
        self.emit(CoreEvent::ContinueChanged);
        Ok(())
    }

    /// Keep a title off the Missing wall (`hidden`), or list it there again. For gaps that are
    /// meant (a cut that skips filler) or false (a remaster counted against the original's
    /// total). Emits `TitleChanged`.
    pub fn set_missing_hidden(&self, title_id: i64, hidden: bool) -> Result<()> {
        let conn = self.db().conn()?;
        let n = conn.execute(
            "UPDATE titles SET missing_hidden = ?1 WHERE id = ?2",
            rusqlite::params![hidden as i64, title_id],
        )?;
        if n == 0 {
            return Err(Error::NotFound("title not found".into()));
        }
        self.emit(CoreEvent::TitleChanged { title_id });
        Ok(())
    }

    /// Every title's missing episodes (title id → count; titles missing none are left out), as
    /// [`get_title`](Self::get_title)'s counts sum them: gaps inside the seasons it has, aired
    /// episodes only while airing. One pass over the library's episodes, for the Missing wall.
    pub fn missing_counts(&self) -> Result<std::collections::HashMap<i64, i64>> {
        let conn = self.db().conn()?;
        missing_by_title(&conn)
    }

    // -- migration / info ----------------------------------------------------------------

    /// Inspect an explicit legacy data directory. There is no default
    /// location; protected app directories are refused without being touched.
    pub fn migration_probe(&self, legacy_dir: impl AsRef<Path>) -> Result<MigrationProbe> {
        let dir = legacy_dir.as_ref();
        if crate::overlaps_protected_path(dir) {
            return Err(Error::Protected(format!(
                "{} belongs to another app",
                dir.display()
            )));
        }
        Ok(MigrationProbe {
            legacy_dir: dir.to_string_lossy().into_owned(),
            legacy_db_exists: dir.join("library.db").exists(),
            legacy_thumbs_exists: dir.join("thumbs").is_dir(),
        })
    }

    /// Copy a legacy library (explicit directory) into this data dir. Never
    /// called automatically. Refuses when titles already exist unless
    /// `force`, which first wipes this data dir's `thumbs/`. Long-running
    /// (database + thumbnail copy).
    ///
    /// Refused with [`Error::Protected`] for a source that is, contains or
    /// is inside a protected app directory, and with [`Error::Busy`] unless
    /// this library was opened with `background_workers: false`, no
    /// playback session or scan is running, and no other instance holds the
    /// data dir's lock (which this call takes for its duration).
    pub fn migrate_legacy(
        &self,
        legacy_dir: impl AsRef<Path>,
        force: bool,
    ) -> Result<crate::migrate::MigrationReport> {
        let dir = legacy_dir.as_ref();
        if crate::overlaps_protected_path(dir)
            || crate::is_protected_path(&dir.join("library.db"))
            || crate::is_protected_path(&dir.join("thumbs"))
        {
            return Err(Error::Protected(format!(
                "{} belongs to another app",
                dir.display()
            )));
        }
        if self.inner.workers {
            return Err(Error::Busy(
                "migration replaces the live database: open the library with background_workers = false"
                    .into(),
            ));
        }
        if self.is_playing() || self.is_scanning() {
            return Err(Error::Busy(
                "migration refused while a playback session or scan is running".into(),
            ));
        }
        let Some(_lock) = try_lock_data_dir(&self.inner.data_dir)? else {
            return Err(busy_dir(&self.inner.data_dir));
        };
        if force && dir.join("library.db").is_file() {
            // a forced re-migration starts from an empty thumbnail cache
            let thumbs = &self.inner.thumbs_dir;
            if thumbs.exists() {
                std::fs::remove_dir_all(thumbs)
                    .map_err(|e| Error::Storage(format!("wipe thumbs: {}", e)))?;
            }
            std::fs::create_dir_all(thumbs)
                .map_err(|e| Error::Storage(format!("recreate thumbs: {}", e)))?;
        }
        let report = crate::migrate::migrate_from_legacy(
            dir,
            &self.inner.db.path,
            &self.inner.thumbs_dir,
            force,
        );
        if report.ok {
            self.emit(CoreEvent::LibraryChanged);
            self.emit(CoreEvent::ContinueChanged);
        }
        Ok(report)
    }

    pub fn get_app_info(&self) -> AppInfo {
        AppInfo {
            version: APP_VERSION.to_string(),
            db_path: self.inner.db.path.to_string_lossy().into_owned(),
            data_dir: self.inner.data_dir.to_string_lossy().into_owned(),
            thumbs_dir: self.inner.thumbs_dir.to_string_lossy().into_owned(),
        }
    }
}


/// The other rows of the same file (a file holding several episodes has a row per episode, and
/// only the first shows) take the watched state `episode_id` was just given, and no resume
/// point of their own.
pub(crate) fn mirror_watched(conn: &rusqlite::Connection, episode_id: i64) -> rusqlite::Result<usize> {
    conn.execute(
        "UPDATE episodes SET watched = s.watched, watched_at = s.watched_at, position_ms = 0
         FROM (SELECT title_id, path_key, watched, watched_at FROM episodes WHERE id = ?1) AS s
         WHERE episodes.title_id = s.title_id AND episodes.path_key = s.path_key AND episodes.id <> ?1",
        [episode_id],
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!(
            "anime_core_lib_{}_{}_{}",
            tag,
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn open_workers(dir: &Path) -> Library {
        Library::open_with(dir, OpenOptions { background_workers: true }).unwrap()
    }

    /// Wait until no full scan is queued or running, then a little longer
    /// for anything the watcher might still queue.
    fn settle(lib: &Library) -> Vec<String> {
        let deadline = Instant::now() + Duration::from_secs(20);
        while lib.inner.scanner.full_scan_pending() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        std::thread::sleep(Duration::from_millis(1500));
        while lib.inner.scanner.full_scan_pending() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        lib.inner.scanner.full_scan_history()
    }

    #[test]
    fn startup_reconcile_follows_the_last_completed_full_scan() {
        let root = temp("reconcile");
        // first run: exactly one full scan, no reconciliation behind it
        let lib = open_workers(&root);
        assert_eq!(settle(&lib), vec!["first_run".to_string()]);
        let done_at = lib
            .db()
            .get_setting_i64(crate::scanner::LAST_FULL_SCAN_KEY, 0);
        assert!(done_at > 0, "completion time persisted");
        drop(lib);

        // relaunch: the last completed full scan is recent → no scan at all
        let lib = open_workers(&root);
        assert_eq!(settle(&lib), Vec::<String>::new());
        // two days old → exactly one startup reconciliation
        lib.db()
            .set_setting_json(crate::scanner::LAST_FULL_SCAN_KEY, &json!(done_at - 2 * 86_400))
            .unwrap();
        drop(lib);
        let lib = open_workers(&root);
        assert_eq!(settle(&lib), vec!["reconciliation".to_string()]);
        drop(lib);
        let _ = std::fs::remove_dir_all(&root);
    }
}
