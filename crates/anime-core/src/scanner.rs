//! Library scanner — Rust port of AnimeLibrary Legacy `scanner.py`.
//! Single-flight job queue, folder→title walk heuristic with all the
//! anchor rules (season folders, numbered collections, release-name
//! families, consensus seasons, mirror tabs), upserts that preserve
//! watch state, missing flagging and stale-title pruning.
#![allow(dead_code)]

use crate::db::{now_iso, SharedDb};
use crate::parser::*;
use fancy_regex::Regex;
use once_cell::sync::Lazy;
use parking_lot::Mutex;
use rusqlite::Connection;
use serde_json::json;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone)]
pub enum ScanJob {
    Full { trigger: String, enqueued_at: f64 },
    Path { path: PathBuf, trigger: String, enqueued_at: f64 },
    /// anime-core: one title folder walked again by the full scan's own rules (a folder season
    /// the user set, see [`Scanner::enqueue_title`]).
    Title { folder: PathBuf, enqueued_at: f64 },
}

#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct ScanStatus {
    pub running: bool,
    pub titles_found: i64,
    pub episodes_indexed: i64,
    pub last_scan_at: Option<String>,
    pub last_error: Option<String>,
    pub current_path: Option<String>,
    pub heartbeat_at: Option<String>,
    pub walk_error_count: i64,
    pub walk_errors: Vec<String>,
}


const STOPPED: &str = "scanner stopping";

/// Wall-clock seconds since the Unix epoch (the name is historical).
pub fn monotonic() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

/// Settings key holding the unix time (seconds) at which the last full scan
/// completed. Drives the watcher's startup-reconciliation decision.
pub const LAST_FULL_SCAN_KEY: &str = "last_full_scan_completed_at";

type FullDoneHook = Arc<dyn Fn(f64) + Send + Sync>;

pub struct Scanner {
    pub db: SharedDb,
    tx: Sender<ScanJob>,
    pub status: Arc<Mutex<ScanStatus>>,
    state: Arc<Mutex<ScannerState>>,
    on_full_complete: Arc<Mutex<Vec<FullDoneHook>>>,
    /// anime-core: UI notifications (scan started/progress/finished)
    events: crate::events::EventBus,
    last_progress_emit: Mutex<Option<std::time::Instant>>,
    /// anime-core: set by `stop`; walks check it and abort at the next folder
    stopping: AtomicBool,
    /// Triggers of the most recent full scans that started (newest last).
    full_history: Mutex<Vec<String>>,
}

struct ScannerState {
    /// A full job is in the channel and has not started yet.
    full_pending: bool,
    /// A full job is executing.
    full_running: bool,
    /// Start time of the last full scan that ran to completion: path jobs
    /// enqueued before it are superseded.
    last_full_started_at: f64,
    stop: bool,
}

impl Scanner {
    fn build(db: SharedDb, events: crate::events::EventBus, tx: Sender<ScanJob>) -> Self {
        Self {
            db,
            tx,
            status: Arc::new(Mutex::new(ScanStatus::default())),
            state: Arc::new(Mutex::new(ScannerState {
                full_pending: false,
                full_running: false,
                last_full_started_at: 0.0,
                stop: false,
            })),
            on_full_complete: Arc::new(Mutex::new(Vec::new())),
            events,
            last_progress_emit: Mutex::new(None),
            stopping: AtomicBool::new(false),
            full_history: Mutex::new(Vec::new()),
        }
    }

    /// Spawn the scanner thread; join the returned handle after
    /// [`Scanner::stop`].
    pub fn start(db: SharedDb, events: crate::events::EventBus) -> (Arc<Self>, JoinHandle<()>) {
        let (tx, rx): (Sender<ScanJob>, Receiver<ScanJob>) = channel();
        let scanner = Arc::new(Self::build(db, events, tx));
        let s2 = scanner.clone();
        let handle = std::thread::Builder::new()
            .name("scanner".into())
            .spawn(move || s2.run_loop(rx))
            .expect("scanner thread");
        (scanner, handle)
    }

    /// Called after every full scan that ran to completion.
    pub fn on_full_complete(&self, f: crate::AppHandleFn) {
        self.on_full_complete.lock().push(Arc::new(move |_| f()));
    }

    /// Like [`Scanner::on_full_complete`], with the finished scan's start
    /// time ([`monotonic`] seconds).
    pub fn on_full_complete_at(&self, f: impl Fn(f64) + Send + Sync + 'static) {
        self.on_full_complete.lock().push(Arc::new(f));
    }

    /// Queue a full scan. Single-flight: a no-op while one is queued and has
    /// not started. While one is *running*, one more is queued (the roots may
    /// have changed since it started).
    pub fn enqueue_full(&self, trigger: &str) {
        {
            let mut st = self.state.lock();
            if st.full_pending || st.stop {
                return;
            }
            st.full_pending = true;
        }
        let _ = self.tx.send(ScanJob::Full {
            trigger: trigger.to_string(),
            enqueued_at: monotonic(),
        });
    }

    /// Queue a full scan only when none is queued or running. Returns
    /// whether one was queued. Used for reconciliation.
    pub fn enqueue_full_if_idle(&self, trigger: &str) -> bool {
        {
            let mut st = self.state.lock();
            if st.full_pending || st.full_running || st.stop {
                return false;
            }
            st.full_pending = true;
        }
        let _ = self.tx.send(ScanJob::Full {
            trigger: trigger.to_string(),
            enqueued_at: monotonic(),
        });
        true
    }

    /// True while a full scan is queued or running.
    pub fn full_scan_pending(&self) -> bool {
        let st = self.state.lock();
        st.full_pending || st.full_running
    }

    pub fn enqueue_path(&self, path: &Path, trigger: &str) {
        let _ = self.tx.send(ScanJob::Path {
            path: path.to_path_buf(),
            trigger: trigger.to_string(),
            enqueued_at: monotonic(),
        });
    }

    /// Rescan one title's folder the way a full scan would (the same folder → title rules, so a
    /// folded multi-folder title stays folded), without walking the rest of the library. Used
    /// after a folder season changes. Non-blocking.
    pub fn enqueue_title(&self, folder: &Path) {
        let _ = self.tx.send(ScanJob::Title { folder: folder.to_path_buf(), enqueued_at: monotonic() });
    }

    /// Signal the thread to stop; a running walk aborts at its next folder.
    pub fn stop(&self) {
        self.stopping.store(true, Ordering::SeqCst);
        self.state.lock().stop = true;
        let _ = self.tx.send(ScanJob::Full {
            trigger: "shutdown".into(),
            enqueued_at: monotonic(),
        });
    }

    fn stopping(&self) -> bool {
        self.stopping.load(Ordering::Relaxed)
    }

    /// Triggers of the most recently started full scans, oldest first
    /// (at most 32).
    pub fn full_scan_history(&self) -> Vec<String> {
        self.full_history.lock().clone()
    }

    pub fn status(&self) -> ScanStatus {
        self.status.lock().clone()
    }

    pub fn is_busy(&self) -> bool {
        self.status.lock().running
    }

    /// Stored roots that pass the protected-directory guard and exist.
    /// Rejected roots are reported as walk errors and never touched.
    fn safe_roots(&self) -> Vec<PathBuf> {
        let (ok, rejected) = crate::partition_roots(self.db.get_library_roots());
        for r in rejected {
            self.note_walk_error(
                Path::new(&r),
                "skipped: is, contains or is inside a protected app directory",
            );
        }
        ok.into_iter()
            .map(PathBuf::from)
            .filter(|r| r.is_dir())
            // an empty library folder is most likely a drive or share not mounted (Linux leaves
            // the mount point behind): scanning it would mark every episode missing and prune
            // every title under it, watch history and all
            .filter(|r| {
                let any = std::fs::read_dir(r).is_ok_and(|mut d| d.next().is_some());
                if !any {
                    self.note_walk_error(r, "skipped: empty (a drive or share not mounted?)");
                }
                any
            })
            .collect()
    }

    fn run_loop(&self, rx: Receiver<ScanJob>) {
        loop {
            let job = match rx.recv_timeout(std::time::Duration::from_secs(1)) {
                Ok(j) => j,
                Err(_) => {
                    if self.state.lock().stop {
                        break;
                    }
                    continue;
                }
            };
            if self.state.lock().stop {
                break;
            }
            let full = matches!(job, ScanJob::Full { .. });
            if let Err(e) = self.execute(job) {
                self.status.lock().last_error = Some(e);
            }
            if self.stopping() {
                self.status.lock().running = false;
                break;
            }
            let finished = {
                let mut st = self.status.lock();
                st.running = false;
                crate::events::CoreEvent::ScanFinished {
                    full,
                    titles_found: st.titles_found,
                    episodes_indexed: st.episodes_indexed,
                    last_error: st.last_error.clone(),
                }
            };
            self.events.emit(finished);
            self.events.emit(crate::events::CoreEvent::LibraryChanged);
            self.events.emit(crate::events::CoreEvent::ContinueChanged);
        }
    }

    fn beat(&self, dir: &Path) {
        let progress = {
            let mut st = self.status.lock();
            st.current_path = Some(dir.to_string_lossy().into_owned());
            st.heartbeat_at = Some(now_iso());
            crate::events::CoreEvent::ScanProgress {
                titles_found: st.titles_found,
                episodes_indexed: st.episodes_indexed,
                current_path: st.current_path.clone(),
            }
        };
        // anime-core: throttled heartbeat event (<= 4/s)
        let due = {
            let mut last = self.last_progress_emit.lock();
            let now = std::time::Instant::now();
            match *last {
                Some(t) if now.duration_since(t) < std::time::Duration::from_millis(250) => false,
                _ => {
                    *last = Some(now);
                    true
                }
            }
        };
        if due {
            self.events.emit(progress);
        }
    }

    /// A folder entry's name, or `None` (noted as a walk error) when it isn't valid Unicode: such
    /// a name (an old Shift-JIS file on Linux) couldn't be stored and found again.
    fn entry_name(&self, ent: &std::fs::DirEntry) -> Option<String> {
        let name = ent.file_name();
        let s = name.to_str().map(str::to_string);
        if s.is_none() {
            self.note_walk_error(&ent.path(), "skipped: its name isn't valid Unicode, so it can't be stored and found again");
        }
        s
    }

    /// [`scan_title`](Self::scan_title) for the walk: one folder's failure is noted and the walk
    /// goes on with the next (a stop still ends it).
    fn scan_title_or_note(
        &self,
        folder: &Path,
        absorb: Option<Vec<String>>,
        labels: Option<HashMap<String, String>>,
    ) -> Result<(), String> {
        match self.scan_title(folder, absorb, labels) {
            Err(e) if e != STOPPED => {
                self.note_walk_error(folder, &e);
                Ok(())
            }
            r => r,
        }
    }

    fn note_walk_error(&self, path: &Path, err: &str) {
        let mut st = self.status.lock();
        st.walk_error_count += 1;
        st.walk_errors
            .push(format!("{}: {}", path.to_string_lossy(), err));
        if st.walk_errors.len() > 20 {
            let drop = st.walk_errors.len() - 20;
            st.walk_errors.drain(0..drop);
        }
    }

    /// Guard for every directory a walk is about to read.
    fn blocked(&self, dir: &Path) -> bool {
        if crate::is_protected_path(dir) {
            self.note_walk_error(dir, "skipped: protected app directory");
            return true;
        }
        false
    }

    fn scan_roots(&self, roots: &[PathBuf]) -> Result<(), String> {
        for root in roots {
            if self.stopping() {
                return Err(STOPPED.into());
            }
            if let Err(e) = self.scan_root(root) {
                if self.stopping() {
                    return Err(STOPPED.into());
                }
                self.status.lock().last_error =
                    Some(format!("{}: {}", root.to_string_lossy(), e));
            }
        }
        Ok(())
    }

    fn execute(&self, job: ScanJob) -> Result<(), String> {
        {
            let mut st = self.status.lock();
            st.running = true;
            st.titles_found = 0;
            st.episodes_indexed = 0;
            st.last_error = None;
            st.current_path = None;
            st.heartbeat_at = Some(now_iso());
            st.walk_error_count = 0;
            st.walk_errors.clear();
        }
        let (full, trigger) = match &job {
            ScanJob::Full { trigger, .. } => (true, trigger.clone()),
            ScanJob::Path { trigger, .. } => (false, trigger.clone()),
            ScanJob::Title { .. } => (false, "title".to_string()),
        };
        if full {
            let mut h = self.full_history.lock();
            h.push(trigger.clone());
            if h.len() > 32 {
                h.remove(0);
            }
        }
        self.events.emit(crate::events::CoreEvent::ScanStarted { full, trigger });
        match job {
            ScanJob::Full { .. } => {
                let started_at = monotonic();
                {
                    let mut st = self.state.lock();
                    st.full_pending = false;
                    st.full_running = true;
                }
                let result = (|| {
                    let existing = self.safe_roots();
                    self.scan_roots(&existing)?;
                    // a drive or share that dropped out during the walk: nothing under it is
                    // judged missing, or pruned, on this pass
                    let still = self.safe_roots();
                    let existing: Vec<PathBuf> = existing.into_iter().filter(|r| still.contains(r)).collect();
                    self.flag_missing(&existing);
                    self.carry_moved_state();
                    self.drop_gone_episodes(&existing);
                    self.prune_stale_titles(&existing);
                    Ok::<(), String>(())
                })();
                {
                    let mut st = self.state.lock();
                    st.full_running = false;
                    if result.is_ok() {
                        st.last_full_started_at = started_at;
                    }
                }
                result?;
                let _ = self.db.set_setting_json(
                    LAST_FULL_SCAN_KEY,
                    &json!(SystemTime::now()
                        .duration_since(UNIX_EPOCH)
                        .map(|d| d.as_secs() as i64)
                        .unwrap_or(0)),
                );
                let hooks: Vec<FullDoneHook> = self.on_full_complete.lock().clone();
                for f in hooks {
                    f(started_at);
                }
            }
            ScanJob::Path { path, enqueued_at, .. } => {
                if enqueued_at <= self.state.lock().last_full_started_at {
                    // superseded by a full scan that started after it and completed
                } else if self.folded_ancestor(&path).is_some() {
                    self.enqueue_full("watcher");
                } else if let Some(folder) = self.resolve_title_folder(&path) {
                    let base = strip_numbering(
                        folder
                            .file_name()
                            .map(|s| s.to_string_lossy().trim().to_lowercase())
                            .unwrap_or_default()
                            .as_str(),
                    );
                    if is_grouping_folder_name(&base) || is_year_folder(&base) {
                        let roots = self.safe_roots();
                        self.scan_roots(&roots)?;
                        let still = self.safe_roots();
                        let roots: Vec<PathBuf> = roots.into_iter().filter(|r| still.contains(r)).collect();
                        self.flag_missing(&roots);
                        self.carry_moved_state();
                        self.drop_gone_episodes(&roots);
                        self.prune_stale_titles(&roots);
                    } else {
                        self.scan_title(&folder, None, None)?;
                    }
                }
            }
            ScanJob::Title { folder, enqueued_at } => {
                // only inside a library root the guard accepts
                let key = normalize_path(&folder.to_string_lossy());
                let inside = self.safe_roots().iter().any(|r| {
                    let rk = normalize_path(&r.to_string_lossy());
                    key == rk || key.starts_with(&format!("{rk}/"))
                });
                if enqueued_at > self.state.lock().last_full_started_at && inside && folder.is_dir() {
                    self.scan_root(&folder)?;
                }
            }
        }
        self.status.lock().last_scan_at = Some(now_iso());
        Ok(())
    }

    // ------------------------------------------------------------------
    // Root walk
    // ------------------------------------------------------------------

