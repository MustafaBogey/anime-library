//! Folder Watcher — port of `watcher.py`: notify-based observers with
//! per-folder debounce, react temperaments (instant/quiet30m/manual),
//! cadence reconciliation, stale-pending drop after full scans.
//!
//! anime-core changes from the port:
//! - **Startup reconciliation** runs only when the last *completed* full
//!   scan (setting [`crate::scanner::LAST_FULL_SCAN_KEY`]) is older than
//!   24 h, never right after a first-run scan was queued, and never while a
//!   full scan is already queued or running.
//! - **Periodic reconciliation** follows `reconcile_cadence`, measured from
//!   the later of process start and the last completed full scan.
//! - **Stale pending events**: after a full scan completes, only folder
//!   events older than that scan's *start* are dropped.
//! - Protected app directories are never watched and their events ignored.
//! - [`Watcher::stop`] interrupts the 30 s root-sync wait immediately.
#![allow(dead_code)]

use crate::db::{Db, SharedDb};
use crate::scanner::{absolutize, monotonic, Scanner, LAST_FULL_SCAN_KEY};
use notify::event::{EventKind, ModifyKind};
use notify::{Event, RecursiveMode, Watcher as _};
use parking_lot::Mutex;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{RecvTimeoutError, Sender};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::Duration;

const ROOT_SYNC: Duration = Duration::from_secs(30);
/// Startup reconciliation only when the last completed full scan is older.
pub const STARTUP_RECONCILE_AFTER_SECS: i64 = 24 * 3600;

fn react_seconds(kind: &str) -> Option<f64> {
    match kind {
        "instant" => Some(5.0),
        "quiet30m" => Some(30.0 * 60.0),
        "manual" => None,
        _ => Some(30.0 * 60.0),
    }
}

fn cadence_minutes(kind: &str) -> Option<f64> {
    match kind {
        "off" => None,
        "1h" => Some(60.0),
        "6h" => Some(360.0),
        "24h" => Some(1440.0),
        _ => Some(60.0),
    }
}

/// Should the watcher queue a reconciliation scan at startup?
/// `now_unix` is seconds since the Unix epoch.
pub fn startup_reconcile_due(db: &Db, now_unix: i64) -> bool {
    if cadence_minutes(&db.get_setting_str("reconcile_cadence", "24h")).is_none() {
        return false;
    }
    if db.get_setting_bool("first_run_skip_reconcile", false) {
        return false;
    }
    match db.get_setting_json(LAST_FULL_SCAN_KEY).and_then(|v| v.as_i64()) {
        Some(at) => now_unix - at >= STARTUP_RECONCILE_AFTER_SECS,
        None => true,
    }
}

fn unix_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

enum Msg {
    Fs(notify::Result<Event>),
    Stop,
}

pub struct Watcher {
    db: SharedDb,
    scanner: Arc<Scanner>,
    /// folder → time of its latest structural event ([`monotonic`] seconds)
    pending: Mutex<HashMap<String, f64>>,
    stop: Arc<AtomicBool>,
    /// last reconciliation, or last completed full scan, whichever is later
    last_reconcile: Mutex<f64>,
    startup_reconcile: bool,
    msg_tx: Mutex<Option<Sender<Msg>>>,
    threads: Mutex<Vec<JoinHandle<()>>>,
}

/// Start the watcher (startup reconciliation allowed when due).
pub fn start(db: SharedDb, scanner: Arc<Scanner>) -> Arc<Watcher> {
    start_with(db, scanner, true)
}

/// Start the watcher. With `startup_reconcile = false` (a first-run scan
/// was just queued) no startup reconciliation is considered at all.
pub fn start_with(db: SharedDb, scanner: Arc<Scanner>, startup_reconcile: bool) -> Arc<Watcher> {
    let watcher = Watcher::new(db, scanner.clone(), startup_reconcile);

    // drop-stale hook: scanner calls it when a full scan completes
    let w2 = Arc::downgrade(&watcher);
    scanner.on_full_complete_at(move |started_at| {
        if let Some(w) = w2.upgrade() {
            w.drop_stale(started_at);
            *w.last_reconcile.lock() = monotonic();
        }
    });

    let (tx, rx) = std::sync::mpsc::channel::<Msg>();
    *watcher.msg_tx.lock() = Some(tx.clone());

    let w3 = watcher.clone();
    let loop_thread = std::thread::Builder::new()
        .name("watcher-loop".into())
        .spawn(move || w3.run_loop())
        .expect("watcher loop");

    let w4 = watcher.clone();
    let events_thread = std::thread::Builder::new()
        .name("watcher-events".into())
        .spawn(move || {
            let fs_tx = tx;
            let mut fs: notify::RecommendedWatcher =
                match notify::recommended_watcher(move |res: notify::Result<Event>| {
                    let _ = fs_tx.send(Msg::Fs(res));
                }) {
                    Ok(w) => w,
                    Err(_) => return,
                };
            let mut watched: HashSet<PathBuf> = HashSet::new();
            loop {
                if w4.stop.load(Ordering::SeqCst) {
                    return;
                }
                w4.refresh_roots(&mut fs, &mut watched);
                // drain events until the next root sync; Stop wakes us at once
                let deadline = std::time::Instant::now() + ROOT_SYNC;
                loop {
                    let left = deadline.saturating_duration_since(std::time::Instant::now());
                    match rx.recv_timeout(left) {
                        Ok(Msg::Stop) | Err(RecvTimeoutError::Disconnected) => return,
                        Ok(Msg::Fs(Ok(event))) => w4.handle_event(&event),
                        Ok(Msg::Fs(Err(_))) => {}
                        Err(RecvTimeoutError::Timeout) => break,
                    }
                    if w4.stop.load(Ordering::SeqCst) {
                        return;
                    }
                }
            }
        })
        .expect("watcher events thread");

    watcher.threads.lock().extend([loop_thread, events_thread]);
    watcher
}