    fn scan_root(&self, root: &Path) -> Result<(), String> {
        let roots_norm: HashSet<String> = self
            .db
            .get_library_roots()
            .iter()
            .map(|r| normalize_path(r))
            .collect();
        let mut stack = vec![root.to_path_buf()];
        // the folders reached through a symlink or junction, resolved: each is walked once
        let mut seen: HashSet<PathBuf> = std::fs::canonicalize(root).into_iter().collect();
        while let Some(dir) = stack.pop() {
            if self.stopping() {
                return Err(STOPPED.into());
            }
            if self.blocked(&dir) {
                continue;
            }
            self.beat(&dir);
            let at_root = roots_norm.contains(&normalize_path(&dir.to_string_lossy()));
            let entries = match std::fs::read_dir(&dir) {
                Ok(e) => e,
                Err(e) => {
                    self.note_walk_error(&dir, &e.to_string());
                    continue;
                }
            };
            let mut files: Vec<String> = Vec::new();
            let mut dirnames: Vec<String> = Vec::new();
            for ent in entries.flatten() {
                let Some(name) = self.entry_name(&ent) else { continue };
                match entry_type(&ent) {
                    Some((ft, linked)) if ft.is_dir() => {
                        if !linked || first_visit(&mut seen, &ent.path()) {
                            dirnames.push(name);
                        }
                    }
                    Some((ft, _)) if ft.is_file() => files.push(name),
                    _ => {}
                }
            }
            let direct: Vec<&String> = files.iter().filter(|f| is_video_extension(f)).collect();
            if !direct.is_empty() {
                let base = strip_numbering(
                    &dir
                        .file_name()
                        .map(|s| s.to_string_lossy().trim().to_lowercase())
                        .unwrap_or_default(),
                );
                if is_grouping_folder_name(&base) || is_year_folder(&base) {
                    let owned: Vec<String> = direct.into_iter().cloned().collect();
                    self.scan_loose_group(&dir, &owned);
                    // still descend into show folders
                    for d in &dirnames {
                        stack.push(dir.join(d));
                    }
                    continue;
                }
                let mut seasonish: Vec<String> = Vec::new();
                let mut others: Vec<String> = Vec::new();
                for child in &dirnames {
                    let child_path = dir.join(child);
                    if !subtree_has_video(&child_path) {
                        continue;
                    }
                    match season_from_folder(child) {
                        Some(_) => seasonish.push(child.clone()),
                        None => others.push(child.clone()),
                    }
                }
                if !others.is_empty() {
                    let core_others: Vec<String> = others
                        .iter()
                        .filter(|d| season_from_folder(d).is_none())
                        .cloned()
                        .collect();
                    let parent_name = dir
                        .file_name()
                        .map(|s| s.to_string_lossy().into_owned())
                        .unwrap_or_default();
                    let family = family_match(&core_others, &parent_name);
                    let all_seasonish = others
                        .iter()
                        .all(|d| season_from_release_name(d).is_some());
                    let consensus = consensus_seasons(&others, &parent_name);
                    if family || all_seasonish || consensus {
                        let absorb: Vec<String> =
                            seasonish.iter().chain(others.iter()).cloned().collect();
                        self.scan_title_or_note(&dir, Some(absorb), None)?;
                        continue;
                    }
                    // named sub-series tabs among DIRECT-layout leftovers
                    let tabworthy_direct: Vec<String> = others
                        .iter()
                        .filter(|d| {
                            let s = strip_group_tags(d);
                            !mostly_special_words(&s)
                                && !norm_name(&s).is_empty()
                                && !meta_folder_words().iter().any(|w| norm_name(&s).contains(w))
                        })
                        .cloned()
                        .collect();
                    if seasonish.len() >= 2 && !tabworthy_direct.is_empty() {
                        let mut labels: HashMap<String, String> = HashMap::new();
                        for d in &tabworthy_direct {
                            labels.insert(d.clone(), d.clone());
                        }
                        for d in &seasonish {
                            let b = strip_numbering(&d.trim().to_lowercase());
                            if season_from_folder(d) == Some(0)
                                && !generic_specials().contains(&b.as_str())
                                && !meta_folder_words()
                                    .iter()
                                    .any(|w| norm_name(&strip_group_tags(d)).contains(w))
                            {
                                labels.insert(d.clone(), d.clone());
                            }
                        }
                        let mut absorb_kids: Vec<String> = seasonish
                            .iter()
                            .chain(tabworthy_direct.iter())
                            .cloned()
                            .collect();
                        absorb_kids.sort();
                        absorb_kids.dedup();
                        self.scan_title_or_note(&dir, Some(absorb_kids), Some(labels))?;
                        for d in others {
                            if !tabworthy_direct.contains(&d) {
                                stack.push(dir.join(d));
                            }
                        }
                        continue;
                    }
                    self.scan_title_or_note(&dir, Some(seasonish.clone()), None)?;
                    for d in others {
                        stack.push(dir.join(d));
                    }
                } else {
                    self.scan_title_or_note(&dir, None, None)?;
                    // everything below belongs to this title
                }
                continue;
            }

            if is_year_folder(
                &dir.file_name()
                    .map(|s| s.to_string_lossy())
                    .unwrap_or_default(),
            ) {
                for d in &dirnames {
                    stack.push(dir.join(d));
                }
                continue;
            }

            let holders: Vec<String> = dirnames
                .iter()
                .filter(|d| subtree_has_video(&dir.join(d)))
                .cloned()
                .collect();
            let season_children: Vec<String> = holders
                .iter()
                .filter(|d| season_from_folder(d).is_some())
                .cloned()
                .collect();
            let parent_base = strip_numbering(
                &dir.file_name()
                    .map(|s| s.to_string_lossy().trim().to_lowercase())
                    .unwrap_or_default(),
            );
            // numbered-collection anchor
            if holders.len() >= 2
                && !at_root
                && !is_grouping_folder_name(&parent_base)
                && !is_year_folder(&parent_base)
                && holders.iter().all(|h| {
                    NUMBERED_ANCHOR_1.is_match(h.trim()).unwrap_or(false)
                        || NUMBERED_ANCHOR_2.is_match(h.trim()).unwrap_or(false)
                })
            {
                let prefix = shared_name_prefix(
                    &holders
                        .iter()
                        .map(|h| norm_name(&strip_numbering(&strip_group_tags(h))))
                        .collect::<Vec<_>>(),
                );
                if prefix.len() < 6 {
                    let mut sorted = holders.clone();
                    sorted.sort();
                    self.scan_title_or_note(&dir, Some(sorted), None)?;
                    continue;
                }
            }
            if !season_children.is_empty() && !at_root {
                let rest: Vec<String> = holders
                    .iter()
                    .filter(|d| !season_children.contains(d))
                    .cloned()
                    .collect();
                let parent_base_name = dir
                    .file_name()
                    .map(|s| s.to_string_lossy().into_owned())
                    .unwrap_or_default();
                let mut family = family_match(&rest, &parent_base_name);
                if !family
                    && rest.len() == 1
                    && !is_grouping_folder_name(&parent_base_name.trim().to_lowercase())
                {
                    let r0 = &rest[0];
                    let rn = norm_name(&strip_group_tags(r0));
                    let pn = norm_name(&parent_base_name);
                    if season_from_release_name(r0).is_some()
                        || (rn.starts_with(&pn) && rn.len() >= 4)
                        || (pn.len() >= 8 && rn.contains(&pn))
                    {
                        family = true;
                    }
                }
                if !family
                    && rest.len() >= 2
                    && !is_grouping_folder_name(&parent_base_name.trim().to_lowercase())
                    && consensus_seasons(&rest, &parent_base_name)
                {
                    family = true;
                }
                if family {
                    self.scan_title_or_note(&dir, Some(holders.clone()), None)?;
                } else if season_children.len() >= 2 {
                    let tabworthy: Vec<String> = rest
                        .iter()
                        .filter(|r| {
                            let s = strip_group_tags(r);
                            !mostly_special_words(&s)
                                && !norm_name(&s).is_empty()
                                && !meta_folder_words().iter().any(|w| norm_name(&s).contains(w))
                        })
                        .cloned()
                        .collect();
                    let mut labels: HashMap<String, String> = HashMap::new();
                    for r in &tabworthy {
                        labels.insert(r.clone(), r.clone());
                    }
                    for d in &season_children {
                        let b = strip_numbering(&d.trim().to_lowercase());
                        if season_from_folder(d) == Some(0)
                            && !generic_specials().contains(&b.as_str())
                            && !meta_folder_words()
                                .iter()
                                .any(|w| norm_name(&strip_group_tags(d)).contains(w))
                        {
                            labels.insert(d.clone(), d.clone());
                        }
                    }
                    if !labels.is_empty() {
                        let mut absorb_kids: Vec<String> = season_children
                            .iter()
                            .chain(tabworthy.iter())
                            .cloned()
                            .collect();
                        absorb_kids.sort();
                        absorb_kids.dedup();
                        self.scan_title_or_note(&dir, Some(absorb_kids), Some(labels))?;
                        for r in rest {
                            if !tabworthy.contains(&r) {
                                stack.push(dir.join(r));
                            }
                        }
                    } else {
                        self.scan_title_or_note(&dir, Some(season_children.clone()), None)?;
                        for r in rest {
                            stack.push(dir.join(r));
                        }
                    }
                } else {
                    self.scan_title_or_note(&dir, Some(season_children.clone()), None)?;
                    for r in rest {
                        stack.push(dir.join(r));
                    }
                }
                continue;
            }
            // consensus of release-named season folders (ALL requirement)
            let loose_children: Vec<String> = holders
                .iter()
                .filter(|d| season_from_release_name(d).is_some())
                .cloned()
                .collect();
            if holders.len() >= 2 && loose_children.len() == holders.len() && !at_root {
                self.scan_title_or_note(&dir, Some(holders.clone()), None)?;
                continue;
            }
            if !at_root {
                let parent_name = dir
                    .file_name()
                    .map(|s| s.to_string_lossy().into_owned())
                    .unwrap_or_default();
                if consensus_seasons(&holders, &parent_name) {
                    self.scan_title_or_note(&dir, Some(holders.clone()), None)?;
                    continue;
                }
            }
            // single-child absorb
            if holders.len() == 1
                && !at_root
                && !is_grouping_folder_name(&parent_base)
                && !is_year_folder(&parent_base)
            {
                self.scan_title_or_note(&dir, Some(holders.clone()), None)?;
                continue;
            }
            // shared-name anchor
            if !holders.is_empty() && !at_root {
                let core: Vec<String> = holders
                    .iter()
                    .filter(|h| season_from_folder(h).is_none())
                    .cloned()
                    .collect();
                let parent_name = dir
                    .file_name()
                    .map(|s| s.to_string_lossy().trim().to_lowercase())
                    .unwrap_or_default();
                let core_clean = core
                    .first()
                    .map(|c| norm_name(&strip_group_tags(c)))
                    .unwrap_or_default();
                let singleton = holders.len() == 1
                    && core.len() == 1
                    && core_clean.starts_with(&norm_name(&parent_name))
                    && core_clean.len() >= 4;
                let consensus = family_match(&core, &parent_name);
                if singleton || consensus {
                    self.scan_title_or_note(&dir, Some(holders.clone()), None)?;
                    continue;
                }
            }
            // grouping folder — descend
            for d in &dirnames {
                stack.push(dir.join(d));
            }
        }
        Ok(())
    }

    // ------------------------------------------------------------------
    // Title scanning
    // ------------------------------------------------------------------

    fn scan_title(
        &self,
        folder: &Path,
        absorb: Option<Vec<String>>,
        labels_in: Option<HashMap<String, String>>,
    ) -> Result<(), String> {
        let name = clean_title_name(
            folder
                .file_name()
                .map(|s| s.to_string_lossy())
                .unwrap_or_else(|| folder.to_string_lossy())
                .trim_end_matches(['\\', '/']),
        );
        let folder_key = normalize_path(&folder.to_string_lossy());
        // seasons the user set for folders of this title ("Fix this show")
        let overrides = folder_overrides(&self.db.conn()?, &folder_key);

        // season map for absorbed children
        let mut absorb_map: HashMap<String, u32> = HashMap::new();
        let mut labels: HashMap<String, String> = HashMap::new();
        if let Some(children) = &absorb {
            let passed_labels = labels_in.unwrap_or_default();
            let mut next_slot: u32 = 1;
            let mut used: HashSet<u32>;
            // LEADING ORDER NUMBERS law
            let mut order_pairs: Option<Vec<(String, u32)>> = Some(Vec::new());
            for child in children {
                if let Ok(Some(m)) = ORDER_NUM_RE.captures(child) {
                    if let Some(g) = m.get(1) {
                        if let Ok(n) = g.as_str().parse::<u32>() {
                            order_pairs.as_mut().unwrap().push((child.clone(), n));
                            continue;
                        }
                    }
                }
                order_pairs = None;
                break;
            }
            if let Some(pairs) = order_pairs {
                let nums: Vec<u32> = pairs.iter().map(|(_, n)| *n).collect();
                let unique = nums.iter().collect::<HashSet<_>>().len() == nums.len();
                if unique && nums.iter().all(|n| *n >= 1) {
                    absorb_map = pairs.into_iter().collect();
                }
            }
            if absorb_map.is_empty() {
                for child in children {
                    if let Some(detected) = season_from_release_name(child) {
                        absorb_map.insert(child.clone(), detected);
                    }
                }
                used = absorb_map.values().cloned().collect();
                for child in children {
                    if !absorb_map.contains_key(child) {
                        while used.contains(&next_slot) {
                            next_slot += 1;
                        }
                        absorb_map.insert(child.clone(), next_slot);
                        used.insert(next_slot);
                    }
                }
            } else {
                used = absorb_map.values().cloned().collect();
            }
            // MIRROR TABS: every absorbed child is its own tab wearing the
            // folder name VERBATIM; explicit labels still win.
            for child in children {
                labels.insert(child.clone(), child.clone());
            }
            for (k, v) in passed_labels {
                labels.insert(k, v);
            }
            // a season the user set for a folder wins over the detected one: that folder keeps
            // it, and folders the scanner placed move out of its way
            let mut overridden: HashSet<String> = HashSet::new();
            for child in children {
                if let Some(&season) = overrides.get(&normalize_path(child)) {
                    absorb_map.insert(child.clone(), season);
                    overridden.insert(child.clone());
                }
            }
            if !overridden.is_empty() {
                used = absorb_map.values().cloned().collect();
            }
            // folders never share a slot: the likeliest keeps it (see `slot_keeper_rank`), the
            // others take the next free slots, all in a fixed order so every scan agrees. An
            // overridden folder always keeps its slot (two set to one season share it).
            let mut claims: HashMap<u32, Vec<String>> = HashMap::new();
            for (child, slot) in &absorb_map {
                claims.entry(*slot).or_default().push(child.clone());
            }
            let mut contested: Vec<(u32, Vec<String>)> = claims.into_iter().filter(|(_, c)| c.len() > 1).collect();
            contested.sort_by_key(|(slot, _)| *slot);
            let mut bump_next = next_slot;
            for (slot, mut kids) in contested {
                // a folder the user set to Specials joins the specials there, it doesn't push
                // them out to a season of their own (Specials hold any number of folders)
                if slot == 0 && kids.iter().any(|c| overridden.contains(c)) {
                    continue;
                }
                kids.sort_by_key(|c| (!overridden.contains(c), slot_keeper_rank(c, slot), c.to_lowercase()));
                for child in kids.into_iter().skip(1).filter(|c| !overridden.contains(c)) {
                    while used.contains(&bump_next) {
                        bump_next += 1;
                    }
                    absorb_map.insert(child, bump_next);
                    used.insert(bump_next);
                }
            }
        }

        // collect videos
        let mut entries: Vec<(PathBuf, Option<u32>)> = Vec::new();
        // files whose folder's season is the user's (their specials stay in that season too)
        let mut forced: HashSet<PathBuf> = HashSet::new();
        if self.blocked(folder) {
            return Ok(());
        }
        let mut stack = vec![folder.to_path_buf()];
        let mut seen: HashSet<PathBuf> = std::fs::canonicalize(folder).into_iter().collect();
        while let Some(dir) = stack.pop() {
            if self.stopping() {
                return Err(STOPPED.into());
            }
            if !same_path(&dir, folder) && self.blocked(&dir) {
                continue;
            }
            self.beat(&dir);
            let rel = dir.strip_prefix(folder).unwrap_or(&dir);
            let segments: Vec<String> = if rel.as_os_str().is_empty() {
                Vec::new()
            } else {
                rel.components()
                    .map(|c| c.as_os_str().to_string_lossy().into_owned())
                    .collect()
            };
            let (folder_season, overridden) = segment_season(
                &segments,
                &absorb,
                &absorb_map,
                &overrides,
            );
            let rd = match std::fs::read_dir(&dir) {
                Ok(r) => r,
                Err(e) => {
                    self.note_walk_error(&dir, &e.to_string());
                    continue;
                }
            };
            let mut subdirs: Vec<PathBuf> = Vec::new();
            for ent in rd.flatten() {
                let Some(fname) = self.entry_name(&ent) else { continue };
                match entry_type(&ent) {
                    Some((ft, linked)) if ft.is_dir() => {
                        if !linked || first_visit(&mut seen, &ent.path()) {
                            subdirs.push(ent.path());
                        }
                    }
                    Some((ft, _)) if ft.is_file() && is_video_extension(&fname) => {
                        if overridden {
                            forced.insert(ent.path());
                        }
                        entries.push((ent.path(), folder_season));
                    }
                    _ => {}
                }
            }
            if let (Some(children), true) = (absorb.as_ref(), same_path(&dir, folder)) {
                // walk only the absorbed children
                for child in children {
                    stack.push(folder.join(child));
                }
            } else {
                for sd in subdirs {
                    stack.push(sd);
                }
            }
        }

        // Stable order also makes duplicate-release diagnostics reproducible.
        entries.sort_by_key(|(path, _)| normalize_path(&path.to_string_lossy()));
        let title_id = self.upsert_title(&name, folder, &folder_key)?;
        if absorb.is_some() {
            let mut slot_labels: HashMap<String, String> = HashMap::new();
            for (child, slot) in &absorb_map {
                slot_labels.insert(
                    slot.to_string(),
                    labels.get(child).cloned().unwrap_or_else(|| child.clone()),
                );
            }
            self.db.conn()?.execute(
                "UPDATE titles SET season_labels = ?1 WHERE id = ?2",
                rusqlite::params![serde_json::to_string(&slot_labels).unwrap(), title_id],
            ).map_err(|e| e.to_string())?;
        }

        // parse pass
        let mut parsed: Vec<(PathBuf, ParseResult)> = Vec::new();
        let mut unparsed: Vec<(PathBuf, Option<u32>)> = Vec::new();
        let mut specials_tabs: HashSet<u32> = HashSet::new();
        if absorb.is_some() {
            for (child, slot) in &absorb_map {
                // "Movies", and the show's own "Marrowind Choir Movies" / "[Fenn] Tollbridge Movies":
                // its films keep their tab rather than joining the OVAs in Specials
                let named = strip_group_tags(child);
                let ends_special = named.split_whitespace().next_back().is_some_and(|w| SPECIAL_WORD_RE.is_match(w).unwrap_or(false));
                if season_from_folder(child) == Some(0)
                    || mostly_special_words(&named)
                    || (ends_special && is_extras_name(&named))
                {
                    specials_tabs.insert(*slot);
                }
            }
        }
        // Reserve real special numbers before allocating synthetic OP/ED/unnumbered slots.
        let mut special_slots: HashSet<(u32, u32)> = HashSet::new();
        // which of the title's top folders a special number belongs to: the same number from
        // another series' folder is another special ('Windmark/Specials/… Special - 01' beside
        // 'Amberline/Specials/… Special - 01' in Fernhollow), not a second release of it
        // the same goes for another kind of special in one folder ('Brasswing Special - 01' beside
        // 'Brasswing OVA - 01', 'S02 - OVA1' beside 'S01 - OVA1'): the name without its number,
        // version and bracketed tags tells them apart (a v2 of one special keeps its name)
        let top_folder = |path: &Path| -> String {
            let top = path.strip_prefix(folder).ok().and_then(|r| r.parent()).and_then(|r| r.components().next())
                .map(|c| c.as_os_str().to_string_lossy().to_lowercase()).unwrap_or_default();
            let stem = path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
            format!("{top}/{}", special_label(&stem))
        };
        let mut slot_owner: HashMap<(u32, u32), String> = HashMap::new();
        // (tab, set) -> its numbered specials, in the order the walk met them
        type Set = ((u32, String), Vec<(PathBuf, u32)>);
        let mut sets: Vec<Set> = Vec::new();
        for (path, fseason) in &entries {
            let Some(base) = path.file_name().map(|b| b.to_string_lossy().into_owned()) else { continue };
            let Some(slot) = specials_slot(&base) else { continue };
            if slot == 0 || is_op_ed(&base) {
                continue;
            }
            let tab = match fseason {
                Some(fs) if specials_tabs.contains(fs) || forced.contains(path) => *fs,
                _ => 0,
            };
            let set = (tab, top_folder(path));
            slot_owner.entry((tab, slot)).or_insert_with(|| set.1.clone());
            match sets.iter_mut().find(|(k, _)| *k == set) {
                Some((_, v)) => v.push((path.clone(), slot)),
                None => sets.push((set, vec![(path.clone(), slot)])),
            }
        }
        // a set that lost any number to another set moves whole, in its own order, after the
        // numbers taken ('Special 01'…'05' beside 'OVA 01', '02' were OVA 1, 2, Special 3…5,
        // then Special 1, 2): its numbers that did not clash would break the order
        let mut special_number: HashMap<PathBuf, u32> = HashMap::new();
        let mut moving = Vec::new();
        for ((tab, set), members) in &sets {
            if members.iter().any(|(_, s)| slot_owner.get(&(*tab, *s)).is_some_and(|o| o != set)) {
                moving.push((*tab, members.clone()));
            } else {
                for (p, s) in members {
                    special_slots.insert((*tab, *s));
                    special_number.insert(p.clone(), *s);
                }
            }
        }
        for (tab, mut members) in moving {
            members.sort_by(|a, b| a.1.cmp(&b.1).then_with(|| a.0.cmp(&b.0)));
            let first = special_slots.iter().filter(|(t, _)| *t == tab).map(|(_, s)| *s).max().unwrap_or(0) + 1;
            for (next, (p, _)) in (first..).zip(members) {
                special_slots.insert((tab, next));
                special_number.insert(p, next);
            }
        }
        for (path, fseason) in &entries {
            let base = path
                .file_name()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_default();
            // a file in an OP/ED folder ("NC/NCED/01 - Lindenfall.mkv") is one, whatever its name
            let oped_dir = path
                .parent()
                .and_then(|p| p.strip_prefix(folder).ok())
                .is_some_and(|rel| rel.components().any(|c| crate::parser::is_op_ed_folder(&c.as_os_str().to_string_lossy())));
            if let Some(oed) = specials_slot(&base).or(oped_dir.then_some(0)) {
                let oped = oped_dir || is_op_ed(&base);
                let mut slot = if oed > 0 { oed } else { 1 };
                // a narrative special in a folder the user set a season for stays in it
                let tab = match fseason {
                    Some(fs) if specials_tabs.contains(fs) || (forced.contains(path) && !oped) => *fs,
                    _ => 0,
                };
                // OP/ED share a legacy synthetic slot space (OP1 and ED1).
                // Numbered narrative specials keep their actual identifier, or their set's new one
                if let Some(n) = special_number.get(path).filter(|_| !oped && oed > 0) {
                    slot = *n;
                } else {
                    while special_slots.contains(&(tab, slot)) {
                        slot += 1;
                    }
                }
                special_slots.insert((tab, slot));
                let kind = if oped {
                    Some("oped".to_string())
                } else {
                    None
                };
                let mut r = ParseResult::new(tab, slot as f64, None, "low");
                r.kind = kind;
                parsed.push((path.clone(), r));
                continue;
            }
            if let Some(mut result) = parse_in_show(&base, &name) {
                // a file the name itself makes a special (S00E02, a film) stays one in a season's
                // folder ('S00E02 Tidepool Errand' in Season 3 took episode 2's place), unless the
                // folder is a specials tab or the user set its season
                let named_special = result.season == 0 && fseason.is_some_and(|fs| !specials_tabs.contains(&fs) && !forced.contains(path));
                if let (Some(fs), false) = (fseason, named_special) {
                    result.season = *fs;
                }
                // Keep legacy collision allocation for other extras; do not truncate
                // fractional identifiers or shift the beginning of a multi-episode file.
                if result.season == 0 && result.episode_number.fract() == 0.0 && result.episode_end.is_none() {
                    let mut slot = result.episode_number as u32;
                    while special_slots.contains(&(result.season, slot)) {
                        slot += 1;
                    }
                    special_slots.insert((result.season, slot));
                    result.episode_number = slot as f64;
                }
                parsed.push((path.clone(), result));
            } else {
                unparsed.push((path.clone(), *fseason));
            }
        }

        // majority-season consensus (≥75% supermajority)
        if !parsed.is_empty() {
            let mut counts: HashMap<u32, usize> = HashMap::new();
            for (_, r) in &parsed {
                if r.season > 1 {
                    *counts.entry(r.season).or_insert(0) += 1;
                }
            }
            if let Some((&top, &n)) = counts.iter().max_by_key(|(_, n)| **n) {
                if n >= 3 && n * 4 >= parsed.len() * 3 {
                    for (path, result) in parsed.iter_mut() {
                        let folder_assigned = entries.iter().any(|(p, season)| p == path && season.is_some());
                        if result.season == 1 && result.confidence == "low" && !folder_assigned {
                            result.season = top;
                        }
                    }
                }
            }
        }

        {
            let marked: Vec<(u32, f64, bool)> = parsed
                .iter()
                .map(|(path, r)| {
                    let folder_assigned = entries.iter().any(|(p, season)| p == path && season.is_some());
                    (r.season, r.episode_number, r.episode_end.is_some() || r.kind.is_some() || folder_assigned)
                })
                .collect();
            for season in franchise_numbered_seasons(&marked) {
                for (_, r) in parsed.iter_mut().filter(|(_, r)| r.season == season) {
                    r.season = 1;
                }
            }
        }

        // folder-order tier
        unparsed.sort_by_key(|(p, _)| {
            p.file_name()
                .map(|s| s.to_string_lossy().to_lowercase())
                .unwrap_or_default()
        });

        // Two files of one episode in a season: an alternate cut ('[Extended Cut]', '[Director's
        // Cut]') beside the plain one goes to Specials; of two plain releases, the better keeps
        // the slot (a v2 over its v1, a release over a TV recording) and the other stays out.
        // Before, the last file in path order took the slot, whatever it was.
        let alt_moved: Vec<PathBuf>;
        {
            let base_of = |p: &Path| p.file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
            let mut groups: HashMap<(u32, u64, Option<u64>), Vec<usize>> = HashMap::new();
            for (i, (p, r)) in parsed.iter().enumerate() {
                // OVAs and specials tagged in the name move to Specials below: not a second copy
                if r.season >= 1 && !specials_tabs.contains(&r.season) && r.kind.is_none() && !tagged_special(&base_of(p)) {
                    groups.entry((r.season, r.episode_number.to_bits(), r.episode_end.map(f64::to_bits))).or_default().push(i);
                }
            }
            let mut drop: HashSet<usize> = HashSet::new();
            let mut alt_cuts: Vec<usize> = Vec::new();
            for ids in groups.values().filter(|ids| ids.len() > 1) {
                let (alts, plain): (Vec<usize>, Vec<usize>) = ids.iter().partition(|&&i| alternate_cut(&base_of(&parsed[i].0)));
                if !plain.is_empty() {
                    alt_cuts.extend(alts.iter().copied());
                }
                let pool = if plain.is_empty() { alts } else { plain };
                // ties keep the old rule: the last in path order
                let keep = pool.iter().copied().max_by_key(|&i| (release_rank(&base_of(&parsed[i].0)), i));
                drop.extend(pool.into_iter().filter(|&i| Some(i) != keep));
            }
            alt_cuts.sort_by_key(|&i| (parsed[i].1.season, parsed[i].1.episode_number as i64, i));
            let mut moved: Vec<PathBuf> = Vec::new();
            for &i in &alt_cuts {
                moved.push(parsed[i].0.clone());
                drop.insert(i);
            }
            let mut i = 0;
            parsed.retain(|_| {
                i += 1;
                !drop.contains(&(i - 1))
            });
            alt_moved = moved;
        }

        // OVAs, specials and films among a season's episodes ('- 11 (OVA)', 'S02E09 (OVA)',
        // 'Show Special', 'Show.Movie.Amber.Orchard …') are specials, when the season has
        // episodes of its own: a season of nothing but tagged files is an OVA series.
        {
            let base_of = |p: &Path| p.file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
            let regular = |season: u32| season >= 1 && !specials_tabs.contains(&season);
            let mut own_count: HashMap<u32, usize> = HashMap::new();
            for (p, r) in &parsed {
                if regular(r.season) && r.kind.is_none() && !tagged_special(&base_of(p)) {
                    *own_count.entry(r.season).or_default() += 1;
                }
            }
            let own_episodes: HashSet<u32> = own_count.keys().copied().collect();
            let mut unnumbered: HashMap<u32, usize> = HashMap::new();
            for (_, fseason) in unparsed.iter().filter(|(p, _)| !named_special(&base_of(p))) {
                *unnumbered.entry(fseason.unwrap_or(1)).or_default() += 1;
            }
            // one or two files without a number beside six or more numbered episodes are extras
            // (a film like 'Show - Copperwind Rally' with no number in its name), not the next episodes
            let strays = |season: u32| own_count.get(&season).is_some_and(|n| *n >= 6) && unnumbered.get(&season).is_some_and(|n| *n <= 2);
            let mut to_specials: Vec<(u32, f64, PathBuf)> = Vec::new();
            parsed.retain(|(p, r)| {
                let moves = regular(r.season) && r.kind.is_none() && own_episodes.contains(&r.season) && tagged_special(&base_of(p));
                if moves {
                    to_specials.push((r.season, r.episode_number, p.clone()));
                }
                !moves
            });
            unparsed.retain(|(p, fseason)| {
                let season = fseason.unwrap_or(1);
                let moves = regular(season) && own_episodes.contains(&season) && (named_special(&base_of(p)) || strays(season));
                if moves {
                    to_specials.push((season, f64::MAX, p.clone()));
                }
                !moves
            });
            to_specials.sort_by(|a, b| (a.0, a.1).partial_cmp(&(b.0, b.1)).unwrap_or(std::cmp::Ordering::Equal).then_with(|| a.2.cmp(&b.2)));
            for (_, _, path) in to_specials {
                let mut slot = 1;
                while special_slots.contains(&(0, slot)) {
                    slot += 1;
                }
                special_slots.insert((0, slot));
                parsed.push((path, ParseResult::new(0, slot as f64, None, "low")));
            }
        }
        // alternate cuts after the show's own specials and OVAs
        for path in alt_moved {
            let mut slot = 1;
            while special_slots.contains(&(0, slot)) {
                slot += 1;
            }
            special_slots.insert((0, slot));
            parsed.push((path, ParseResult::new(0, slot as f64, None, "low")));
        }
        let mut season_max: HashMap<u32, f64> = HashMap::new();
        for (_, r) in &parsed {
            let top = r.episode_end.unwrap_or(r.episode_number);
            let e = season_max.entry(r.season).or_insert(0.0);
            if top > *e {
                *e = top;
            }
        }
        for (path, fseason) in unparsed {
            let season = fseason.unwrap_or(1);
            let next = season_max.get(&season).copied().unwrap_or(0.0) + 1.0;
            parsed.push((path, ParseResult::new(season, next, None, "low")));
            season_max.insert(season, next);
        }

        // Old synthetic OP/ED slots can occupy a newly recognized special number.
        // Stabilize/relocate those records by FILE before testing narrative slots.
        // a scan that stopped partway may have left rows parked
        unpark_all(&self.db.conn()?, title_id)?;
        self.stabilize_oped_slots(title_id, &mut parsed)?;
        // rows follow their files: a row whose file moves to another slot steps aside first, so
        // the file takes its own row along (state and all) instead of another file's
        let indexed = park_moving_rows(&self.db.conn()?, title_id, &parsed).and_then(|_| self.index_parsed(title_id, &parsed));
        unpark_all(&self.db.conn()?, title_id)?;
        let rows = indexed?;
        {
            let mut st = self.status.lock();
            st.titles_found += 1;
            st.episodes_indexed += rows;
        }
        Ok(())
    }

    fn index_parsed(&self, title_id: i64, parsed: &[(PathBuf, ParseResult)]) -> Result<i64, String> {
        let mut rows = 0i64;
        for (path, result) in parsed {
            let base = path.file_name().unwrap_or_default().to_string_lossy();
            if specials_slot(&base).is_some_and(|slot| slot > 0) && !is_op_ed(&base) {
                let conn = self.db.conn()?;
                if let Some(id) = query_episode(&conn, title_id, result.season, result.episode_number)? {
                    let (indexed_path, indexed_file): (String, String) = conn.query_row(
                        "SELECT path_key, file_path FROM episodes WHERE id = ?1", [id], |r| Ok((r.get(0)?, r.get(1)?)),
                    ).map_err(|e| e.to_string())?;
                    // a row whose file is gone is this file moved (Extras/ out of Season 1/): it
                    // takes the row, state and all; only a file still there is another release
                    if indexed_path != normalize_path(&path.to_string_lossy()) && Path::new(&indexed_file).exists() {
                        self.status.lock().last_error = Some(format!(
                            "Duplicate special {} in tab {}: {} conflicts with {}. Existing record retained; duplicate release not reindexed.",
                            result.episode_number, result.season, path.display(), indexed_path,
                        ));
                        continue;
                    }
                } else {
                    // Renumber a uniquely indexed narrative file in place; replacing
                    // its row would lose its ID/favorite/duration and other state.
                    let path_key = normalize_path(&path.to_string_lossy());
                    let mut stmt = conn.prepare("SELECT id FROM episodes WHERE title_id=?1 AND path_key=?2")
                        .map_err(|e| e.to_string())?;
                    let ids: Vec<i64> = stmt.query_map(rusqlite::params![title_id, path_key], |r| r.get(0))
                        .map_err(|e| e.to_string())?.collect::<Result<_, _>>().map_err(|e| e.to_string())?;
                    if ids.len() > 1 {
                        return Err(format!("Ambiguous indexed special file; records retained: {}",path.display()));
                    }
                    if ids.len() == 1 {
                        conn.execute("UPDATE episodes SET season=?1, episode_number=?2 WHERE id=?3",
                            rusqlite::params![result.season, result.episode_number, ids[0]])
                            .map_err(|e| e.to_string())?;
                    }
                }
            }
            self.upsert_episodes(title_id, path, result)?;
            let lo = result.episode_number;
            let hi = result.episode_end.unwrap_or(result.episode_number);
            rows += ((hi - lo + 1.0).round() as i64).max(1);
        }
        Ok(rows)
    }

    // ------------------------------------------------------------------
    // Loose files in grouping folders
    // ------------------------------------------------------------------

    fn scan_loose_group(&self, folder: &Path, files: &[String]) {
        let infos: Vec<(String, Option<String>, bool)> = files
            .iter()
            .map(|f| {
                let show = parse_show_name(f);
                let has_ep = parse_filename(f).is_some();
                (f.clone(), show, has_ep)
            })
            .collect();
        let mut name_counts: HashMap<String, usize> = HashMap::new();
        for (_, show, _) in &infos {
            if let Some(s) = show {
                *name_counts.entry(s.to_lowercase()).or_insert(0) += 1;
            }
        }
        let singleton_eps = infos
            .iter()
            .filter(|(_, show, has_ep)| {
                show.is_some()
                    && *has_ep
                    && name_counts[&show.as_ref().unwrap().to_lowercase()] == 1
            })
            .count();
        let junk_names: HashSet<String> = if singleton_eps >= 3 {
            infos
                .iter()
                .filter_map(|(_, show, has_ep)| {
                    show.as_ref().and_then(|s| {
                        if *has_ep && name_counts[&s.to_lowercase()] == 1 {
                            Some(s.to_lowercase())
                        } else {
                            None
                        }
                    })
                })
                .collect()
        } else {
            HashSet::new()
        };
        for (f, show, _) in infos {
            let per_name = show
                .as_ref()
                .map(|s| !junk_names.contains(&s.to_lowercase()))
                .unwrap_or(false);
            let show = if per_name { show } else { None };
            let path = folder.join(&f);
            if let Err(e) = self.scan_loose_file(&path, show.as_deref()) {
                self.status.lock().last_error = Some(e);
            }
        }
    }

    fn scan_loose_file(&self, path: &Path, show: Option<&str>) -> Result<(), String> {
        let parent = path.parent().unwrap_or(path);
        let (display, key) = match show {
            Some(s) => {
                let d = clean_title_name(s);
                let k = format!(
                    "loose::{}",
                    d.to_lowercase().split_whitespace().collect::<Vec<_>>().join(" ")
                );
                (d, k)
            }
            None => {
                let d = clean_title_name(
                    &parent
                        .file_name()
                        .map(|s| s.to_string_lossy())
                        .unwrap_or_default(),
                ) + " (loose)";
                let k = format!("loose::{}::raw", normalize_path(&parent.to_string_lossy()));
                (d, k)
            }
        };
        let title_id = self.upsert_title(&display, path, &key)?;
        let base = path
            .file_name()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();
        let result = parse_filename(&base).unwrap_or_else(|| ParseResult::new(1, 1.0, None, "low"));
        self.upsert_episodes(title_id, path, &result)?;
        let span = result.episode_end.unwrap_or(result.episode_number)
            - result.episode_number
            + 1.0;
        self.status.lock().episodes_indexed += span as i64;
        Ok(())
    }

    // ------------------------------------------------------------------
    // Upserts
    // ------------------------------------------------------------------

    fn upsert_title(&self, name: &str, folder: &Path, folder_key: &str) -> Result<i64, String> {
        let conn = self.db.conn()?;
        let existing: Option<i64> = conn
            .query_row(
                "SELECT id FROM titles WHERE path_key = ?1",
                [folder_key],
                |r| r.get(0),
            )
            .ok();
        if let Some(id) = existing {
            conn.execute(
                "UPDATE titles SET name = ?1, folder_path = ?2, updated_at = ?3 WHERE id = ?4",
                rusqlite::params![
                    name,
                    folder.to_string_lossy(),
                    now_iso(),
                    id
                ],
            )
            .map_err(|e| e.to_string())?;
            requeue_missing_file_failures(&conn, "title", id)?;
            return Ok(id);
        }
        conn.execute(
            "INSERT INTO titles(name, folder_path, path_key) VALUES(?1, ?2, ?3)",
            rusqlite::params![name, folder.to_string_lossy(), folder_key],
        )
        .map_err(|e| e.to_string())?;
        let id = conn.last_insert_rowid();
        self.enqueue_thumb(&conn, "title", id, "cover")?;
        Ok(id)
    }

    fn enqueue_thumb(
        &self,
        conn: &Connection,
        target_type: &str,
        target_id: i64,
        job_type: &str,
    ) -> Result<(), String> {
        let exists: bool = conn
            .query_row(
                "SELECT 1 FROM thumb_jobs WHERE target_type = ?1 AND target_id = ?2
                 AND job_type = ?3 AND status IN ('pending','claimed')",
                rusqlite::params![target_type, target_id, job_type],
                |_| Ok(true),
            )
            .unwrap_or(false);
        if exists {
            return Ok(());
        }
        conn.execute(
            "INSERT INTO thumb_jobs(target_type, target_id, job_type) VALUES(?1, ?2, ?3)",
            rusqlite::params![target_type, target_id, job_type],
        )
        .map_err(|e| e.to_string())?;
        Ok(())
    }