impl Watcher {
    fn new(db: SharedDb, scanner: Arc<Scanner>, startup_reconcile: bool) -> Arc<Watcher> {
        Arc::new(Watcher {
            db,
            scanner,
            pending: Mutex::new(HashMap::new()),
            stop: Arc::new(AtomicBool::new(false)),
            last_reconcile: Mutex::new(monotonic()),
            startup_reconcile,
            msg_tx: Mutex::new(None),
            threads: Mutex::new(Vec::new()),
        })
    }

    /// Signal both threads to stop; the events thread wakes immediately.
    pub fn stop(&self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(tx) = self.msg_tx.lock().take() {
            let _ = tx.send(Msg::Stop);
        }
    }

    /// Take the thread handles (for joining after [`Watcher::stop`]).
    pub(crate) fn take_threads(&self) -> Vec<JoinHandle<()>> {
        std::mem::take(&mut *self.threads.lock())
    }

    fn handle_event(&self, event: &Event) {
        // structural events only — reads are noise
        let relevant = matches!(
            &event.kind,
            EventKind::Create(_) | EventKind::Remove(_) | EventKind::Modify(ModifyKind::Name(_))
        );
        if !relevant {
            return;
        }
        let now = monotonic();
        for path in &event.paths {
            // guard before any stat of the path
            if crate::is_protected_path(path) {
                continue;
            }
            let p = if path.is_dir() {
                path.clone()
            } else {
                path.parent().map(|p| p.to_path_buf()).unwrap_or_else(|| path.clone())
            };
            if crate::is_protected_path(&p) {
                continue;
            }
            self.pending
                .lock()
                .insert(p.to_string_lossy().into_owned(), now);
        }
    }

    /// A full scan that started at `started_at` has completed: events it
    /// already covered (older than its start) are dropped; later ones stay.
    fn drop_stale(&self, started_at: f64) {
        self.pending.lock().retain(|_, t| *t >= started_at);
    }

    fn refresh_roots(&self, fs: &mut notify::RecommendedWatcher, watched: &mut HashSet<PathBuf>) {
        let (ok, _rejected) = crate::partition_roots(self.db.get_library_roots());
        let want: HashSet<PathBuf> = ok
            .into_iter()
            .map(PathBuf::from)
            .filter(|p| p.is_dir())
            .collect();
        for gone in watched.difference(&want).cloned().collect::<Vec<_>>() {
            let _ = fs.unwatch(&gone);
            watched.remove(&gone);
        }
        for p in want {
            if !watched.contains(&p) && fs.watch(&p, RecursiveMode::Recursive).is_ok() {
                watched.insert(p);
            }
        }
    }

    fn sleep_unless_stopped(&self, d: Duration) {
        let end = std::time::Instant::now() + d;
        while !self.stop.load(Ordering::SeqCst) {
            let left = end.saturating_duration_since(std::time::Instant::now());
            if left.is_zero() {
                break;
            }
            std::thread::sleep(left.min(Duration::from_millis(100)));
        }
    }

    fn run_loop(&self) {
        if self.startup_reconcile && startup_reconcile_due(&self.db, unix_now()) {
            self.scanner.enqueue_full_if_idle("reconciliation");
        }
        *self.last_reconcile.lock() = monotonic();
        loop {
            if self.stop.load(Ordering::SeqCst) {
                break;
            }
            let now = monotonic();
            self.dispatch_debounced(now);
            let cadence = cadence_minutes(&self.db.get_setting_str("reconcile_cadence", "24h"));
            if let Some(c) = cadence {
                let since = *self.last_reconcile.lock();
                if now - since >= c * 60.0 && self.scanner.enqueue_full_if_idle("reconciliation") {
                    *self.last_reconcile.lock() = now;
                }
            }
            self.sleep_unless_stopped(Duration::from_millis(500));
        }
    }