    /// Synthetic OP/ED numbers remain an internal shared slot space. Preserve
    /// existing file identities and keep them outside ALL incoming narrative slots.
    fn stabilize_oped_slots(&self, title_id: i64, parsed: &mut [(PathBuf, ParseResult)]) -> Result<(), String> {
        let conn = self.db.conn()?;
        let mut stmt = conn.prepare("SELECT id, season, episode_number, path_key, kind FROM episodes WHERE title_id=?1")
            .map_err(|e| e.to_string())?;
        let indexed: Vec<(i64, u32, f64, String, Option<String>)> = stmt.query_map([title_id], |r| {
            Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?))
        }).map_err(|e| e.to_string())?.collect::<Result<_,_>>().map_err(|e| e.to_string())?;
        drop(stmt);
        let mut occupied: HashSet<(u32,u64)> = indexed.iter().map(|r| (r.1,r.2.to_bits())).collect();
        let mut narrative: HashSet<(u32,u64)> = HashSet::new();
        for (_, result) in parsed.iter().filter(|(_,r)| r.kind.as_deref()!=Some("oped")) {
            let lo=result.episode_number;
            let hi=result.episode_end.unwrap_or(lo);
            if lo.fract()==0.0 && hi.fract()==0.0 {
                for n in lo as i64..=hi as i64 { narrative.insert((result.season,(n as f64).to_bits())); }
            } else { narrative.insert((result.season,lo.to_bits())); }
        }
        occupied.extend(narrative.iter().copied());
        let mut claimed = HashSet::new();
        let mut updates = Vec::new();
        for (path,result) in parsed.iter_mut().filter(|(_,r)| r.kind.as_deref()==Some("oped")) {
            let key=normalize_path(&path.to_string_lossy());
            let matches: Vec<_> = indexed.iter().filter(|r| r.3==key).collect();
            if matches.len()>1 { return Err(format!("Ambiguous indexed OP/ED file; records retained: {}",path.display())); }
            let old=matches.first().copied();
            let preferred=old.filter(|r| r.1==result.season && r.2>=1.0 && r.2.fract()==0.0)
                .filter(|r| !narrative.contains(&(r.1,r.2.to_bits())) && !claimed.contains(&(r.1,r.2.to_bits())));
            let slot=if let Some(row)=preferred { row.2 } else {
                let mut slot=result.episode_number.max(1.0).ceil();
                while occupied.contains(&(result.season,slot.to_bits())) { slot+=1.0; }
                slot
            };
            result.episode_number=slot;
            occupied.insert((result.season,slot.to_bits()));
            claimed.insert((result.season,slot.to_bits()));
            if let Some(row)=old {
                if row.1!=result.season || row.2!=slot || row.4.as_deref()!=Some("oped") {
                    updates.push((row.0,result.season,slot));
                }
            }
        }
        // Free conflicting legacy slots atomically before narrative upserts.
        let tx=conn.unchecked_transaction().map_err(|e| e.to_string())?;
        for (id,season,slot) in updates {
            tx.execute("UPDATE episodes SET season=?1, episode_number=?2, kind='oped' WHERE id=?3",
                rusqlite::params![season,slot,id]).map_err(|e| e.to_string())?;
        }
        tx.commit().map_err(|e| e.to_string())
    }

    fn upsert_episodes(
        &self,
        title_id: i64,
        path: &Path,
        result: &ParseResult,
    ) -> Result<(), String> {
        let conn = self.db.conn()?;
        let meta = match std::fs::metadata(path) {
            Ok(m) => m,
            // deleted, moved or locked since the folder was listed: skip this one file (the
            // next scan settles it) rather than abort the rest of the folder
            Err(e) => {
                self.status.lock().last_error = Some(format!("Skipped {}: {e}", path.display()));
                return Ok(());
            }
        };
        let size = meta.len() as i64;
        let mtime_secs = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map_or(0, |d| d.as_secs() as i64);
        let dt = chrono::DateTime::from_timestamp(mtime_secs as i64, 0)
            .map(|d| d.format("%Y-%m-%dT%H:%M:%S").to_string())
            .unwrap_or_default();
        let path_str = path.to_string_lossy().into_owned();
        let path_key = normalize_path(&path_str);
        let lo = result.episode_number;
        let hi = result.episode_end.filter(|h| *h >= lo).unwrap_or(lo);
        let numbers: Vec<f64> = if lo.fract() == 0.0 && hi.fract() == 0.0 {
            (lo as i64..=hi as i64).map(|n| n as f64).collect()
        } else {
            vec![lo]
        };
        for number in numbers {
            // this file's own row, parked by `park_moving_rows`, moves into a free target slot
            if query_episode(&conn, title_id, result.season, number)?.is_none() {
                let own: Option<i64> = conn
                    .query_row(
                        "SELECT id FROM episodes WHERE title_id = ?1 AND path_key = ?2 AND season < 0 ORDER BY episode_number LIMIT 1",
                        rusqlite::params![title_id, path_key],
                        |r| r.get(0),
                    )
                    .ok();
                if let Some(id) = own {
                    conn.execute(
                        "UPDATE episodes SET season = ?1, episode_number = ?2 WHERE id = ?3",
                        rusqlite::params![result.season as i64, number, id],
                    )
                    .map_err(|e| e.to_string())?;
                }
            }
            let existing = query_episode(&conn, title_id, result.season, number)?;
            if let Some(ep_id) = existing {
                // stale-slot sweep: same FILE in other slots/seasons
                sweep_stale_slots(&conn, &path_key, title_id, ep_id, result.season, lo, hi)?;
                sweep_cross_title_dups(&conn, &path_key, title_id, ep_id)?;
                let changed: bool = conn
                    .query_row(
                        "SELECT file_size, file_mtime FROM episodes WHERE id = ?1",
                        [ep_id],
                        |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)),
                    )
                    .map(|(s, m)| s != size || m != dt)
                    .unwrap_or(true);
                let sql = "UPDATE episodes SET episode_end = ?1, file_path = ?2, path_key = ?3,
                     file_size = ?4, file_mtime = ?5, missing = 0, parse_confidence = ?6,
                     kind = ?7"
                    .to_string()
                    + if changed {
                        // another file (or this one re-encoded): its length is measured again
                        ", thumb_status = 'pending', duration_ms = NULL"
                    } else {
                        ""
                    }
                    + " WHERE id = ?8";
                conn.execute(
                    sql.as_str(),
                    rusqlite::params![
                        result.episode_end,
                        path_str,
                        path_key,
                        size,
                        dt,
                        result.confidence,
                        result.kind,
                        ep_id
                    ],
                )
                .map_err(|e| e.to_string())?;
                if changed {
                    self.enqueue_thumb(&conn, "episode", ep_id, "frame")?;
                } else {
                    requeue_missing_file_failures(&conn, "episode", ep_id)?;
                }
            } else {
                // continuity: watch state follows FILES across restructures
                let mut carried_watched = 0i64;
                let mut carried_watched_at: Option<String> = None;
                let mut carried_position = 0i64;
                let mut carried_last_played: Option<String> = None;
                let mut carried_favorite = 0i64;
                let mut orphan_id: Option<i64> = None;

                let row = conn.query_row(
                    "SELECT id FROM episodes WHERE path_key = ?1 AND title_id != ?2 AND season = ?3 AND episode_number = ?4",
                    rusqlite::params![path_key, title_id, result.season as i64, number],
                    |r| r.get::<_, i64>(0),
                ).ok()
                .or_else(|| {
                    conn.query_row(
                        "SELECT id FROM episodes WHERE path_key = ?1 AND title_id != ?2",
                        rusqlite::params![path_key, title_id],
                        |r| r.get::<_, i64>(0),
                    ).ok()
                });
                if let Some(oid) = row {
                    orphan_id = Some(oid);
                } else {
                    // fingerprint fallback: folder was renamed
                    if let Ok(mut stmt) = conn.prepare(
                        "SELECT id, file_path FROM episodes WHERE file_size = ?1 AND file_mtime = ?2 AND title_id != ?3",
                    ) {
                        let rows = stmt
                            .query_map(rusqlite::params![size, dt, title_id], |r| {
                                Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))
                            })
                            .map_err(|e| e.to_string())?;
                        for (oid, fp) in rows.flatten() {
                            let bn = Path::new(&fp)
                                .file_name()
                                .map(|s| s.to_string_lossy().to_lowercase())
                                .unwrap_or_default();
                            // a renamed folder's old file is gone; one still there is an
                            // identical copy in another show, which keeps its own row
                            if bn == path
                                .file_name()
                                .map(|s| s.to_string_lossy().to_lowercase())
                                .unwrap_or_default()
                                && !Path::new(&fp).exists()
                            {
                                orphan_id = Some(oid);
                                break;
                            }
                        }
                    }
                }
                if orphan_id.is_none() {
                    // same-title stale slot
                    let stale: Option<i64> = conn.query_row(
                        "SELECT id FROM episodes WHERE path_key = ?1 AND title_id = ?2 AND NOT (season = ?3 AND episode_number BETWEEN ?4 AND ?5)",
                        rusqlite::params![path_key, title_id, result.season as i64, lo, hi],
                        |r| r.get(0),
                    ).ok();
                    if let Some(sid) = stale {
                        orphan_id = Some(sid);
                    }
                }
                if let Some(oid) = orphan_id {
                    if let Ok(mut stmt) = conn.prepare(
                        "SELECT watched, watched_at, position_ms, last_played_at, favorite FROM episodes WHERE id = ?1",
                    ) {
                        if let Ok(row) = stmt.query_row([oid], |r| {
                            Ok((
                                r.get::<_, i64>(0)?,
                                r.get::<_, Option<String>>(1)?,
                                r.get::<_, i64>(2)?,
                                r.get::<_, Option<String>>(3)?,
                                r.get::<_, Option<i64>>(4)?.unwrap_or(0),
                            ))
                        }) {
                            carried_watched = row.0;
                            carried_watched_at = row.1;
                            carried_position = row.2;
                            carried_last_played = row.3;
                            carried_favorite = row.4;
                        }
                    }
                    conn.execute("DELETE FROM episodes WHERE id = ?1", [oid])
                        .map_err(|e| e.to_string())?;
                }
                conn.execute(
                    "INSERT INTO episodes(title_id, season, episode_number, episode_end,
                     file_path, path_key, file_size, file_mtime, parse_confidence, watched,
                     watched_at, position_ms, last_played_at, kind, favorite)
                     VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)",
                    rusqlite::params![
                        title_id,
                        result.season,
                        number,
                        result.episode_end,
                        path_str,
                        path_key,
                        size,
                        dt,
                        result.confidence,
                        carried_watched,
                        carried_watched_at,
                        carried_position,
                        carried_last_played,
                        result.kind,
                        carried_favorite
                    ],
                )
                .map_err(|e| e.to_string())?;
                let eid = conn.last_insert_rowid();
                self.enqueue_thumb(&conn, "episode", eid, "frame")?;
            }
        }
        Ok(())
    }

    // ------------------------------------------------------------------
    // Path jobs helpers
    // ------------------------------------------------------------------

    fn folded_ancestor(&self, path: &Path) -> Option<String> {
        let fk = normalize_path(&absolutize(path).to_string_lossy());
        let conn = self.db.conn().ok()?;
        let mut best_len = -1i64;
        let mut hit = None;
        if let Ok(mut stmt) = conn
            .prepare("SELECT path_key FROM titles WHERE path_key IS NOT NULL")
            .map_err(|e| e.to_string())
        {
            let rows = stmt
                .query_map([], |r| r.get::<_, String>(0))
                .map_err(|e| e.to_string())
                .ok()?;
            for p in rows.flatten() {
                let p = p.trim_end_matches('/').to_string();
                if !p.is_empty() && fk.starts_with(&format!("{}/", p)) && p.len() as i64 > best_len
                {
                    best_len = p.len() as i64;
                    hit = Some(p);
                }
            }
        }
        hit
    }

    fn resolve_title_folder(&self, path: &Path) -> Option<PathBuf> {
        let roots = self.db.get_library_roots();
        let mut current = absolutize(path);
        let roots_abs: Vec<PathBuf> = roots
            .iter()
            .filter(|r| Path::new(r).is_dir())
            .map(|r| absolutize(Path::new(r)))
            .collect();
        let under_any = |p: &Path| -> bool {
            let pl = p.to_string_lossy().to_lowercase();
            roots_abs
                .iter()
                .any(|r| pl.starts_with(&r.to_string_lossy().to_lowercase()))
        };
        if !under_any(&current) {
            return None;
        }
        let mut best: Option<PathBuf> = None;
        loop {
            if crate::is_protected_path(&current) {
                return None;
            }
            if let Ok(rd) = std::fs::read_dir(&current) {
                let has_video = rd.flatten().any(|e| {
                    e.file_type().map(|t| t.is_file()).unwrap_or(false)
                        && is_video_extension(&e.file_name().to_string_lossy())
                });
                if has_video {
                    best = Some(current.clone());
                }
            } else {
                break;
            }
            let parent = match current.parent() {
                Some(p) if p != current => p.to_path_buf(),
                _ => break,
            };
            let at_root_boundary = roots_abs.contains(&current);
            if at_root_boundary || !under_any(&parent) {
                break;
            }
            current = parent;
        }
        if let Some(mut b) = best {
            let roots_lower: HashSet<String> = roots_abs
                .iter()
                .map(|r| r.to_string_lossy().to_lowercase())
                .collect();
            loop {
                let base = b
                    .file_name()
                    .map(|s| s.to_string_lossy().trim().to_string())
                    .unwrap_or_default();
                if season_from_folder(&base).is_none() {
                    break;
                }
                let parent = match b.parent() {
                    Some(p) => p.to_path_buf(),
                    None => break,
                };
                if parent == b || roots_lower.contains(&parent.to_string_lossy().to_lowercase()) {
                    break;
                }
                b = parent;
            }
            Some(b)
        } else {
            None
        }
    }

    // ------------------------------------------------------------------
    // Full-scan passes
    // ------------------------------------------------------------------

    fn flag_missing(&self, existing_roots: &[PathBuf]) {
        let Ok(conn) = self.db.conn() else { return };
        let prefixes: Vec<String> = existing_roots
            .iter()
            .map(|r| normalize_path(&r.to_string_lossy()))
            .collect();
        let Ok(mut stmt) = conn.prepare("SELECT id, path_key, file_path FROM episodes") else {
            return;
        };
        let rows: Vec<(i64, String, String)> = stmt
            .query_map([], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                ))
            })
            .map(|it| it.flatten().collect())
            .unwrap_or_default();
        drop(stmt);
        let mut guard = crate::GuardCache::default();
        let mut dirs: HashMap<PathBuf, bool> = HashMap::new();
        for (id, key, file_path) in rows {
            let covered = prefixes
                .iter()
                .any(|p| key.starts_with(&format!("{}/", p)) || key == *p);
            if !covered || guard.file_protected(Path::new(&file_path)) {
                continue;
            }
            let gone = surely_gone(Path::new(&file_path), &mut dirs);
            let current: bool = conn
                .query_row("SELECT missing FROM episodes WHERE id = ?1", [id], |r| {
                    r.get::<_, i64>(0)
                })
                .map(|m| m != 0)
                .unwrap_or(gone);
            if current != gone {
                let _ = conn.execute(
                    "UPDATE episodes SET missing = ?1 WHERE id = ?2",
                    rusqlite::params![if gone { 1 } else { 0 }, id],
                );
            }
        }
    }

    /// Watch state follows a file that moved where the scan's own checks can't see it: a move
    /// inside one show (into a 'Movies' folder), or a row whose new place was already scanned.
    /// See [`carry_moved_state`].
    fn carry_moved_state(&self) {
        if let Ok(conn) = self.db.conn() {
            carry_moved_state(&conn);
        }
    }

    /// Rows of files that are surely gone (see [`surely_gone`]) leave the library once the scan
    /// has carried their watch state to wherever they moved: a deleted episode stops showing as
    /// "file missing". A drive or share that dropped out keeps its rows: its files aren't surely
    /// gone, and a show folder that is itself the mount point is left empty (kept too).
    fn drop_gone_episodes(&self, existing_roots: &[PathBuf]) {
        let Ok(conn) = self.db.conn() else { return };
        let prefixes: Vec<String> = existing_roots
            .iter()
            .map(|r| normalize_path(&r.to_string_lossy()))
            .collect();
        let Ok(mut stmt) = conn.prepare(
            "SELECT e.id, e.path_key, e.file_path, coalesce(t.folder_path, '')
             FROM episodes e LEFT JOIN titles t ON t.id = e.title_id WHERE e.missing = 1",
        ) else {
            return;
        };
        let rows: Vec<(i64, String, String, String)> = stmt
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
            .map(|it| it.flatten().collect())
            .unwrap_or_default();
        drop(stmt);
        let mut guard = crate::GuardCache::default();
        let mut dirs: HashMap<PathBuf, bool> = HashMap::new();
        let mut filled: HashMap<String, bool> = HashMap::new();
        for (id, key, file_path, folder) in rows {
            let covered = prefixes
                .iter()
                .any(|p| key.starts_with(&format!("{}/", p)) || key == *p);
            if !covered || guard.file_protected(Path::new(&file_path)) || !surely_gone(Path::new(&file_path), &mut dirs) {
                continue;
            }
            // the show's folder (a loose title's: its file's) must still hold something
            let still_filled = *filled.entry(folder.clone()).or_insert_with(|| {
                let f = Path::new(&folder);
                let dir = if f.is_dir() { Some(f) } else { f.parent() };
                dir.is_some_and(|d| !folder.is_empty() && std::fs::read_dir(d).is_ok_and(|mut it| it.next().is_some()))
            });
            if !still_filled {
                continue;
            }
            let _ = conn.execute("DELETE FROM thumb_jobs WHERE target_type = 'episode' AND target_id = ?1", [id]);
            let _ = conn.execute("DELETE FROM episodes WHERE id = ?1 AND missing = 1", [id]);
        }
    }

    fn prune_stale_titles(&self, existing_roots: &[PathBuf]) {
        let Ok(conn) = self.db.conn() else { return };
        let prefixes: Vec<String> = existing_roots
            .iter()
            .map(|r| normalize_path(&r.to_string_lossy()))
            .collect();
        let Ok(mut stmt) =
            conn.prepare("SELECT id, path_key, folder_path FROM titles")
        else {
            return;
        };
        let titles: Vec<(i64, String, String)> = stmt
            .query_map([], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                ))
            })
            .map(|it| it.flatten().collect())
            .unwrap_or_default();
        drop(stmt);
        let mut stale_ids = Vec::new();
        for (id, key, folder_path) in titles {
            // a loose title's key isn't a path ("loose::…"); its folder_path, one of its files, is
            let key = if key.starts_with("loose::") { normalize_path(&folder_path) } else { key };
            let covered = prefixes
                .iter()
                .any(|p| key == *p || key.starts_with(&format!("{}/", p)));
            if !covered {
                continue;
            }
            let rows: i64 = conn
                .query_row(
                    "SELECT COUNT(*) FROM episodes WHERE title_id = ?1",
                    [id],
                    |r| r.get(0),
                )
                .unwrap_or(0);
            if rows == 0 {
                stale_ids.push(id);
                continue;
            }
            if !folder_path.is_empty()
                && (crate::is_protected_path(Path::new(&folder_path))
                    || Path::new(&folder_path).exists())
            {
                continue;
            }
            let missing_rows: i64 = conn
                .query_row(
                    "SELECT COUNT(*) FROM episodes WHERE title_id = ?1 AND missing = 1",
                    [id],
                    |r| r.get(0),
                )
                .unwrap_or(0);
            if missing_rows == rows {
                stale_ids.push(id);
            }
        }
        for id in &stale_ids {
            let _ = conn.execute("DELETE FROM episodes WHERE title_id = ?1", [id]);
            let _ = conn.execute(
                "DELETE FROM thumb_jobs WHERE target_type = 'title' AND target_id = ?1",
                [id],
            );
            let _ = conn.execute("DELETE FROM titles WHERE id = ?1", [id]);
        }
        if !stale_ids.is_empty() {
            let _ = conn.execute(
                "DELETE FROM thumb_jobs WHERE target_type = 'episode' AND
                 target_id NOT IN (SELECT id FROM episodes)",
                [],
            );
        }
    }

    /// Test hook: run a full scan inline.
    pub fn run_full_sync(&self, trigger: &str) -> Result<(), String> {
        self.execute(ScanJob::Full {
            trigger: trigger.to_string(),
            enqueued_at: monotonic(),
        })
    }
}

fn query_episode(
    conn: &Connection,
    title_id: i64,
    season: u32,
    number: f64,
) -> Result<Option<i64>, String> {
    let id = conn
        .query_row(
            "SELECT id FROM episodes WHERE title_id = ?1 AND season = ?2 AND episode_number = ?3",
            rusqlite::params![title_id, season as i64, number],
            |r| r.get::<_, i64>(0),
        )
        .ok();
    Ok(id)
}

/// Errors the thumbnail worker records when the source file was not there
/// (drive offline, share unreachable). A rescan that finds the file again
/// re-queues those jobs with fresh attempts.
pub(crate) const MISSING_FILE_ERRORS: &[&str] = &["file missing", "no episode file for cover"];

fn requeue_missing_file_failures(
    conn: &Connection,
    target_type: &str,
    target_id: i64,
) -> Result<(), String> {
    conn.execute(
        "UPDATE thumb_jobs SET status = 'pending', attempts = 0, error = NULL,
         updated_at = datetime('now')
         WHERE target_type = ?1 AND target_id = ?2 AND status = 'failed'
           AND error IN (?3, ?4)",
        rusqlite::params![
            target_type,
            target_id,
            MISSING_FILE_ERRORS[0],
            MISSING_FILE_ERRORS[1]
        ],
    )
    .map_err(|e| e.to_string())?;
    Ok(())
}

/// A parked row's season: `-1 - season`, out of every real slot and always reversible (see
/// [`park_moving_rows`]).
fn parked_season(season: i64) -> i64 {
    -1 - season
}

/// Park the rows of a title's files that move to another slot, so each file can take its own
/// row back in `upsert_episodes`; [`unpark_all`] tidies up whatever is left.
fn park_moving_rows(conn: &Connection, title_id: i64, parsed: &[(PathBuf, ParseResult)]) -> Result<(), String> {
    let mut targets: HashMap<String, Vec<(i64, f64)>> = HashMap::new();
    for (path, r) in parsed {
        let lo = r.episode_number;
        let hi = r.episode_end.unwrap_or(lo);
        let nums: Vec<f64> = if lo.fract() == 0.0 && hi.fract() == 0.0 { (lo as i64..=hi as i64).map(|n| n as f64).collect() } else { vec![lo] };
        let t = targets.entry(normalize_path(&path.to_string_lossy())).or_default();
        t.extend(nums.into_iter().map(|n| (r.season as i64, n)));
    }
    let mut stmt = conn
        .prepare("SELECT id, path_key, season, episode_number FROM episodes WHERE title_id = ?1 AND season >= 0")
        .map_err(|e| e.to_string())?;
    let rows: Vec<(i64, String, i64, f64)> = stmt
        .query_map([title_id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
        .map_err(|e| e.to_string())?
        .flatten()
        .collect();
    drop(stmt);
    for (id, key, season, number) in rows {
        let Some(t) = targets.get(&key) else { continue };
        if t.iter().any(|&(s, n)| s == season && n == number) {
            continue;
        }
        conn.execute("UPDATE episodes SET season = ?1 WHERE id = ?2", rusqlite::params![parked_season(season), id])
            .map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// Fold one row's watch state into another's (watched, progress, favourite, last play) and
/// delete it: the same file's row that is no longer needed.
fn merge_into(conn: &Connection, keep: i64, from: i64) -> Result<(), String> {
    conn.execute(
        "UPDATE episodes SET
            position_ms = CASE WHEN COALESCE(position_ms, 0) = 0 AND watched = 0 AND f.fw = 0 THEN COALESCE(f.fp, 0) ELSE position_ms END,
            watched = MAX(watched, f.fw),
            watched_at = CASE WHEN watched = 0 AND f.fw != 0 THEN f.fwa ELSE watched_at END,
            favorite = MAX(COALESCE(favorite, 0), COALESCE(f.ff, 0)),
            last_played_at = CASE WHEN last_played_at IS NULL OR f.fl > last_played_at THEN COALESCE(f.fl, last_played_at) ELSE last_played_at END
         FROM (SELECT watched AS fw, watched_at AS fwa, position_ms AS fp, favorite AS ff, last_played_at AS fl FROM episodes WHERE id = ?2) AS f
         WHERE id = ?1",
        rusqlite::params![keep, from],
    )
    .map_err(|e| e.to_string())?;
    conn.execute("DELETE FROM episodes WHERE id = ?1", [from]).map_err(|e| e.to_string())?;
    Ok(())
}

/// Put back the parked rows of a title that no file took. A row whose file was indexed into
/// another row folds into it; any other goes back to its old slot if free, else to the end of
/// its season.
fn unpark_all(conn: &Connection, title_id: i64) -> Result<(), String> {
    let mut stmt = conn
        .prepare("SELECT id, path_key, season, episode_number FROM episodes WHERE title_id = ?1 AND season < 0 ORDER BY id")
        .map_err(|e| e.to_string())?;
    let rows: Vec<(i64, String, i64, f64)> = stmt
        .query_map([title_id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
        .map_err(|e| e.to_string())?
        .flatten()
        .collect();
    drop(stmt);
    for (id, key, parked, number) in rows {
        let season = parked_season(parked);
        let indexed: Option<i64> = conn
            .query_row(
                "SELECT id FROM episodes WHERE title_id = ?1 AND path_key = ?2 AND season >= 0 ORDER BY season, episode_number LIMIT 1",
                rusqlite::params![title_id, key],
                |r| r.get(0),
            )
            .ok();
        if let Some(keep) = indexed {
            merge_into(conn, keep, id)?;
            continue;
        }
        let number = if query_episode(conn, title_id, season as u32, number)?.is_some() {
            conn.query_row(
                "SELECT COALESCE(MAX(episode_number), 0) + 1 FROM episodes WHERE title_id = ?1 AND season = ?2",
                rusqlite::params![title_id, season],
                |r| r.get::<_, f64>(0),
            )
            .map_err(|e| e.to_string())?
            .floor()
        } else {
            number
        };
        conn.execute("UPDATE episodes SET season = ?1, episode_number = ?2 WHERE id = ?3", rusqlite::params![season, number, id])
            .map_err(|e| e.to_string())?;
    }
    Ok(())
}

fn sweep_stale_slots(
    conn: &Connection,
    path_key: &str,
    title_id: i64,
    keep_id: i64,
    season: u32,
    lo: f64,
    hi: f64,
) -> Result<(), String> {
    // parked rows (season < 0) are this file's other numbers on the move: `upsert_episodes`
    // reclaims them, `unpark_all` folds in any left over
    let mut stmt = conn
        .prepare(
            "SELECT id FROM episodes WHERE path_key = ?1 AND title_id = ?2 AND season >= 0
             AND id != ?3 AND NOT (season = ?4 AND episode_number BETWEEN ?5 AND ?6)",
        )
        .map_err(|e| e.to_string())?;
    let rows: Vec<i64> = stmt
        .query_map(rusqlite::params![path_key, title_id, keep_id, season as i64, lo, hi], |r| r.get(0))
        .map_err(|e| e.to_string())?
        .flatten()
        .collect();
    drop(stmt);
    for sid in rows {
        merge_into(conn, keep_id, sid)?;
    }
    Ok(())
}

fn sweep_cross_title_dups(
    conn: &Connection,
    path_key: &str,
    title_id: i64,
    keep_id: i64,
) -> Result<(), String> {
    let mut stmt = conn
        .prepare(
            "SELECT id, watched, watched_at FROM episodes WHERE path_key = ?1 AND title_id != ?2",
        )
        .map_err(|e| e.to_string())?;
    let rows: Vec<(i64, i64, Option<String>)> = stmt
        .query_map(rusqlite::params![path_key, title_id], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })
        .map_err(|e| e.to_string())?
        .flatten()
        .collect();
    drop(stmt);
    // all of its state comes along (favourite, resume position, last played), not just watched
    for (did, _, _) in rows {
        merge_into(conn, keep_id, did)?;
    }
    Ok(())
}

/// What a folder entry is, a symlink or junction followed to its target (a show moved to
/// another drive and linked back); `true` when it was a link. `None`: unreadable, or a link
/// that leads nowhere.
fn entry_type(ent: &std::fs::DirEntry) -> Option<(std::fs::FileType, bool)> {
    let ft = ent.file_type().ok()?;
    if ft.is_symlink() {
        std::fs::metadata(ent.path()).ok().map(|m| (m.file_type(), true))
    } else {
        Some((ft, false))
    }
}

/// A linked folder is walked once: its resolved target is new (no loops through links).
fn first_visit(seen: &mut HashSet<PathBuf>, p: &Path) -> bool {
    std::fs::canonicalize(p).is_ok_and(|c| seen.insert(c))
}

/// The file is gone for sure, not just out of reach. The system has to say "not found" (not
/// "device not ready" or "access denied"), and when its folder is gone too, the nearest folder
/// above that still exists must have something in it: an empty one is most likely a mount
/// point whose drive or share isn't there (Linux leaves the folder behind). `dirs` caches the
/// verdict per folder.
fn surely_gone(file: &Path, dirs: &mut HashMap<PathBuf, bool>) -> bool {
    use std::io::ErrorKind::NotFound;
    match std::fs::metadata(file) {
        Ok(_) => return false,
        Err(e) if e.kind() != NotFound => return false,
        Err(_) => {}
    }
    let Some(parent) = file.parent() else { return true };
    if let Some(&known) = dirs.get(parent) {
        return known;
    }
    let verdict = match std::fs::metadata(parent) {
        // its own folder is still there: the file was deleted or moved
        Ok(m) => m.is_dir(),
        Err(e) if e.kind() != NotFound => false,
        Err(_) => {
            let mut at = parent.parent();
            loop {
                let Some(d) = at else { break true };
                match std::fs::read_dir(d) {
                    Ok(mut it) => break it.next().is_some(),
                    Err(e) if e.kind() == NotFound => at = d.parent(),
                    Err(_) => break false,
                }
            }
        }
    };
    dirs.insert(parent.to_path_buf(), verdict);
    verdict
}

// ---------------------------------------------------------------------------
// helpers (ported module functions)
// ---------------------------------------------------------------------------

static NUMBERED_ANCHOR_1: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?i)^(\d{1,2})[a-z]?[.\s]").unwrap());
static NUMBERED_ANCHOR_2: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?i)^(\d{1,2})[a-z]?\s*-").unwrap());
static ORDER_NUM_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"^\s*0*(\d{1,2})\s*[-_.)\s]").unwrap());

pub fn norm_name(s: &str) -> String {
    static NORM_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"[\s\-_.]+").unwrap());
    NORM_RE
        .replace_all(s.trim(), " ")
        .trim()
        .to_lowercase()
}

pub fn family_match(names: &[String], parent: &str) -> bool {
    if names.len() < 2 {
        return false;
    }
    let cleaned: Vec<String> = names.iter().map(|n| norm_name(&strip_group_tags(n))).collect();
    let prefix = shared_name_prefix(&cleaned);
    if prefix.len() < 6 {
        return false;
    }
    let parent_clean = norm_name(&strip_group_tags(parent));
    parent_clean.starts_with(&prefix) || prefix.starts_with(&parent_clean)
}

fn parent_base_guard(parent: &str) -> bool {
    let base = strip_numbering(&strip_group_tags(parent).trim().to_lowercase());
    !is_grouping_folder_name(&base) && !is_year_folder(&base)
}

pub fn consensus_seasons(children: &[String], parent: &str) -> bool {
    if children.len() < 2 {
        return false;
    }
    let loose: Vec<&String> = children
        .iter()
        .filter(|c| season_from_release_name(c).is_some())
        .collect();
    if loose.len() < 2 || loose.len() * 2 < children.len() {
        return false;
    }
    let parent_norm = norm_name(&strip_group_tags(parent));
    if parent_norm.len() >= 4
        && parent_base_guard(parent)
        && children.iter().any(|c| {
            norm_name(&strip_group_tags(c)).contains(&parent_norm)
        })
    {
        return true;
    }
    if parent_norm.len() >= 4
        && children.iter().any(|c| {
            norm_name(&strip_group_tags(c)).starts_with(&parent_norm)
        })
    {
        return true;
    }
    let prefix = shared_name_prefix(
        &loose
            .iter()
            .map(|c| norm_name(&strip_group_tags(c)))
            .collect::<Vec<_>>(),
    );
    prefix.len() >= 6
}

fn meta_folder_words() -> &'static [&'static str] {
    &[
        "making of",
        "documentary",
        "behind the scenes",
        "interview",
        "navigation",
        "nav",
        "menu",
        "credit",
        "bonus",
    ]
}

fn generic_specials() -> &'static [&'static str] {
    &[
        "ova", "ovas", "special", "specials", "extra", "extras", "sp", "other", "others",
        "bonus", "bonuses",
    ]
}

pub fn is_grouping_folder_name(base: &str) -> bool {
    const NAMES: &[&str] = &[
        "completed", "complete", "finished", "watched", "watching", "old", "new", "ongoing",
        "current", "seasonal", "airing", "dropped", "plan to watch", "planning", "ptw",
        "backlog", "to watch", "watchlist", "movies", "movie", "shows", "series", "anime",
        "unsorted", "uncategorized", "misc",
    ];
    NAMES.contains(&base)
}

fn subtree_has_video(folder: &Path) -> bool {
    let mut stack = vec![folder.to_path_buf()];
    let mut steps = 0u32;
    while let Some(dir) = stack.pop() {
        steps += 1;
        if steps > 5000 {
            return false; // pathological depth guard
        }
        if crate::is_protected_path(&dir) {
            continue;
        }
        if let Ok(rd) = std::fs::read_dir(&dir) {
            for ent in rd.flatten() {
                match entry_type(&ent) {
                    Some((ft, _)) if ft.is_dir() => stack.push(ent.path()),
                    Some((ft, _)) if ft.is_file() && is_video_extension(&ent.file_name().to_string_lossy()) => {
                        return true;
                    }
                    _ => {}
                }
            }
        }
    }
    false
}

fn same_path(a: &Path, b: &Path) -> bool {
    a == b
        || a.to_string_lossy().to_lowercase() == b.to_string_lossy().to_lowercase()
}

/// The season a folder inside a title gives its files (deepest folder first), and whether it is
/// one the user set (`overrides`: lower-case relative path → season, see [`folder_overrides`]).
fn segment_season(
    segments: &[String],
    absorb: &Option<Vec<String>>,
    absorb_map: &HashMap<String, u32>,
    overrides: &HashMap<String, u32>,
) -> (Option<u32>, bool) {
    // a bare 'Part 01' inside a season's folder ('S2/Part 01', 'S2/Part 02') is part of that
    // season, not a season of its own; alone it still names one
    static BARE_PART_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"(?i)^\s*(?:part|cour)[\s_.\-]*\d{1,2}\s*$").unwrap());
    let mut part_season: Option<u32> = None;
    for (index, segment) in segments.iter().enumerate().rev() {
        if !overrides.is_empty() {
            if let Some(&season) = overrides.get(&normalize_path(&segments[..=index].join("/"))) {
                return (Some(season), true);
            }
        }
        let mut season: Option<u32> = None;
        if let Some(children) = absorb {
            if index == 0 && children.contains(segment) {
                season = absorb_map.get(segment).copied();
            }
        }
        if season.is_none() {
            season = season_from_folder(segment);
        }
        if season.is_none() {
            season = season_from_release_name(segment);
        }
        if season.is_some() && index > 0 && part_season.is_none() && BARE_PART_RE.is_match(segment).unwrap_or(false) {
            part_season = season;
            continue;
        }
        // inside a specials folder ('NC/Ashveil Cantos II/ED Episode 05') it's all specials
        if season.is_some_and(|s| s > 0) && segments[..index].iter().any(|outer| season_from_folder(outer) == Some(0)) {
            return (Some(0), false);
        }
        if season.is_some() {
            return (season, false);
        }
    }
    (part_season, false)
}

/// The seasons the user set for folders of the title whose path key is `title_key`
/// (`folder_seasons`): lower-case relative path → season.
pub(crate) fn folder_overrides(conn: &Connection, title_key: &str) -> HashMap<String, u32> {
    let mut out = HashMap::new();
    let Ok(mut stmt) = conn.prepare("SELECT folder, season FROM folder_seasons WHERE title_path_key = ?1") else { return out };
    if let Ok(rows) = stmt.query_map([title_key], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))) {
        for (folder, season) in rows.flatten() {
            if let Ok(season) = u32::try_from(season) {
                out.insert(normalize_path(&folder), season);
            }
        }
    }
    out
}

pub fn absolutize(p: &Path) -> PathBuf {
    if p.is_absolute() {
        p.to_path_buf()
    } else {
        std::env::current_dir()
            .map(|cwd| cwd.join(p))
            .unwrap_or_else(|_| p.to_path_buf())
    }
}

// Keep json! import used
#[allow(unused)]
fn _unused(v: serde_json::Value) -> serde_json::Value {
    json!(v)
}


/// Another cut of an episode, not another copy of it: 'Extend Version', 'Extended Cut',
/// 'Director's Cut', or a retouched Blu-ray edition (the pattern's last alternative).
fn alternate_cut(filename: &str) -> bool {
    static ALT_RE: Lazy<Regex> = Lazy::new(|| {
        Regex::new(r"(?i)\bextend(?:ed)?[\s_.\-]*(?:ver(?:sion)?|cut|edition)\b|\bdirector'?s[\s_.\-]*cut\b").unwrap()
    });
    ALT_RE.is_match(filename).unwrap_or(false)
}

/// Which of two releases of one episode to show: a release before a TV recording ('… EP07
/// BS11.mp4': channel logo, ads, no subtitles), then the higher version ('Show - 07 v2' fixes
/// 'Show - 07').
fn release_rank(filename: &str) -> (bool, u32) {
    static TV_RE: Lazy<Regex> = Lazy::new(|| {
        Regex::new(r"(?i)(?<![a-z])(?:wowow|at-?x|tokyo[\s_.\-]?mx|bs11|nhk|tv[\s_.\-]?rip|hdtv)(?![a-z])").unwrap()
    });
    static VER_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"(?i)(?<=[\d\s_.\-\])])v(\d{1,2})(?![a-z\d])").unwrap());
    let stem = filename.rsplit_once('.').map_or(filename, |(s, _)| s);
    let version = VER_RE
        .captures(stem)
        .ok()
        .flatten()
        .and_then(|m| m.get(1)?.as_str().parse().ok())
        .unwrap_or(1);
    (!TV_RE.is_match(stem).unwrap_or(false), version)
}

static SPECIAL_WORD_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?i)\b(?:specials?|ovas?|oads?|movies?|films?|extras?|bonus|nc|ncop|nced|openings?|endings?|trailers?|pvs?|picture dramas?|others?)\b").unwrap()
});

/// Whether a folder or tab name reads as extras (Specials, OVAs, Other, Trailers, NC…) and
/// names no season ("Season 2 OVAs" is a season): such a folder that lost the specials slot
/// gets a tab after the real seasons.
pub fn is_extras_name(name: &str) -> bool {
    static SEASON: Lazy<Regex> = Lazy::new(|| Regex::new(r"(?i)\b(?:season|s\d+|part|cour)\b").unwrap());
    SPECIAL_WORD_RE.is_match(name).unwrap_or(false) && !SEASON.is_match(name).unwrap_or(false)
}

/// A special's name without its own number, version and bracketed tags, letters and digits only:
/// what tells one kind of special from another in a folder.
fn special_label(stem: &str) -> String {
    static TAGS: Lazy<Regex> = Lazy::new(|| Regex::new(r"\[[^\]]*\]|\([^)]*\)").unwrap());
    static VERSION: Lazy<Regex> = Lazy::new(|| Regex::new(r"(?i)(\d)\s*v\d+\b").unwrap());
    static LAST_NUMBER: Lazy<Regex> = Lazy::new(|| Regex::new(r"\d+(?!.*\d)").unwrap());
    let s = TAGS.replace_all(stem, " ");
    let s = VERSION.replace_all(&s, "$1");
    let s = LAST_NUMBER.replace(&s, "");
    s.chars().filter(|c| c.is_alphanumeric()).flat_map(char::to_lowercase).collect()
}

/// [`parse_filename`], with the show's own trailing number ('Corvanna 7', 'Gearwick 27') taken
/// out of the name first, so it's never read as the episode or a range's start ('Corvanna 7 - 08'
/// is episode 8, not 7 to 8). Falls back to the plain name.
fn parse_in_show(base: &str, show: &str) -> Option<ParseResult> {
    static SHOW_NUMBER: Lazy<Regex> = Lazy::new(|| Regex::new(r"^(.*?)[\s_.\-]*(\d+)$").unwrap());
    // a trailing season or part token is the folder's season, not the show's number
    static SEASON_TOKEN: Lazy<Regex> = Lazy::new(|| Regex::new(r"(?i)\b(?:s|season|part|cour|vol)[\s_.\-]*\d+$").unwrap());
    let plain = parse_filename(base);
    let show = show.trim();
    if SEASON_TOKEN.is_match(show).unwrap_or(false) {
        return plain;
    }
    let Ok(Some(c)) = SHOW_NUMBER.captures(show) else { return plain };
    let Some(number) = c.get(2).and_then(|m| m.as_str().parse::<f64>().ok()) else { return plain };
    // only when the plain reading took the show's number for the episode
    if !plain.as_ref().is_some_and(|p| p.episode_number == number) {
        return plain;
    }
    let stem = c.get(1).map_or("", |m| m.as_str());
    if let Ok(re) = Regex::new(&format!(r"(?i)(?<![\w]){}(?![\w])", fancy_regex::escape(show))) {
        if let Ok(Some(m)) = re.find(base) {
            let stripped = format!("{}{}{}", &base[..m.start()], stem, &base[m.end()..]);
            if let Some(r) = parse_filename(&stripped) {
                return Some(r);
            }
            // 'Gearwick 27 - OVA': the show's number was the only one, so the special is
            // unnumbered (it was special 27)
            if named_special(&stripped) {
                return None;
            }
        }
    }
    plain
}