    fn dispatch_debounced(&self, now: f64) {
        if self.scanner.is_busy() {
            return;
        }
        let react = react_seconds(&self.db.get_setting_str("watch_react", "quiet30m"));
        let mut pending = self.pending.lock();
        match react {
            None => {
                pending.clear();
            }
            Some(r) => {
                let due: Vec<String> = pending
                    .iter()
                    .filter(|(_, t)| now - **t >= r)
                    .map(|(p, _)| p.clone())
                    .collect();
                for p in &due {
                    pending.remove(p);
                }
                drop(pending);
                if due.is_empty() {
                    return;
                }
                let norm = |p: &str| -> String {
                    absolutize(Path::new(p))
                        .to_string_lossy()
                        .replace('\\', "/")
                        .trim_end_matches('/')
                        .to_lowercase()
                };
                let normalized: Vec<String> = due.iter().map(|p| norm(p)).collect();
                let keep: Vec<&String> = due
                    .iter()
                    .filter(|p| {
                        let n = norm(p);
                        !normalized
                            .iter()
                            .any(|other| other != &n && other.starts_with(&format!("{}/", n)))
                    })
                    .collect();
                for folder in keep {
                    self.scanner.enqueue_path(Path::new(folder), "watcher");
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use notify::event::CreateKind;

    fn temp(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!(
            "anime_core_watch_{}_{}_{}",
            tag,
            std::process::id(),
            monotonic().to_bits()
        ));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn setup(tag: &str) -> (PathBuf, SharedDb, Arc<Scanner>) {
        let root = temp(tag);
        let db: SharedDb = Arc::new(Db::new(root.join("t.db")).unwrap());
        let (scanner, _h) = Scanner::start(db.clone(), crate::events::EventBus::new());
        (root, db, scanner)
    }

    #[test]
    fn drop_stale_keeps_events_newer_than_the_scan_start() {
        let (root, db, scanner) = setup("stale");
        let w = Watcher::new(db, scanner.clone(), false);
        w.pending.lock().insert("old".into(), 100.0);
        w.pending.lock().insert("during".into(), 150.0);
        w.pending.lock().insert("after".into(), 200.0);
        w.drop_stale(150.0);
        let mut left: Vec<String> = w.pending.lock().keys().cloned().collect();
        left.sort();
        assert_eq!(left, vec!["after".to_string(), "during".to_string()]);
        scanner.stop();
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn startup_reconcile_only_when_last_full_scan_is_old() {
        let (root, db, scanner) = setup("due");
        let now = 2_000_000_000;
        assert!(startup_reconcile_due(&db, now), "never scanned → due");
        db.set_setting_json(LAST_FULL_SCAN_KEY, &serde_json::json!(now - 3600))
            .unwrap();
        assert!(!startup_reconcile_due(&db, now), "1 h old → not due");
        db.set_setting_json(LAST_FULL_SCAN_KEY, &serde_json::json!(now - 25 * 3600))
            .unwrap();
        assert!(startup_reconcile_due(&db, now), "25 h old → due");
        db.set_setting_json("reconcile_cadence", &serde_json::json!("off"))
            .unwrap();
        assert!(!startup_reconcile_due(&db, now), "cadence off");
        scanner.stop();
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn events_in_protected_dirs_are_ignored() {
        let (root, db, scanner) = setup("guard");
        let prot = root.join("FakeProtectedWatch");
        let open = root.join("media");
        std::fs::create_dir_all(prot.join("Show")).unwrap();
        std::fs::create_dir_all(open.join("Show")).unwrap();
        crate::add_protected_dir(&prot);
        let w = Watcher::new(db, scanner.clone(), false);
        let ev = Event::new(EventKind::Create(CreateKind::File))
            .add_path(prot.join("Show").join("ep01.mkv"))
            .add_path(open.join("Show").join("ep01.mkv"));
        w.handle_event(&ev);
        let keys: Vec<String> = w.pending.lock().keys().cloned().collect();
        assert_eq!(keys, vec![open.join("Show").to_string_lossy().into_owned()]);
        scanner.stop();
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn stop_interrupts_the_root_sync_wait() {
        let (root, db, scanner) = setup("stop");
        let w = start_with(db, scanner.clone(), false);
        std::thread::sleep(Duration::from_millis(300));
        let t = std::time::Instant::now();
        w.stop();
        for h in w.take_threads() {
            h.join().unwrap();
        }
        assert!(t.elapsed() < Duration::from_secs(3), "{:?}", t.elapsed());
        scanner.stop();
        let _ = std::fs::remove_dir_all(root);
    }
}