/// Watch state left on a missing file's row moves to the live row that is the same file moved:
/// same size and name, a modified time equal or off by whole quarter hours up to 14 hours (rows
/// from the old app kept local time, this one keeps UTC), and no state of its own. Only a pair
/// that fits each other alone moves (two live copies, or two orphans of one file, stay put). The
/// emptied row goes. Returns how many moved.
pub(crate) fn carry_moved_state(conn: &rusqlite::Connection) -> usize {
    type Row = (i64, i64, String, String);
    let rows = |sql: &str| -> Vec<Row> {
        conn.prepare(sql)
            .and_then(|mut st| st.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))).map(|it| it.flatten().collect()))
            .unwrap_or_default()
    };
    let orphans = rows(
        "SELECT id, file_size, coalesce(file_mtime, ''), file_path FROM episodes
         WHERE missing = 1 AND (watched = 1 OR position_ms > 0 OR coalesce(favorite, 0) = 1 OR last_played_at IS NOT NULL)",
    );
    if orphans.is_empty() {
        return 0;
    }
    let fresh = rows(
        "SELECT id, file_size, coalesce(file_mtime, ''), file_path FROM episodes
         WHERE missing = 0 AND watched = 0 AND position_ms = 0 AND coalesce(favorite, 0) = 0 AND last_played_at IS NULL",
    );
    let base = |p: &str| Path::new(p).file_name().map(|s| s.to_string_lossy().to_lowercase()).unwrap_or_default();
    let when = |m: &str| chrono::NaiveDateTime::parse_from_str(m, "%Y-%m-%dT%H:%M:%S").ok();
    let same = |a: &Row, b: &Row| {
        a.1 == b.1
            && base(&a.3) == base(&b.3)
            && matches!((when(&a.2), when(&b.2)), (Some(x), Some(y)) if {
                let d = (x - y).num_seconds().abs();
                d % 900 == 0 && d <= 14 * 3600
            })
    };
    let fits: Vec<(i64, Vec<i64>)> = orphans.iter().map(|o| (o.0, fresh.iter().filter(|f| same(o, f)).map(|f| f.0).collect())).collect();
    let mut moved = 0;
    for (oid, to) in &fits {
        let [to] = to[..] else { continue };
        if fits.iter().filter(|(_, t)| t.contains(&to)).count() != 1 {
            continue;
        }
        let done = conn.execute(
            "UPDATE episodes SET (watched, watched_at, position_ms, last_played_at, favorite) =
               (SELECT watched, watched_at, position_ms, last_played_at, favorite FROM episodes WHERE id = ?1)
             WHERE id = ?2 AND watched = 0 AND position_ms = 0 AND last_played_at IS NULL AND coalesce(favorite, 0) = 0",
            rusqlite::params![oid, to],
        );
        if done == Ok(1) {
            let _ = conn.execute("DELETE FROM episodes WHERE id = ?1", [oid]);
            moved += 1;
        }
    }
    moved
}

/// Which of the folders claiming one season slot keeps it (lowest first). A season's own number:
/// the folder without special words ('Tsukiwara Relay S1 - Brass Ribbon' over 'S1 OVAs - Brass
/// Ribbon'). The specials slot: Specials, then OVAs/OADs, then movies (their files go to the
/// specials tab wherever they sit), then the rest (extras, OP/ED, trailers).
fn slot_keeper_rank(child: &str, slot: u32) -> u8 {
    let lower = child.to_lowercase();
    let has = |w: &str| Regex::new(&format!(r"\b{w}\b")).ok().and_then(|r| r.is_match(&lower).ok()).unwrap_or(false);
    if slot > 0 {
        return SPECIAL_WORD_RE.is_match(child).unwrap_or(false) as u8;
    }
    if has("specials?") {
        0
    } else if has("ovas?") || has("oads?") {
        1
    } else if has("movies?") || has("films?") {
        2
    } else {
        3
    }
}

/// Seasons of a folder whose files only fill holes in season 1: a release that counts the
/// whole franchise ('Ferngate Lanterns - S11E34' beside '… - 33' and '… - 41').
/// `files` is (season, number, fixed): ranges, OP/ED and season-folder files are fixed. The
/// season must skip past seasons the folder lacks (11 with no 2..10), so a real season 2 never
/// moves.
pub(crate) fn franchise_numbered_seasons(files: &[(u32, f64, bool)]) -> Vec<u32> {
    let whole = |n: f64| (n.fract() == 0.0 && n > 0.0).then_some(n as i64);
    let first: HashSet<i64> = files.iter().filter(|f| f.0 == 1).filter_map(|f| whole(f.1)).collect();
    let (Some(&lo), Some(&hi)) = (first.iter().min(), first.iter().max()) else { return Vec::new() };
    if first.len() < 6 {
        return Vec::new();
    }
    let seasons: HashSet<u32> = files.iter().map(|f| f.0).collect();
    let mut out: Vec<u32> = seasons
        .iter()
        .copied()
        .filter(|&s| s >= 3 && (2..s).all(|k| !seasons.contains(&k)))
        .filter(|&s| {
            let mine: Vec<&(u32, f64, bool)> = files.iter().filter(|f| f.0 == s).collect();
            let mut seen = HashSet::new();
            mine.iter().all(|f| {
                !f.2 && whole(f.1).is_some_and(|n| n > lo && n < hi && !first.contains(&n) && seen.insert(n))
            })
        })
        .collect();
    out.sort_unstable();
    out
}

#[cfg(test)]
mod tests {
    #[test]
    fn extras_folders_read_as_extras_and_seasons_do_not() {
        for n in ["Other", "Trailers", "Extras", "NC", "PVs", "Bonus"] {
            assert!(super::is_extras_name(n), "{n}");
        }
        for n in ["Season 2", "Season 1 OVAs", "Part 2", "S2 Extras", "Velmora"] {
            assert!(!super::is_extras_name(n), "{n}");
        }
    }

    #[test]
    fn the_likeliest_folder_keeps_a_contested_slot() {
        let keeper = |slot: u32, kids: &[&str]| {
            let mut v: Vec<&str> = kids.to_vec();
            v.sort_by_key(|c| (slot_keeper_rank(c, slot), c.to_lowercase()));
            v[0].to_string()
        };
        assert_eq!(keeper(1, &["[Pellmoor] Tsukiwara Relay S1 OVAs - Brass Ribbon (2014)", "[Pellmoor] Tsukiwara Relay S1 - Brass Ribbon"]), "[Pellmoor] Tsukiwara Relay S1 - Brass Ribbon");
        assert_eq!(keeper(0, &["3d - Extras", "4a - Specials (2019)"]), "4a - Specials (2019)");
        assert_eq!(keeper(0, &["Movies", "Specials"]), "Specials");
        assert_eq!(keeper(0, &["Other", "Specials", "Trailers"]), "Specials");
        assert_eq!(keeper(0, &["NC", "Movies"]), "Movies");
        assert_eq!(keeper(0, &["Quillborne OVA", "Quillborne Movies", "Quillborne OADs"]), "Quillborne OADs");
        assert_eq!(keeper(0, &["Movie", "OVA"]), "OVA");
        assert_eq!(keeper(0, &["OVAs", "Extras"]), "OVAs");
    }

    #[test]
    fn a_release_numbered_across_the_franchise_joins_season_one() {
        let mut files: Vec<(u32, f64, bool)> = (1..=33).map(|n| (1, n as f64, false)).collect();
        files.push((1, 36.0, false));
        files.push((1, 41.0, false));
        files.extend([34, 35, 37, 38, 39, 40].map(|n| (11, n as f64, false)));
        assert_eq!(franchise_numbered_seasons(&files), vec![11]);
        // a real season 2, a season the folder already has in between, a clash, a season folder
        let mut two = files.clone();
        two.iter_mut().filter(|f| f.0 == 11).for_each(|f| f.0 = 2);
        assert!(franchise_numbered_seasons(&two).is_empty());
        let mut between = files.clone();
        between.push((6, 1.0, false));
        assert!(franchise_numbered_seasons(&between).is_empty());
        let mut clash = files.clone();
        clash.push((11, 9.0, false));
        assert!(franchise_numbered_seasons(&clash).is_empty());
        let mut folder = files.clone();
        folder.iter_mut().filter(|f| f.0 == 11).for_each(|f| f.2 = true);
        assert!(franchise_numbered_seasons(&folder).is_empty());
    }

    use super::*;
    use crate::db::Db;

    // No app, watcher, scanner worker, collection root, or live DB is opened.
    struct Fixture {
        root: PathBuf,
        scanner: Scanner,
    }

    impl Fixture {
        fn new() -> Self {
            let root = std::env::temp_dir().join(format!(
                "al_numbering_{}_{}", std::process::id(),
                SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos(),
            ));
            std::fs::create_dir(&root).unwrap();
            let db = Arc::new(Db::new(root.join("test.db")).unwrap());
            let (tx, _rx) = channel();
            Self {
                root,
                scanner: Scanner::build(db, crate::events::EventBus::default(), tx),
            }
        }

        fn video(&self, relative: &str) -> PathBuf {
            let path = self.root.join(relative);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, b"test fixture, not media").unwrap();
            path
        }

        fn rows(&self) -> Vec<(u32, f64, String, Option<String>)> {
            let conn = self.scanner.db.conn().unwrap();
            let mut stmt = conn.prepare("SELECT season, episode_number, file_path, kind FROM episodes ORDER BY season,episode_number").unwrap();
            stmt.query_map([], |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?)))
                .unwrap().map(Result::unwrap).collect()
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            std::fs::remove_dir_all(&self.root).unwrap();
        }
    }

    #[test]
    fn episode_marker_respects_explicit_season_folder() {
        let f = Fixture::new();
        f.video("Show/Season 1/[Hollowmint] 404 - E01.mkv");
        let e09 = f.video("Show/Season 2/[Hollowmint] 404 - Larkspur Hour - E09v2.mkv");
        f.scanner.scan_title(&f.root.join("Show"), Some(vec!["Season 1".into(),"Season 2".into()]), None).unwrap();
        let rows = f.rows();
        assert_eq!(rows.iter().map(|r| (r.0,r.1)).collect::<Vec<_>>(), vec![(1,1.0),(2,9.0)]);
        assert!(rows.iter().any(|r| normalize_path(&r.2) == normalize_path(&e09.to_string_lossy()) && r.0 == 2 && r.1 == 9.0));
        // Without an explicit folder assignment, E09 defaults to Season 1.
        f.video("Loose/[Hollowmint] 404 - Larkspur Hour - E09v2.mkv");
        f.video("Loose/Show - S02E04v2.mkv");
        f.scanner.scan_title(&f.root.join("Loose"), None, None).unwrap();
        let rows = f.rows();
        assert!(rows.iter().any(|r| r.0 == 1 && r.1 == 9.0));
        assert!(rows.iter().any(|r| r.0 == 2 && r.1 == 4.0));
    }

    #[test]
    fn ovas_and_films_among_a_seasons_episodes_are_specials_and_keep_their_state() {
        let f = Fixture::new();
        for n in 1..=10 {
            f.video(&format!("Show/[Group] Show - {n:02}.mkv"));
        }
        f.video("Show/[Group] Show - 11 (OVA).mkv");
        f.video("Show/Show Special.mkv");
        f.video("Show/Show.Movie.Amber.Orchard.2018.1080p.WEB-DL.mkv");
        // an OVA series: nothing but tagged files stays a season
        f.video("Series/Series - 01 (OVA).mkv");
        f.video("Series/Series - 02 (OVA).mkv");
        f.video("Film/Film - Movie.mkv");
        // a film beside the episodes with nothing in its name to say so
        f.video("Show/Show - Copperwind Rally/Show - Copperwind Rally.mkv");
        f.scanner.scan_title(&f.root.join("Show"), None, None).unwrap();
        let rows = f.rows();
        let name = |r: &(u32, f64, String, Option<String>)| Path::new(&r.2).file_name().unwrap().to_string_lossy().into_owned();
        assert_eq!(rows.iter().filter(|r| r.0 == 1).count(), 10);
        let specials: Vec<(f64, String)> = rows.iter().filter(|r| r.0 == 0).map(|r| (r.1, name(r))).collect();
        assert_eq!(
            specials,
            vec![
                (1.0, "[Group] Show - 11 (OVA).mkv".to_string()),
                (2.0, "Show - Copperwind Rally.mkv".to_string()),
                (3.0, "Show Special.mkv".to_string()),
                (4.0, "Show.Movie.Amber.Orchard.2018.1080p.WEB-DL.mkv".to_string())
            ]
        );
        // a rescan keeps them there, with their watch state
        let conn = f.scanner.db.conn().unwrap();
        conn.execute("UPDATE episodes SET watched = 1, position_ms = 6400 WHERE season = 0 AND episode_number = 3", []).unwrap();
        f.scanner.scan_title(&f.root.join("Show"), None, None).unwrap();
        let state: (i64, i64) = conn
            .query_row("SELECT watched, position_ms FROM episodes WHERE file_path LIKE '%Show Special.mkv'", [], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap();
        assert_eq!(state, (1, 6400));
        f.scanner.scan_title(&f.root.join("Series"), None, None).unwrap();
        f.scanner.scan_title(&f.root.join("Film"), None, None).unwrap();
        let rows = f.rows();
        assert!(rows.iter().filter(|r| r.2.contains("Series")).all(|r| r.0 == 1));
        assert!(rows.iter().filter(|r| r.2.contains("Film")).all(|r| r.0 == 1));
    }

    #[test]
    fn a_renamed_show_folder_keeps_its_watch_state() {
        let f = Fixture::new();
        for n in 1..=3 {
            f.video(&format!("Quillmere/[Saltreed] Quillmere Days - {n:02}.mkv"));
        }
        f.scanner.scan_title(&f.root.join("Quillmere"), None, None).unwrap();
        let conn = f.scanner.db.conn().unwrap();
        conn.execute("UPDATE episodes SET watched = 1, watched_at = 'then', favorite = 1 WHERE episode_number = 1", []).unwrap();
        conn.execute("UPDATE episodes SET position_ms = 48000, last_played_at = 'now' WHERE episode_number = 2", []).unwrap();
        std::fs::rename(f.root.join("Quillmere"), f.root.join("Quillmere Days")).unwrap();
        f.scanner.scan_title(&f.root.join("Quillmere Days"), None, None).unwrap();
        let state: Vec<(String, f64, i64, i64, i64)> = conn
            .prepare("SELECT t.name, e.episode_number, e.watched, e.position_ms, e.favorite FROM episodes e JOIN titles t ON t.id = e.title_id ORDER BY e.episode_number")
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        assert_eq!(
            state,
            vec![
                ("Quillmere Days".to_string(), 1.0, 1, 0, 1),
                ("Quillmere Days".to_string(), 2.0, 0, 48000, 0),
                ("Quillmere Days".to_string(), 3.0, 0, 0, 0)
            ]
        );
    }

    #[test]
    fn a_shows_own_number_other_kinds_of_special_and_creditless_folders() {
        let f = Fixture::new();
        // 'Corvanna 14 - 15' is episode 15, not 14 to 15
        for n in [1, 14, 15] {
            f.video(&format!("Corvanna 14/[Q] Corvanna 14 - {n:02} (BD 1920x1080).mkv"));
        }
        f.scanner.scan_title(&f.root.join("Corvanna 14"), None, None).unwrap();
        // a folder's season token is no show number: 'Show S3 - 04' stays season 3
        f.video("Lumenhart S3/[Talon] Lumenhart S3 - 04 (1080p).mkv");
        f.video("Lumenhart S3/[Talon] Lumenhart S3 - 05 (1080p).mkv");
        f.scanner.scan_title(&f.root.join("Lumenhart S3"), None, None).unwrap();
        assert!(f.rows().iter().filter(|r| r.2.contains("Lumenhart")).all(|r| r.0 == 3), "{:?}", f.rows());
        assert_eq!(f.rows().iter().filter(|r| r.2.contains("Corvanna")).map(|r| (r.0, r.1)).collect::<Vec<_>>(), vec![(1, 1.0), (1, 14.0), (1, 15.0)]);
        // S02's OVA1 beside S01's, an OVA beside a Special of the same number
        for file in ["OVA/Saltpan Diner! S01 - OVA1.mkv", "OVA/Saltpan Diner! S02 - OVA1.mkv", "Brasswing - OVA - 01.mkv", "Brasswing - Special - 01.mkv", "Saltpan Diner - 01.mkv"] {
            f.video(&format!("Saltpan Diner/{file}"));
        }
        f.scanner.scan_title(&f.root.join("Saltpan Diner"), None, None).unwrap();
        assert_eq!(f.rows().iter().filter(|r| r.2.contains("Saltpan Diner") && r.0 == 0).count(), 4, "{:?}", f.rows());
        // creditless files in an NC folder above a season's are specials, not that season
        f.video("Ashveil/Ashveil Cantos II/Ashveil Cantos II - 05.mkv");
        f.video("Ashveil/NC/Ashveil Cantos II/ED Episode 05.mkv");
        f.scanner.scan_title(&f.root.join("Ashveil"), None, None).unwrap();
        let ashveil: Vec<(u32, String)> = f.rows().into_iter().filter(|r| r.2.contains("Ashveil"))
            .map(|r| (r.0, Path::new(&r.2).file_name().unwrap().to_string_lossy().into_owned())).collect();
        assert!(ashveil.contains(&(0, "ED Episode 05.mkv".to_string())) && ashveil.iter().any(|b| b.0 >= 1 && b.1 == "Ashveil Cantos II - 05.mkv"), "{ashveil:?}");
    }

    #[test]
    fn a_special_moved_to_another_folder_takes_its_row_along() {
        let f = Fixture::new();
        f.video("Show/Season 1/Show - 01.mkv");
        f.video("Show/Season 1/Extras/Show - SP01.mkv");
        f.scanner.scan_title(&f.root.join("Show"), None, None).unwrap();
        let conn = f.scanner.db.conn().unwrap();
        conn.execute("UPDATE episodes SET position_ms = 5000 WHERE episode_number = 1 AND season = 0", []).unwrap();
        std::fs::create_dir_all(f.root.join("Show/Extras")).unwrap();
        std::fs::rename(f.root.join("Show/Season 1/Extras/Show - SP01.mkv"), f.root.join("Show/Extras/Show - SP01.mkv")).unwrap();
        f.scanner.scan_title(&f.root.join("Show"), None, None).unwrap();
        let sp: (String, i64) = conn.query_row("SELECT file_path, position_ms FROM episodes WHERE season = 0", [], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
        assert!(sp.0.ends_with(&format!("Show{}Extras{}Show - SP01.mkv", std::path::MAIN_SEPARATOR, std::path::MAIN_SEPARATOR)) && sp.1 == 5000, "{sp:?}");
    }

    #[test]
    fn part_folders_inside_a_season_folder_are_that_season() {
        let f = Fixture::new();
        f.video("Sorrelwick/Season 1/Sorrelwick - S01E01.mkv");
        for n in 1..=3 {
            f.video(&format!("Sorrelwick/Season 2/Part 1/Sorrelwick - S02E{n:02}.mkv"));
            f.video(&format!("Sorrelwick/Season 2/Part 2/Sorrelwick - S02E{:02}.mkv", n + 3));
        }
        f.scanner.scan_title(&f.root.join("Sorrelwick"), None, None).unwrap();
        let got: Vec<(u32, f64)> = f.rows().into_iter().map(|r| (r.0, r.1)).collect();
        assert_eq!(got, vec![(1, 1.0), (2, 1.0), (2, 2.0), (2, 3.0), (2, 4.0), (2, 5.0), (2, 6.0)]);
    }

    #[test]
    fn same_numbered_specials_of_two_series_folders_are_both_kept() {
        let f = Fixture::new();
        for series in ["Amberline", "Windmark"] {
            for n in 1..=2 {
                f.video(&format!("Fernhollow/Fernhollow {series}/[Brackwater] Fernhollow {series} - {n:02}.mkv"));
                f.video(&format!("Fernhollow/Fernhollow {series}/Specials/[Brackwater] Fernhollow {series} Special - {n:02}.mkv"));
            }
        }
        f.scanner.scan_title(&f.root.join("Fernhollow"), None, None).unwrap();
        let specials: Vec<(f64, String)> = f.rows().into_iter().filter(|r| r.0 == 0)
            .map(|(_, e, p, _)| (e, Path::new(&p).file_name().unwrap().to_string_lossy().into_owned()))
            .collect();
        assert_eq!(specials, vec![
            (1.0, "[Brackwater] Fernhollow Amberline Special - 01.mkv".to_string()),
            (2.0, "[Brackwater] Fernhollow Amberline Special - 02.mkv".to_string()),
            (3.0, "[Brackwater] Fernhollow Windmark Special - 01.mkv".to_string()),
            (4.0, "[Brackwater] Fernhollow Windmark Special - 02.mkv".to_string()),
        ]);
        // a second scan places them the same
        let before = f.rows();
        f.scanner.scan_title(&f.root.join("Fernhollow"), None, None).unwrap();
        assert_eq!(f.rows(), before);
    }

    #[test]
    fn two_files_of_one_episode_show_the_better_and_alternate_cuts_go_to_specials() {
        let f = Fixture::new();
        for n in 1..=3 {
            f.video(&format!("Show/[Group] Show - S01E{n:02}.mkv"));
        }
        // a v2 beats its v1; a release beats a TV recording (the recording sorts last)
        f.video("Show/[Group] Show - S01E02 v2.mkv");
        f.video("Show/Show EP03 BS11.mp4");
        // an alternate cut sits in Specials, not hidden
        f.video("Show/S01E01-SHOW [Extended Cut] [8103A364].mkv");
        f.video("Show/[Pebblerun] Show - 03 (Directors Cut) [3451DA23].mkv");
        // an OVA numbered like a TV episode is a special, as before
        f.video("Show/[BD] Show OVA 第01話「OVA」.mkv");
        f.scanner.scan_title(&f.root.join("Show"), None, None).unwrap();
        let names = |season: u32| -> Vec<(f64, String)> {
            f.rows().into_iter().filter(|r| r.0 == season)
                .map(|(_, e, p, _)| (e, Path::new(&p).file_name().unwrap().to_string_lossy().into_owned()))
                .collect()
        };
        assert_eq!(names(1), vec![
            (1.0, "[Group] Show - S01E01.mkv".to_string()),
            (2.0, "[Group] Show - S01E02 v2.mkv".to_string()),
            (3.0, "[Group] Show - S01E03.mkv".to_string()),
        ]);
        let specials = names(0);
        assert_eq!(specials.len(), 3, "{specials:?}");
        for name in ["S01E01-SHOW [Extended Cut] [8103A364].mkv", "[Pebblerun] Show - 03 (Directors Cut) [3451DA23].mkv", "[BD] Show OVA 第01話「OVA」.mkv"] {
            assert!(specials.iter().any(|(_, n)| n == name), "{name} not in {specials:?}");
        }
        let before = f.rows();
        f.scanner.scan_title(&f.root.join("Show"), None, None).unwrap();
        assert_eq!(f.rows(), before);
        // with the plain episode gone, the alternate cut is the episode
        std::fs::remove_file(f.root.join("Show/[Group] Show - S01E03.mkv")).unwrap();
        std::fs::remove_file(f.root.join("Show/Show EP03 BS11.mp4")).unwrap();
        f.scanner.scan_title(&f.root.join("Show"), None, None).unwrap();
        assert!(names(1).contains(&(3.0, "[Pebblerun] Show - 03 (Directors Cut) [3451DA23].mkv".to_string())));
    }

    #[test]
    fn the_parts_of_one_split_episode_all_show() {
        let f = Fixture::new();
        f.video("Kestrova/Lowtide OVAs/Kestrova Lowtide OVA 01.mkv");
        for p in 1..=2 {
            f.video(&format!("Kestrova/Lowtide OVAs/Kestrova Lowtide OVA 02 pt.{p}.mp4"));
        }
        f.video("Kestrova/Lowtide OVAs/Kestrova Lowtide OVA 03.mkv");
        f.scanner.scan_title(&f.root.join("Kestrova"), None, None).unwrap();
        let rows: Vec<(u32, f64)> = f.rows().into_iter().filter(|r| r.2.contains("Lowtide")).map(|r| (r.0, r.1)).collect();
        assert_eq!(rows, vec![(0, 1.0), (0, 2.1), (0, 2.2), (0, 3.0)]);
    }

    #[test]
    fn a_set_of_specials_that_clashes_moves_whole_and_keeps_its_order() {
        let f = Fixture::new();
        for n in 1..=6 {
            f.video(&format!("Rookmoor/Rookmoor Fencing/Rookmoor Fencing - {n:02}.mkv"));
        }
        for n in 1..=3 {
            f.video(&format!("Rookmoor/Rookmoor Fencing/Rookmoor Fencing - OVA {n:02}.mkv"));
            f.video(&format!("Rookmoor/Bonus/Rookmoor Fencing - Special {n:02}.mkv"));
        }
        f.scanner.scan_title(&f.root.join("Rookmoor"), None, None).unwrap();
        let got: Vec<(f64, String)> = f.rows().into_iter().filter(|r| r.0 == 0)
            .map(|(_, e, p, _)| (e, Path::new(&p).file_stem().unwrap().to_string_lossy().rsplit(" - ").next().unwrap().to_string()))
            .collect();
        let want: Vec<(f64, String)> = [(1.0, "Special 01"), (2.0, "Special 02"), (3.0, "Special 03"), (4.0, "OVA 01"), (5.0, "OVA 02"), (6.0, "OVA 03")]
            .into_iter().map(|(e, s)| (e, s.to_string())).collect();
        assert_eq!(got, want);
    }

    #[test]
    fn an_ova_named_only_by_the_shows_number_is_no_special_of_that_number() {
        let f = Fixture::new();
        for n in 1..=3 {
            f.video(&format!("Gearwick 27/Season 2/[Ironfern] Gearwick 27 - S02E{n:02}.mkv"));
        }
        f.video("Gearwick 27/Season 2/Extras/[Ironfern] Gearwick 27 - OVA.mkv");
        f.scanner.scan_title(&f.root.join("Gearwick 27"), None, None).unwrap();
        let ova: Vec<(u32, f64)> = f.rows().into_iter().filter(|r| r.2.contains("OVA")).map(|r| (r.0, r.1)).collect();
        assert_eq!(ova, vec![(0, 1.0)]);
    }

    #[test]
    fn a_special_named_s00_in_a_seasons_folder_stays_a_special() {
        let f = Fixture::new();
        for n in 1..=3 {
            f.video(&format!("Pallas Quorne/Season 1/[Group] Pallas Quorne - S01E{n:02}.mkv"));
        }
        f.video("Pallas Quorne/Season 1/Pallas Quorne - S00E03.mkv");
        f.video("Pallas Quorne/Season 2/[Group] Pallas Quorne - OVA 01.mkv");
        f.video("Pallas Quorne/Season 2/[Group] Pallas Quorne - S02E01v2.mkv");
        f.scanner.scan_title(&f.root.join("Pallas Quorne"), None, None).unwrap();
        let got: Vec<(u32, f64, String)> = f.rows().into_iter()
            .map(|(s, e, p, _)| (s, e, Path::new(&p).file_name().unwrap().to_string_lossy().chars().take(40).collect()))
            .collect();
        assert_eq!(got, vec![
            (0, 1.0, "[Group] Pallas Quorne - OVA 01.mkv".to_string()),
            (0, 3.0, "Pallas Quorne - S00E03.mkv".to_string()),
            (1, 1.0, "[Group] Pallas Quorne - S01E01.mkv".to_string()),
            (1, 2.0, "[Group] Pallas Quorne - S01E02.mkv".to_string()),
            (1, 3.0, "[Group] Pallas Quorne - S01E03.mkv".to_string()),
            (2, 1.0, "[Group] Pallas Quorne - S02E01v2.mkv".to_string()),
        ]);
    }

    #[test]
    fn a_file_moved_inside_its_show_keeps_its_watch_state() {
        // a show's film moved into a 'Movies' folder: a new slot, the old row left missing; its
        // row from the old app kept local time, five hours off this app's UTC
        let f = Fixture::new();
        for n in 1..=6 {
            f.video(&format!("Show/Show - {n:02}.mkv"));
        }
        f.video("Show/Show - 07.mkv");
        f.scanner.scan_title(&f.root.join("Show"), None, None).unwrap();
        let conn = f.scanner.db.conn().unwrap();
        let utc: String = conn.query_row("SELECT file_mtime FROM episodes WHERE file_path LIKE '%Show - 07.mkv'", [], |r| r.get(0)).unwrap();
        let local = chrono::NaiveDateTime::parse_from_str(&utc, "%Y-%m-%dT%H:%M:%S").unwrap() + chrono::Duration::hours(5);
        conn.execute(
            "UPDATE episodes SET position_ms = 513377, last_played_at = 'then', file_mtime = ?1 WHERE file_path LIKE '%Show - 07.mkv'",
            [local.format("%Y-%m-%dT%H:%M:%S").to_string()],
        ).unwrap();
        std::fs::create_dir_all(f.root.join("Show/Movies")).unwrap();
        std::fs::rename(f.root.join("Show/Show - 07.mkv"), f.root.join("Show/Movies/Show - 07.mkv")).unwrap();
        f.scanner.scan_title(&f.root.join("Show"), None, None).unwrap();
        conn.execute("UPDATE episodes SET missing = 1 WHERE file_path NOT LIKE '%Movies%' AND file_path LIKE '%Show - 07.mkv'", []).unwrap();
        // the other files (same size, same time, other names) are not it
        assert_eq!(carry_moved_state(&conn), 1, "{:?}", f.rows());
        let state: Vec<(String, i64, i64)> = conn
            .prepare("SELECT file_path, position_ms, missing FROM episodes WHERE position_ms > 0 OR missing = 1")
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        assert_eq!(state.len(), 1, "{state:?}");
        assert!(state[0].0.contains("Movies") && state[0].1 == 513377 && state[0].2 == 0, "{state:?}");
        // nothing left to carry: a second pass moves nothing
        assert_eq!(carry_moved_state(&conn), 0);
    }

    #[test]
    fn named_season_folders_keep_their_labels_and_grouping_through_season_consensus() {
        let f = Fixture::new();
        let first = "Season 1 - The Kettle Years";
        let second = "Season 2 - Harbour Lights";
        f.video(&format!("Fallowmere/{first}/Fallowmere - 001 - A Kettle on the Roof.mkv"));
        for file in [
            "Fallowmere - 030 - Gulls Over Brine Street.mkv",
            "Fallowmere - 031 - The Ferryman Counts Twice.mkv",
            "Fallowmere - 032 - Nine Bells, Then Supper.mkv",
        ] {
            f.video(&format!("Fallowmere/{second}/{file}"));
        }
        f.scanner.scan_title(&f.root.join("Fallowmere"), Some(vec![first.into(),second.into()]), None).unwrap();
        assert_eq!(f.rows().iter().map(|r| (r.0,r.1)).collect::<Vec<_>>(), vec![(1,1.0),(2,30.0),(2,31.0),(2,32.0)]);
        let labels: String = f.scanner.db.conn().unwrap().query_row("SELECT season_labels FROM titles", [], |r| r.get(0)).unwrap();
        let labels: serde_json::Value = serde_json::from_str(&labels).unwrap();
        assert_eq!(labels, json!({"1": first, "2": second}));
    }

    #[test]
    fn a_shows_own_movies_folder_keeps_its_tab() {
        let f = Fixture::new();
        let children = ["Marrowind Choir", "Marrowind Choir 2nd Season", "Marrowind Choir Movies", "Marrowind Choir OADs"];
        f.video("Marrowind/Marrowind Choir/[Fenn] Marrowind Choir - 01.mkv");
        f.video("Marrowind/Marrowind Choir 2nd Season/[Fenn] Marrowind Choir 2nd Season - 01.mkv");
        f.video("Marrowind/Marrowind Choir Movies/[Fenn] Marrowind Choir Movie 1 - Salt Wind.mkv");
        f.video("Marrowind/Marrowind Choir Movies/[Fenn] Marrowind Choir Movie 2 - Copper Sky.mkv");
        f.video("Marrowind/Marrowind Choir OADs/[Fenn] Marrowind Choir OAD - Lantern Rehearsal.mkv");
        f.scanner.scan_title(&f.root.join("Marrowind"), Some(children.iter().map(|c| c.to_string()).collect()), None).unwrap();
        let rows = f.rows();
        let season_of = |part: &str| rows.iter().filter(|r| r.2.contains(part)).map(|r| r.0).collect::<HashSet<_>>();
        let movies = season_of("Movie ");
        assert_eq!(movies.len(), 1, "{rows:?}");
        let movies = *movies.iter().next().unwrap();
        assert!(movies > 0 && !season_of("OAD").contains(&movies), "the films have a tab of their own: {rows:?}");
    }

    #[test]
    fn only_a_file_surely_gone_counts_as_missing() {
        let f = Fixture::new();
        let mut dirs = HashMap::new();
        // deleted from a folder still there
        let kept = f.video("Shows/Alpha/Alpha - 01.mkv");
        let deleted = f.root.join("Shows/Alpha/Alpha - 02.mkv");
        assert!(!surely_gone(&kept, &mut dirs));
        assert!(surely_gone(&deleted, &mut dirs));
        // its whole folder deleted, under a folder that still holds others
        assert!(surely_gone(&f.root.join("Shows/Beta/Beta - 01.mkv"), &mut dirs));
        // under an empty folder: a drive or share not mounted there
        std::fs::create_dir_all(f.root.join("External")).unwrap();
        assert!(!surely_gone(&f.root.join("External/Gamma/Gamma - 01.mkv"), &mut dirs));
    }

    #[test]
    fn a_deleted_episode_leaves_but_a_dropped_mount_keeps_its_rows() {
        let f = Fixture::new();
        let add = |folder: &str, file: &str, number: f64| {
            let dir = f.root.join(folder);
            let key = normalize_path(&dir.to_string_lossy());
            let tid = f.scanner.upsert_title(folder, &dir, &key).unwrap();
            let path = dir.join(file);
            if !path.exists() {
                std::fs::create_dir_all(&dir).unwrap();
                std::fs::write(&path, b"x").unwrap();
            }
            f.scanner.upsert_episodes(tid, &path, &ParseResult::new(1, number, None, "low")).unwrap();
            path
        };
        // a show with one episode deleted
        add("Shows/Alpha", "Alpha - 01.mkv", 1.0);
        let deleted = add("Shows/Alpha", "Alpha - 02.mkv", 2.0);
        std::fs::remove_file(&deleted).unwrap();
        // a show folder that is a mount point, left empty when its drive dropped out
        let unmounted = add("Shows/Mounted", "Mounted - 01.mkv", 1.0);
        std::fs::remove_file(&unmounted).unwrap();
        let conn = f.scanner.db.conn().unwrap();
        conn.execute("UPDATE episodes SET watched = 1", []).unwrap();
        f.scanner.flag_missing(std::slice::from_ref(&f.root));
        f.scanner.drop_gone_episodes(std::slice::from_ref(&f.root));
        let left: Vec<String> = f.rows().into_iter().map(|r| r.2).collect();
        assert_eq!(left.len(), 2, "{left:?}");
        assert!(left.iter().any(|p| p.ends_with("Alpha - 01.mkv")));
        assert!(left.iter().any(|p| p.ends_with("Mounted - 01.mkv")), "an empty show folder keeps its rows");
    }

    #[test]
    fn a_file_gone_mid_scan_is_skipped_not_fatal() {
        let f = Fixture::new();
        let folder = f.root.join("Vanishing");
        let kept = f.video("Vanishing/Vanishing - 01.mkv");
        let tid = f.scanner.upsert_title("Vanishing", &folder, &normalize_path(&folder.to_string_lossy())).unwrap();
        let gone = folder.join("Vanishing - 02.mkv");
        f.scanner.upsert_episodes(tid, &gone, &ParseResult::new(1, 2.0, None, "low")).unwrap();
        assert!(f.scanner.status().last_error.is_some_and(|e| e.contains("Vanishing - 02")));
        f.scanner.upsert_episodes(tid, &kept, &ParseResult::new(1, 1.0, None, "low")).unwrap();
        assert_eq!(f.rows().iter().map(|r| (r.0, r.1)).collect::<Vec<_>>(), vec![(1, 1.0)], "only the file still there");
    }

    #[test]
    fn narrative_special_and_legacy_ending_slot_are_reconciled_by_file_without_state_loss() {
        for existing_special in [false,true] {
            let f=Fixture::new();
            let folder=f.root.join("Collection");
            let special=f.video("Collection/Ashcombe Bonus/Ashcombe - SP04.mkv");
            let ending=f.video("Collection/Tidecallers Creditless/Tidecallers - NCED 2.mkv");
            let tid=f.scanner.upsert_title("Collection", &folder, &normalize_path(&folder.to_string_lossy())).unwrap();
            let mut legacy=ParseResult::new(0,4.0,None,"low");
            legacy.kind=Some("oped".into());
            f.scanner.upsert_episodes(tid,&ending,&legacy).unwrap();
            if existing_special {
                f.scanner.upsert_episodes(tid,&special,&ParseResult::new(0,13.0,None,"low")).unwrap();
            }
            let conn=f.scanner.db.conn().unwrap();
            conn.execute("UPDATE episodes SET watched=1,favorite=1,position_ms=42000,duration_ms=90000,watched_at='watched',last_played_at='played'", []).unwrap();
            let snapshot=|| {
                let mut stmt=conn.prepare("SELECT id,path_key,watched,favorite,position_ms,duration_ms,watched_at,last_played_at FROM episodes ORDER BY id").unwrap();
                stmt.query_map([],|r| Ok((r.get::<_,i64>(0)?,r.get::<_,String>(1)?,r.get::<_,i64>(2)?,r.get::<_,i64>(3)?,r.get::<_,i64>(4)?,r.get::<_,Option<i64>>(5)?,r.get::<_,Option<String>>(6)?,r.get::<_,Option<String>>(7)?)))
                    .unwrap().map(Result::unwrap).collect::<Vec<_>>()
            };
            let before=snapshot();
            f.scanner.scan_title(&folder,None,None).unwrap();
            assert!(f.scanner.status().last_error.is_none());
            let rows=f.rows();
            assert_eq!(rows.len(),2);
            assert!(rows.iter().any(|r| r.0==0 && r.1==4.0 && r.3.is_none() && normalize_path(&r.2)==normalize_path(&special.to_string_lossy())));
            assert!(rows.iter().any(|r| r.0==0 && r.1!=4.0 && r.3.as_deref()==Some("oped") && normalize_path(&r.2)==normalize_path(&ending.to_string_lossy())));
            let after=snapshot();
            for row in &before { assert!(after.contains(row), "indexed file must retain its ID and all personal state"); }
            let stable=f.rows();
            f.scanner.scan_title(&folder,None,None).unwrap();
            assert!(f.scanner.status().last_error.is_none());
            assert_eq!(f.rows(),stable,"repeated scans must preserve the two distinct identities");
            assert_eq!(snapshot(),after);
        }
    }

    #[test]
    fn walks_never_descend_into_index_or_resolve_inside_protected_dirs() {
        let f = Fixture::new();
        f.video("Lib/Show/Show - 01.mkv");
        f.video("Lib/Guarded/Other/Other - 01.mkv");
        f.video("Lib/Guarded/Other/Other - 02.mkv");
        f.video("Lib/Mixed/Guarded2/Inner - 01.mkv");
        f.video("Lib/Mixed/Visible/Visible - 01.mkv");
        crate::add_protected_dir(f.root.join("Lib").join("Guarded"));
        crate::add_protected_dir(f.root.join("Lib").join("Mixed").join("Guarded2"));
        f.scanner.scan_root(&f.root.join("Lib")).unwrap();
        let rows = f.rows();
        assert!(!rows.is_empty());
        assert!(
            rows.iter().all(|r| !r.2.contains("Guarded")),
            "nothing inside a protected dir is indexed: {:?}",
            rows
        );
        // a direct title scan of a protected folder is a no-op
        f.scanner.scan_title(&f.root.join("Lib").join("Guarded").join("Other"), None, None).unwrap();
        assert!(f.rows().iter().all(|r| !r.2.contains("Guarded")));
        // the watcher's folder resolution refuses them too
        assert_eq!(f.scanner.resolve_title_folder(&f.root.join("Lib").join("Guarded").join("Other")), None);
        assert!(!subtree_has_video(&f.root.join("Lib").join("Guarded")));
        assert!(f.scanner.status().walk_errors.iter().any(|e| e.contains("protected")));
    }

    #[test]
    fn single_flight_full_scans() {
        let f = Fixture::new();
        f.scanner.enqueue_full("a");
        f.scanner.enqueue_full("b"); // deduped while queued
        assert!(!f.scanner.enqueue_full_if_idle("reconciliation"), "queued → not idle");
        assert!(f.scanner.full_scan_pending());
        {
            let mut st = f.scanner.state.lock();
            st.full_pending = false;
            st.full_running = true; // as when the job has started
        }
        assert!(
            !f.scanner.enqueue_full_if_idle("reconciliation"),
            "a reconcile never queues behind a running full scan"
        );
        f.scanner.enqueue_full("button"); // the user may still queue one more
        assert!(f.scanner.state.lock().full_pending);
    }

    #[test]
    fn other_extras_preserve_decimal_and_range_identifiers() {
        let f = Fixture::new();
        f.video("Show/Extras/Show - S00E09.5v2.mkv");
        f.video("Show/Extras/Show - S00E03-E04v2.mkv");
        f.scanner.scan_title(&f.root.join("Show"), None, None).unwrap();
        assert_eq!(f.rows().iter().map(|r| (r.0,r.1)).collect::<Vec<_>>(), vec![(0,3.0),(0,4.0),(0,9.5)]);
    }

    #[test]
    fn indexed_special_version_is_retained_when_another_release_appears() {
        let f = Fixture::new();
        let version = f.video("Show/Extras/Show - SP03v2.mkv");
        f.scanner.scan_title(&f.root.join("Show"), None, None).unwrap();
        f.video("Show/Extras/Show - SP03.mkv");
        f.scanner.scan_title(&f.root.join("Show"), None, None).unwrap();
        let rows = f.rows();
        assert_eq!(rows.len(), 1);
        assert_eq!((rows[0].0, rows[0].1), (0, 3.0));
        assert_eq!(normalize_path(&rows[0].2), normalize_path(&version.to_string_lossy()));
        assert!(f.scanner.status().last_error.unwrap().contains("Duplicate special 3"));
    }

    #[test]
    fn a_two_episode_file_that_moves_keeps_each_episodes_state_and_rescans_heal_parked_rows() {
        let f = Fixture::new();
        f.video("Show/Show - 01-02.mkv");
        f.video("Show/Show - 03.mkv");
        f.scanner.scan_title(&f.root.join("Show"), None, None).unwrap();
        let conn = f.scanner.db.conn().unwrap();
        // an older scan had the file as season 2's 1-2, episode 2 half watched, episode 1 done
        conn.execute("UPDATE episodes SET season = 2, watched = 1, watched_at = 'w' WHERE episode_number = 1", []).unwrap();
        conn.execute("UPDATE episodes SET season = 2, position_ms = 777, last_played_at = 'p' WHERE episode_number = 2", []).unwrap();
        let ids: Vec<i64> = conn.prepare("SELECT id FROM episodes WHERE season = 2 ORDER BY episode_number").unwrap()
            .query_map([], |r| r.get(0)).unwrap().flatten().collect();
        f.scanner.scan_title(&f.root.join("Show"), None, None).unwrap();
        let state = |n: f64| -> (i64, i64, i64, i64) {
            conn.query_row("SELECT id, season, watched, position_ms FROM episodes WHERE episode_number = ?1 AND season = 1", [n], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))).unwrap()
        };
        assert_eq!(state(1.0), (ids[0], 1, 1, 0));
        assert_eq!(state(2.0), (ids[1], 1, 0, 777), "the second episode keeps its own row and progress");
        assert_eq!(f.rows().len(), 3);

        // a scan that stopped partway left a row parked: the next scan puts it back
        conn.execute("UPDATE episodes SET season = -2 WHERE episode_number = 3", []).unwrap();
        f.scanner.scan_title(&f.root.join("Show"), None, None).unwrap();
        assert_eq!(conn.query_row("SELECT COUNT(*) FROM episodes WHERE season < 0", [], |r| r.get::<_, i64>(0)).unwrap(), 0);
        assert_eq!(f.rows().len(), 3);
        drop(conn);
    }

    #[test]
    fn songs_in_an_op_ed_folder_are_op_ed_whatever_their_names() {
        assert!(crate::parser::is_op_ed_folder("NCOP"));
        assert!(crate::parser::is_op_ed_folder("Textless OPs and EDs"));
        assert!(crate::parser::is_op_ed_folder("[Fenn] Creditless Openings & Endings"));
        assert!(!crate::parser::is_op_ed_folder("Movies"));
        assert!(!crate::parser::is_op_ed_folder("Extras"));
        assert!(!crate::parser::is_op_ed_folder("Show Openings"));
        let f = Fixture::new();
        f.video("Show/Season 1/Show - 01.mkv");
        f.video("Show/NC/NCOP/01 - Saffron Static.mkv");
        f.video("Show/NC/NCED/01 - Lindenfall.mkv");
        f.video("Show/Movies/Show Movie - Pewter Garden (2012).mkv");
        f.scanner.scan_title(&f.root.join("Show"), None, None).unwrap();
        let rows = f.rows();
        let oped: Vec<&str> = rows.iter().filter(|r| r.3.as_deref() == Some("oped")).map(|r| r.2.as_str()).collect();
        assert_eq!(oped.len(), 2, "{rows:?}");
        assert!(oped.iter().all(|p| p.contains("NCOP") || p.contains("NCED")));
        assert_eq!(rows.len(), 4);
    }

    #[test]
    fn a_replaced_file_has_its_length_measured_again() {
        let f = Fixture::new();
        let ep = f.video("Show/Show - 01.mkv");
        f.scanner.scan_title(&f.root.join("Show"), None, None).unwrap();
        let conn = f.scanner.db.conn().unwrap();
        conn.execute("UPDATE episodes SET duration_ms = 7421905", []).unwrap();
        f.scanner.scan_title(&f.root.join("Show"), None, None).unwrap();
        let length = || conn.query_row("SELECT duration_ms FROM episodes", [], |r| r.get::<_, Option<i64>>(0)).unwrap();
        assert_eq!(length(), Some(7421905), "an unchanged file keeps its length");
        std::fs::write(&ep, b"another release of this episode, longer").unwrap();
        f.scanner.scan_title(&f.root.join("Show"), None, None).unwrap();
        assert_eq!(length(), None, "the new file's length is measured, not the old one's kept");
        drop(conn);
    }

    #[test]
    fn rows_follow_their_files_when_slots_change() {
        let f = Fixture::new();
        f.video("Show/Show - 01.mkv");
        f.video("Show/Show - 02.mkv");
        f.scanner.scan_title(&f.root.join("Show"), None, None).unwrap();
        let conn = f.scanner.db.conn().unwrap();
        let id_of = |n: &str| -> i64 { conn.query_row("SELECT id FROM episodes WHERE file_path LIKE ?1", [format!("%Show - {n}.mkv")], |r| r.get(0)).unwrap() };
        let (one, two) = (id_of("01"), id_of("02"));
        // an older scan had them the other way round, each with its own state
        conn.execute("UPDATE episodes SET season = -9 WHERE id = ?1", [one]).unwrap();
        conn.execute("UPDATE episodes SET episode_number = 1, watched = 1, watched_at = 'w' WHERE id = ?1", [two]).unwrap();
        conn.execute("UPDATE episodes SET season = 1, episode_number = 2, position_ms = 1111, favorite = 1, last_played_at = 'p' WHERE id = ?1", [one]).unwrap();
        f.scanner.scan_title(&f.root.join("Show"), None, None).unwrap();
        let state = |id: i64| -> (f64, i64, i64, i64) {
            conn.query_row("SELECT episode_number, watched, position_ms, favorite FROM episodes WHERE id = ?1", [id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))).unwrap()
        };
        assert_eq!(state(one), (1.0, 0, 1111, 1), "file 01 keeps its row and its own state");
        assert_eq!(state(two), (2.0, 1, 0, 0), "file 02 too");
        assert_eq!(f.rows().len(), 2);
        assert!(f.rows().iter().all(|r| r.0 == 1));
        drop(conn);
    }

    #[test]
    fn specials_keep_numbers_and_report_duplicate_without_overwriting_state() {
        let f = Fixture::new();
        for file in [
            "[Hollowmint] 404 - Cinder Lattice - SP01.mkv",
            "[Hollowmint] 404 - Cinder Lattice - SP02.mkv",
            "[Hollowmint] 404 - Cinder Lattice - SP03v2.mkv",
            "Show - NCOP01v2.mkv", "Show - ED02v2.mkv",
        ] { f.video(&format!("Show/Extras/{file}")); }
        f.scanner.scan_title(&f.root.join("Show"), None, None).unwrap();
        let conn = f.scanner.db.conn().unwrap();
        conn.execute("UPDATE episodes SET watched=1,favorite=1,position_ms=42000,last_played_at='2026-01-02',watched_at='2026-01-03' WHERE episode_number=2", []).unwrap();
        let before: (i64,String) = conn.query_row("SELECT id,file_path FROM episodes WHERE episode_number=2", [], |r| Ok((r.get(0)?,r.get(1)?))).unwrap();
        let duplicate = f.video("Show/Extras/[Hollowmint] 404 - Cinder-Lattice - SP02v2.mkv");
        f.scanner.scan_title(&f.root.join("Show"), None, None).unwrap();
        let rows = f.rows();
        assert_eq!(rows.len(), 5);
        assert_eq!(rows.iter().filter(|r| r.3.is_none()).map(|r| r.1).collect::<Vec<_>>(), vec![1.0,2.0,3.0]);
        assert_eq!(rows.iter().filter(|r| r.3.as_deref() == Some("oped")).count(), 2);
        assert!(rows.iter().all(|r| r.0 == 0 && r.1 < 404.0));
        assert!(f.scanner.status().last_error.unwrap().contains("Duplicate special 2"));
        let after: (i64,String,i64,i64,i64,String,String) = conn.query_row(
            "SELECT id,file_path,watched,favorite,position_ms,last_played_at,watched_at FROM episodes WHERE episode_number=2", [],
            |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?,r.get(5)?,r.get(6)?)),
        ).unwrap();
        assert_eq!(after, (before.0,before.1,1,1,42000,"2026-01-02".into(),"2026-01-03".into()));
        assert!(duplicate.is_file());
        let constraint = conn.execute(
            "INSERT INTO episodes(title_id,season,episode_number,file_path,path_key) SELECT title_id,season,episode_number,'duplicate','duplicate' FROM episodes WHERE episode_number=2", [],
        );
        assert!(constraint.is_err(), "existing uniqueness constraint must remain");
        drop(conn);
    }

    /// A folder season the user set ("Fix this show"), as `Library::set_folder_season` stores it.
    fn set_override(f: &Fixture, title: &str, folder: &str, season: Option<i64>) {
        let key = normalize_path(&f.root.join(title).to_string_lossy());
        let conn = f.scanner.db.conn().unwrap();
        match season {
            Some(s) => conn
                .execute("INSERT OR REPLACE INTO folder_seasons(title_path_key, folder, season) VALUES(?1, ?2, ?3)", rusqlite::params![key, folder, s])
                .unwrap(),
            None => conn.execute("DELETE FROM folder_seasons WHERE title_path_key = ?1 AND folder = ?2", rusqlite::params![key, folder]).unwrap(),
        };
    }

    fn season_of(f: &Fixture, file: &str) -> u32 {
        f.rows().iter().find(|r| r.2.replace('\\', "/").ends_with(file)).map(|r| r.0).unwrap()
    }

    #[test]
    fn a_folder_season_override_moves_its_files_and_keeps_their_watch_state() {
        let f = Fixture::new();
        f.video("Show/Season 2/Show - 01.mkv");
        f.video("Show/Season 2/Show - 02.mkv");
        f.video("Show/Show - 01.mkv");
        f.scanner.scan_title(&f.root.join("Show"), None, None).unwrap();
        assert_eq!(season_of(&f, "Season 2/Show - 01.mkv"), 2, "detected from the folder name");
        let conn = f.scanner.db.conn().unwrap();
        let id_of = |file: &str| -> i64 {
            conn.query_row("SELECT id FROM episodes WHERE replace(file_path, '\\', '/') LIKE ?1", [format!("%{file}")], |r| r.get(0)).unwrap()
        };
        let (one, two) = (id_of("Season 2/Show - 01.mkv"), id_of("Season 2/Show - 02.mkv"));
        conn.execute("UPDATE episodes SET watched = 1, watched_at = 'w', favorite = 1 WHERE id = ?1", [one]).unwrap();
        conn.execute("UPDATE episodes SET position_ms = 4321, last_played_at = 'p' WHERE id = ?1", [two]).unwrap();
        let state = |id: i64| -> (i64, f64, i64, i64, i64) {
            conn.query_row("SELECT season, episode_number, watched, position_ms, favorite FROM episodes WHERE id = ?1", [id], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
            })
            .unwrap()
        };

        // the user says the folder is season 3: its files move, each keeping its own row and state
        set_override(&f, "Show", "season 2", Some(3));
        f.scanner.scan_title(&f.root.join("Show"), None, None).unwrap();
        assert_eq!(state(one), (3, 1.0, 1, 0, 1));
        assert_eq!(state(two), (3, 2.0, 0, 4321, 0));
        assert_eq!(season_of(&f, "Show/Show - 01.mkv"), 1, "the title's own files stay");
        assert_eq!(f.rows().len(), 3);
        assert_eq!(conn.query_row("SELECT COUNT(*) FROM episodes WHERE season < 0", [], |r| r.get::<_, i64>(0)).unwrap(), 0, "nothing left parked");

        // specials (season 0) work the same way, and clearing the override brings the detection back
        set_override(&f, "Show", "season 2", Some(0));
        f.scanner.scan_title(&f.root.join("Show"), None, None).unwrap();
        assert_eq!((state(one).0, state(one).2), (0, 1));
        assert_eq!((state(two).0, state(two).3), (0, 4321));
        set_override(&f, "Show", "season 2", None);
        f.scanner.scan_title(&f.root.join("Show"), None, None).unwrap();
        assert_eq!(state(one), (2, 1.0, 1, 0, 1));
        assert_eq!(state(two), (2, 2.0, 0, 4321, 0));
        drop(conn);
    }

    #[test]
    fn a_folder_set_to_specials_joins_the_specials_folder_without_pushing_it_out() {
        let f = Fixture::new();
        let kids = ["OVA", "S1", "The Pumice Ledger"];
        f.video("Show/OVA/S01OAD01-Kettle.mkv");
        f.video("Show/OVA/S01OAD02-Drift.mkv");
        f.video("Show/S1/Show - 01.mkv");
        f.video("Show/S1/Show - 02.mkv");
        f.video("Show/The Pumice Ledger/Ledger - S01E01.mkv");
        f.video("Show/The Pumice Ledger/Ledger - S01E02.mkv");
        let absorb = || Some(kids.iter().map(|k| k.to_string()).collect::<Vec<_>>());
        set_override(&f, "Show", "the pumice ledger", Some(0));
        f.scanner.scan_title(&f.root.join("Show"), absorb(), None).unwrap();
        assert_eq!(season_of(&f, "OVA/S01OAD01-Kettle.mkv"), 0, "the OVA folder stays Specials");
        assert_eq!(season_of(&f, "The Pumice Ledger/Ledger - S01E02.mkv"), 0);
        assert_eq!(season_of(&f, "S1/Show - 01.mkv"), 1);
        let specials: Vec<f64> = f.rows().iter().filter(|r| r.0 == 0).map(|r| r.1).collect();
        assert_eq!(specials.len(), 4, "four specials, none sharing a number: {specials:?}");
    }

    #[test]
    fn an_overridden_folder_wins_a_contested_slot_and_the_others_move_around_it() {
        let f = Fixture::new();
        let kids = ["Season 1", "Season 2", "The Bonus Interlude"];
        for k in kids {
            f.video(&format!("Show/{k}/Show - 01.mkv"));
            f.video(&format!("Show/{k}/Show - 02.mkv"));
        }
        let absorb = || Some(kids.iter().map(|k| k.to_string()).collect::<Vec<_>>());
        f.scanner.scan_title(&f.root.join("Show"), absorb(), None).unwrap();
        assert_eq!(
            (season_of(&f, "Season 1/Show - 01.mkv"), season_of(&f, "Season 2/Show - 01.mkv"), season_of(&f, "The Bonus Interlude/Show - 01.mkv")),
            (1, 2, 3),
            "detected, the unnamed folder takes the next free slot"
        );
        let conn = f.scanner.db.conn().unwrap();
        conn.execute("UPDATE episodes SET watched = 1 WHERE replace(file_path, '\\', '/') LIKE '%Season 2/Show - 02.mkv'", []).unwrap();

        // the arc is really season 2: it takes the slot, season 2's folder moves out of its way
        set_override(&f, "Show", "the bonus interlude", Some(2));
        f.scanner.scan_title(&f.root.join("Show"), absorb(), None).unwrap();
        assert_eq!(season_of(&f, "The Bonus Interlude/Show - 01.mkv"), 2);
        assert_eq!(season_of(&f, "Season 2/Show - 01.mkv"), 3);
        assert_eq!(season_of(&f, "Season 1/Show - 01.mkv"), 1);
        let watched: i64 = conn
            .query_row("SELECT watched FROM episodes WHERE replace(file_path, '\\', '/') LIKE '%Season 2/Show - 02.mkv'", [], |r| r.get(0))
            .unwrap();
        assert_eq!(watched, 1, "the bumped folder's episodes keep their state");
        assert_eq!(f.rows().len(), 6);
        // the tabs are labelled by the slots the folders hold now
        let labels: String = conn.query_row("SELECT season_labels FROM titles", [], |r| r.get(0)).unwrap();
        let labels: serde_json::Value = serde_json::from_str(&labels).unwrap();
        assert_eq!(labels["2"], json!("The Bonus Interlude"));
        assert_eq!(labels["3"], json!("Season 2"));

        // even against a folder named for the slot, the override wins
        set_override(&f, "Show", "the bonus interlude", Some(1));
        f.scanner.scan_title(&f.root.join("Show"), absorb(), None).unwrap();
        assert_eq!(season_of(&f, "The Bonus Interlude/Show - 01.mkv"), 1);
        assert_ne!(season_of(&f, "Season 1/Show - 01.mkv"), 1, "the detected folder was bumped");
        assert_eq!(f.rows().len(), 6);
        drop(conn);
    }
}
