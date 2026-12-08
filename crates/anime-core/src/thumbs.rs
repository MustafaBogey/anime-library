//! Thumbnail Worker — port of `thumbnails.py`: DB-backed queue, one
//! ffmpeg at a time, cover-priority during scans, retries with amnesty.
#![allow(dead_code)]

use crate::db::SharedDb;
use crate::scanner::Scanner;
use std::io::Read;
#[cfg(windows)]
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

const THUMB_SEEK_PCT: f64 = 10.0;
const THUMB_WIDTH: u32 = 480;
const MAX_ATTEMPTS: i64 = 3;
const SUBPROCESS_TIMEOUT: Duration = Duration::from_secs(120);
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
/// Recorded (as a final failure) for files inside protected directories.
pub const PROTECTED_ERROR: &str = "protected path";

pub fn resolve_binaries(ffmpeg_dir: Option<&Path>) -> (Option<PathBuf>, Option<PathBuf>) {
    let mut candidates: Vec<PathBuf> = Vec::new();
    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.to_path_buf()));
    let exe = |name: &str| format!("{name}{}", std::env::consts::EXE_SUFFIX);
    let (ffmpeg, ffprobe) = (exe("ffmpeg"), exe("ffprobe"));
    if let Some(d) = &exe_dir {
        candidates.push(d.join("bin").join(&ffmpeg));
        candidates.push(d.join("bin").join(&ffprobe));
    }
    if let Some(base) = ffmpeg_dir {
        candidates.push(base.join(&ffmpeg));
        candidates.push(base.join(&ffprobe));
    }
    if cfg!(debug_assertions) {
        // a dev build run from the checkout; a release never trusts its working directory
        let project_bin = PathBuf::from("bin");
        candidates.push(project_bin.join(&ffmpeg));
        candidates.push(project_bin.join(&ffprobe));
    }
    let find = |name: &str, idx: usize| -> Option<PathBuf> {
        for cand in candidates.iter().skip(idx).step_by(2) {
            if cand.exists() {
                return Some(cand.clone());
            }
        }
        // PATH fallback
        let path = std::env::var_os("PATH").unwrap_or_default();
        #[allow(unused_mut)]
        let mut dirs: Vec<PathBuf> = std::env::split_paths(&path).collect();
        // an app opened from Finder or the Dock gets launchd's bare PATH, without Homebrew's
        #[cfg(target_os = "macos")]
        dirs.extend(["/opt/homebrew/bin", "/usr/local/bin"].map(PathBuf::from));
        dirs.into_iter()
            .map(|dir| dir.join(exe(name)))
            .find(|p| p.is_file())
    };
    (find("ffmpeg", 0), find("ffprobe", 1))
}

fn hhmmss_ms(seconds: f64) -> String {
    let ms = (seconds * 1000.0).round() as i64;
    let (h, rem) = (ms / 1000 / 3600, ms / 1000 % 3600);
    let (m, s) = (rem / 60, rem % 60);
    format!("{:02}:{:02}:{:02}.{:03}", h, m, s, ms % 1000)
}

/// A file's length from ffprobe's JSON (`format=duration`, each stream's duration and DURATION
/// tag): the longest video or audio stream, else the container's. A container's length is the
/// longest of all its streams, and one subtitle track that runs to ten hours made a 24-minute
/// episode ten hours long.
fn media_duration_ms(json: &[u8]) -> Option<i64> {
    let v: serde_json::Value = serde_json::from_slice(json).ok()?;
    let seconds = |s: &str| -> Option<f64> {
        if let Ok(x) = s.trim().parse::<f64>() {
            return Some(x);
        }
        // "HH:MM:SS.nnnnnnnnn", Matroska's DURATION tag
        let mut parts = s.trim().split(':').rev();
        let sec: f64 = parts.next()?.parse().ok()?;
        let min: f64 = parts.next().map_or(Some(0.0), |p| p.parse().ok())?;
        let hour: f64 = parts.next().map_or(Some(0.0), |p| p.parse().ok())?;
        Some(hour * 3600.0 + min * 60.0 + sec)
    };
    let streams = v.get("streams").and_then(|s| s.as_array()).into_iter().flatten();
    let media = streams
        .filter(|s| matches!(s.get("codec_type").and_then(|c| c.as_str()), Some("video" | "audio")))
        .filter_map(|s| {
            let own = s.get("duration").and_then(|d| d.as_str()).and_then(seconds);
            let tag = s.get("tags").and_then(|t| t.get("DURATION")).and_then(|d| d.as_str()).and_then(seconds);
            own.or(tag)
        })
        .filter(|d| d.is_finite() && *d > 0.0)
        .fold(None, |m: Option<f64>, d| Some(m.map_or(d, |m| m.max(d))));
    let format = v.get("format").and_then(|f| f.get("duration")).and_then(|d| d.as_str()).and_then(seconds);
    let s = media.or(format).filter(|d| d.is_finite() && *d > 0.0)?;
    Some((s * 1000.0) as i64)
}

/// Episodes whose still never came, put back in the queue (once a start): a row marked done
/// whose image is missing or empty (ffmpeg once wrote empty stills and the job counted as
/// done), and a row still waiting that has no job to make its still (a whole season's rows once had none).
fn heal_episode_stills(conn: &rusqlite::Connection, thumbs_dir: &Path) -> rusqlite::Result<usize> {
    let done: Vec<i64> = {
        let mut stmt = conn.prepare("SELECT id FROM episodes WHERE thumb_status = 'done' AND missing = 0")?;
        let rows = stmt.query_map([], |r| r.get(0))?;
        rows.flatten().collect()
    };
    let dir = thumbs_dir.join("episode");
    let mut healed = 0;
    for id in done {
        let size = |ext: &str| std::fs::metadata(dir.join(format!("{id}.{ext}"))).ok().map(|m| m.len());
        let usable = ["webp", "jpg"].iter().any(|ext| size(ext).is_some_and(|n| n > 0));
        if usable {
            // an empty one beside a usable one (a jpg, then an empty webp) is in the way
            for ext in ["webp", "jpg"] {
                if size(ext) == Some(0) {
                    let _ = std::fs::remove_file(dir.join(format!("{id}.{ext}")));
                }
            }
        } else {
            for ext in ["webp", "jpg"] {
                let _ = std::fs::remove_file(dir.join(format!("{id}.{ext}")));
            }
            conn.execute("UPDATE episodes SET thumb_status = 'pending' WHERE id = ?1", [id])?;
            healed += 1;
        }
    }
    conn.execute(
        "INSERT INTO thumb_jobs(target_type, target_id, job_type)
         SELECT 'episode', e.id, 'frame' FROM episodes e
         WHERE e.missing = 0 AND e.thumb_status IN ('pending', 'claimed')
           AND NOT EXISTS (SELECT 1 FROM thumb_jobs j WHERE j.target_type = 'episode' AND j.target_id = e.id
                           AND j.job_type = 'frame' AND j.status IN ('pending', 'claimed', 'failed'))",
        [],
    )?;
    Ok(healed)
}

pub struct ThumbnailWorker {
    pub db: SharedDb,
    pub thumbs_dir: PathBuf,
    pub ffmpeg: Option<PathBuf>,
    pub ffprobe: Option<PathBuf>,
    stop: Arc<AtomicBool>,
    scanner: Option<Arc<Scanner>>,
    webp: parking_lot::Mutex<Option<bool>>,
    pub last_error: parking_lot::Mutex<Option<String>>,
    /// anime-core: thumbnail/cover-ready notifications
    events: crate::events::EventBus,
    /// anime-core: the failed-job amnesty is a STARTUP amnesty (once per
    /// worker), not a reset on every idle cycle
    amnesty_done: AtomicBool,
    thread: parking_lot::Mutex<Option<JoinHandle<()>>>,
}

impl ThumbnailWorker {
    pub fn start(
        db: SharedDb,
        thumbs_dir: PathBuf,
        scanner: Option<Arc<Scanner>>,
        events: crate::events::EventBus,
    ) -> Arc<Self> {
        let (ffmpeg, ffprobe) = resolve_binaries(None);
        let worker = Arc::new(Self::idle(db, thumbs_dir, ffmpeg, ffprobe, scanner, events));
        let w = worker.clone();
        let handle = std::thread::Builder::new()
            .name("thumb-worker".into())
            .spawn(move || w.run())
            .expect("thumb worker thread");
        *worker.thread.lock() = Some(handle);
        worker
    }

    /// A worker without a thread (tests drive `cycle` directly).
    fn idle(
        db: SharedDb,
        thumbs_dir: PathBuf,
        ffmpeg: Option<PathBuf>,
        ffprobe: Option<PathBuf>,
        scanner: Option<Arc<Scanner>>,
        events: crate::events::EventBus,
    ) -> Self {
        Self {
            db,
            thumbs_dir,
            ffmpeg,
            ffprobe,
            stop: Arc::new(AtomicBool::new(false)),
            scanner,
            webp: parking_lot::Mutex::new(None),
            last_error: parking_lot::Mutex::new(None),
            events,
            amnesty_done: AtomicBool::new(false),
            thread: parking_lot::Mutex::new(None),
        }
    }

    /// Signal the worker to stop; a running ffmpeg/ffprobe is killed.
    pub fn stop(&self) {
        self.stop.store(true, Ordering::SeqCst);
    }

    /// Take the worker thread's handle (for joining after [`Self::stop`]).
    pub(crate) fn take_thread(&self) -> Option<JoinHandle<()>> {
        self.thread.lock().take()
    }

    fn stopping(&self) -> bool {
        self.stop.load(Ordering::SeqCst)
    }

    fn nap(&self, d: Duration) {
        let end = Instant::now() + d;
        while !self.stopping() && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    fn run(&self) {
        let mut repaired = false;
        loop {
            if self.stopping() {
                break;
            }
            match self.cycle() {
                Ok(true) => continue,
                // idle: lengths are re-measured a few at a time, so new stills never wait on it
                Ok(false) if !repaired => match self.repair_durations(25) {
                    Ok((_, done)) => repaired = done,
                    Err(e) => {
                        *self.last_error.lock() = Some(e);
                        repaired = true;
                    }
                },
                Ok(false) => self.nap(Duration::from_secs(1)),
                Err(e) => {
                    *self.last_error.lock() = Some(e);
                    self.nap(Duration::from_secs(1));
                }
            }
        }
    }

    /// Run a helper process with a timeout; killed when the worker stops.
    /// Returns (success, stdout, stderr).
    fn run_cmd(&self, mut cmd: Command) -> Result<(bool, Vec<u8>, Vec<u8>), String> {
        cmd.stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        #[cfg(windows)]
        cmd.creation_flags(CREATE_NO_WINDOW);
        let mut child = cmd.spawn().map_err(|e| e.to_string())?;
        let drain = |pipe: Option<Box<dyn Read + Send>>| {
            std::thread::spawn(move || {
                let mut buf = Vec::new();
                if let Some(mut p) = pipe {
                    let _ = p.read_to_end(&mut buf);
                }
                buf
            })
        };
        let out = drain(child.stdout.take().map(|p| Box::new(p) as Box<dyn Read + Send>));
        let err = drain(child.stderr.take().map(|p| Box::new(p) as Box<dyn Read + Send>));
        let deadline = Instant::now() + SUBPROCESS_TIMEOUT;
        let status = loop {
            match child.try_wait() {
                Ok(Some(status)) => break Ok(status),
                Ok(None) if self.stopping() || Instant::now() >= deadline => {
                    let _ = child.kill();
                    let _ = child.wait();
                    break Err(if self.stopping() {
                        "stopped".to_string()
                    } else {
                        "timed out".to_string()
                    });
                }
                Ok(None) => std::thread::sleep(Duration::from_millis(50)),
                Err(e) => {
                    let _ = child.kill();
                    break Err(e.to_string());
                }
            }
        };
        let out = out.join().unwrap_or_default();
        let err = err.join().unwrap_or_default();
        status.map(|s| (s.success(), out, err))
    }

    fn cycle(&self) -> Result<bool, String> {
        let conn = self.db.conn()?;
        conn.execute(
            "UPDATE thumb_jobs SET status = 'pending', updated_at = datetime('now')
             WHERE status = 'claimed'",
            [],
        )
        .map_err(|e| e.to_string())?;
        // startup amnesty once binaries work; marked done only after the
        // UPDATE succeeded, so a failed attempt is retried next cycle
        if self.ffmpeg.is_some()
            && self.ffprobe.is_some()
            && !self.amnesty_done.load(Ordering::SeqCst)
        {
            conn.execute(
                "UPDATE thumb_jobs SET status = 'pending', attempts = 0, error = NULL,
                 updated_at = datetime('now') WHERE status = 'failed' AND error IS NOT ?1",
                [PROTECTED_ERROR],
            )
            .map_err(|e| e.to_string())?;
            heal_episode_stills(&conn, &self.thumbs_dir).map_err(|e| e.to_string())?;
            self.amnesty_done.store(true, Ordering::SeqCst);
        }
        loop {
            if self.stopping() {
                return Ok(false);
            }
            match self.run_once()? {
                true => {}
                false => return Ok(false),
            }
        }
    }

    fn run_once(&self) -> Result<bool, String> {
        let job = self.claim()?;
        match job {
            None => Ok(false),
            Some(j) => {
                self.process(&j)?;
                Ok(true)
            }
        }
    }

    fn claim(&self) -> Result<Option<Job>, String> {
        let conn = self.db.conn()?;
        let covers_only = self
            .scanner
            .as_ref()
            .map(|s| s.is_busy())
            .unwrap_or(false);
        let sql = if covers_only {
            "SELECT id, target_type, target_id, job_type, attempts FROM thumb_jobs
             WHERE status = 'pending' AND job_type = 'cover' AND {RETRY_DUE} ORDER BY id LIMIT 1"
        } else {
            "SELECT id, target_type, target_id, job_type, attempts FROM thumb_jobs
             WHERE status = 'pending' AND {RETRY_DUE}
             ORDER BY CASE WHEN job_type = 'cover' THEN 0 ELSE 1 END, id LIMIT 1"
        };
        // a failed job waits a minute per attempt: a cover claimed before its title's episodes
        // were written, say, would otherwise burn its attempts within milliseconds
        let sql = sql.replace("{RETRY_DUE}", "(attempts = 0 OR updated_at <= datetime('now', printf('-%d seconds', attempts * 60)))");
        let row = conn
            .query_row(&sql, [], |r| {
                Ok(Job {
                    id: r.get(0)?,
                    target_type: r.get(1)?,
                    target_id: r.get(2)?,
                    job_type: r.get(3)?,
                    attempts: r.get(4)?,
                })
            })
            .ok();
        let job = match row {
            None => return Ok(None),
            Some(j) => j,
        };
        conn.execute(
            "UPDATE thumb_jobs SET status = 'claimed', updated_at = datetime('now') WHERE id = ?1",
            [job.id],
        )
        .map_err(|e| e.to_string())?;
        Ok(Some(job))
    }

    fn probe_webp(&self) -> bool {
        let mut cached = self.webp.lock();
        if cached.is_none() {
            *cached = Some(false);
            if let Some(ffmpeg) = &self.ffmpeg {
                let mut cmd = Command::new(ffmpeg);
                cmd.args(["-hide_banner", "-encoders"]);
                if let Ok((_, out, _)) = self.run_cmd(cmd) {
                    let s = String::from_utf8_lossy(&out);
                    *cached = Some(s.contains("libwebp"));
                }
            }
        }
        cached.unwrap_or(false)
    }

    fn ext(&self) -> &'static str {
        if self.probe_webp() {
            "webp"
        } else {
            "jpg"
        }
    }

    fn run_ffmpeg(&self, args: &[String]) -> (bool, String) {
        let Some(ffmpeg) = &self.ffmpeg else {
            return (false, "no ffmpeg".into());
        };
        let mut cmd = Command::new(ffmpeg);
        cmd.args(["-hide_banner", "-loglevel", "error", "-y", "-nostdin"])
            .args(args);
        match self.run_cmd(cmd) {
            Ok((true, _, _)) => (true, String::new()),
            Ok((false, _, stderr)) => {
                let err = String::from_utf8_lossy(&stderr);
                let trimmed: String = err.chars().rev().take(300).collect::<Vec<_>>().into_iter().rev().collect();
                (false, trimmed.trim().to_string())
            }
            Err(e) => (false, e.to_string()),
        }
    }

    /// Once, a few files at a time while the queue is idle: every episode's length is measured
    /// again. A row whose file was replaced kept the old file's length (a short episode showed a
    /// two-hour film's), and ffprobe read a container's length where one subtitle track ran to
    /// ten hours. A re-measure only ever corrects (by more than 10 s); files in protected folders
    /// are never opened, as for stills. A title whose lengths were corrected is looked at again
    /// online (its matching and counts weigh the files' running time, which the job's signature
    /// doesn't hold). Returns how many were corrected and whether the pass is done; the place
    /// reached is kept, so a restart carries on.
    fn repair_durations(&self, batch: usize) -> Result<(usize, bool), String> {
        const DONE: &str = "duration_repair_v2";
        const AT: &str = "duration_repair_v2_at";
        if self.ffprobe.is_none() || self.db.get_setting_bool(DONE, false) {
            return Ok((0, true));
        }
        let from = self.db.get_setting_i64(AT, 0);
        let rows: Vec<(i64, Seen)> = {
            let conn = self.db.conn()?;
            let mut stmt = conn
                .prepare(&format!("SELECT id, {SEEN_COLS} FROM episodes WHERE missing = 0 AND id > ?1 ORDER BY id LIMIT ?2"))
                .map_err(|e| e.to_string())?;
            let rows = stmt
                .query_map(rusqlite::params![from, batch as i64], |r| Ok((r.get(0)?, Seen::read(r, 1)?)))
                .map_err(|e| e.to_string())?;
            rows.flatten().collect()
        };
        let mut fixed = 0;
        let mut guard = crate::GuardCache::default();
        for (id, seen) in &rows {
            if self.stopping() {
                return Ok((fixed, false));
            }
            let real = if guard.file_protected(Path::new(&seen.path)) { None } else { self.probe_duration_ms(Path::new(&seen.path)) };
            if let Some(real) = real {
                let conn = self.db.conn()?;
                if seen.duration.is_none_or(|s| (real - s).abs() > 10_000) && store_duration(&conn, *id, seen, real).map_err(|e| e.to_string())? {
                    fixed += 1;
                    crate::online_titles::requeue_for_lengths(&conn, *id)?;
                }
            }
            self.db.set_setting_json(AT, &serde_json::Value::from(*id))?;
        }
        let done = rows.len() < batch;
        if done {
            self.db.set_setting_json(DONE, &serde_json::Value::Bool(true))?;
        }
        Ok((fixed, done))
    }

    fn probe_duration_ms(&self, file: &Path) -> Option<i64> {
        let ffprobe = self.ffprobe.as_ref()?;
        let mut cmd = Command::new(ffprobe);
        cmd.args([
            "-v",
            "error",
            "-show_entries",
            "format=duration:stream=codec_type,duration:stream_tags=DURATION",
            "-of",
            "json",
        ])
        .arg(file);
        let (_, out, _) = self.run_cmd(cmd).ok()?;
        media_duration_ms(&out)
    }

    fn frame_cmd(&self, file: &Path, seek_sec: f64, out: &Path, webp: bool) -> Vec<String> {
        let mut args: Vec<String> = vec![
            "-ss".into(),
            hhmmss_ms(seek_sec),
            "-i".into(),
            file.to_string_lossy().into_owned(),
            "-frames:v".into(),
            "1".into(),
            "-vf".into(),
            format!("scale={}:-2", THUMB_WIDTH),
        ];
        if webp {
            args.extend(["-c:v".into(), "libwebp".into(), "-quality".into(), "80".into()]);
        } else {
            args.extend(["-q:v".into(), "2".into()]);
        }
        args.push(out.to_string_lossy().into_owned());
        args
    }

    fn process(&self, job: &Job) -> Result<(), String> {
        let result: (bool, String) = if self.ffmpeg.is_none() || self.ffprobe.is_none() {
            (false, "ffmpeg/ffprobe not found".into())
        } else if job.job_type == "frame" {
            self.process_frame(job)
        } else {
            self.process_cover(job)
        };
        if self.stopping() {
            // interrupted: leave the job 'claimed'; the next start re-queues it
            return Ok(());
        }
        let conn = self.db.conn()?;
        let (ok, error) = result;
        if ok {
            conn.execute(
                "UPDATE thumb_jobs SET status = 'done', error = NULL,
                 updated_at = datetime('now') WHERE id = ?1",
                [job.id],
            )
            .map_err(|e| e.to_string())?;
            self.events.emit(if job.job_type == "frame" {
                crate::events::CoreEvent::ThumbnailReady { episode_id: job.target_id }
            } else {
                crate::events::CoreEvent::ArtUpdated { title_id: job.target_id }
            });
        } else {
            let attempts = job.attempts + 1;
            let final_ = attempts >= MAX_ATTEMPTS
                || error == "ffmpeg/ffprobe not found"
                || error == PROTECTED_ERROR;
            let status = if final_ { "failed" } else { "pending" };
            conn.execute(
                "UPDATE thumb_jobs SET status = ?1, attempts = ?2, error = ?3,
                 updated_at = datetime('now') WHERE id = ?4",
                rusqlite::params![status, attempts, error, job.id],
            )
            .map_err(|e| e.to_string())?;
        }
        Ok(())
    }

    fn process_frame(&self, job: &Job) -> (bool, String) {
        let conn = match self.db.conn() {
            Ok(c) => c,
            Err(e) => return (false, e),
        };
        let episode: Option<(Seen, i64)> = conn
            .query_row(&format!("SELECT {SEEN_COLS}, missing FROM episodes WHERE id = ?1"), [job.target_id], |r| {
                Ok((Seen::read(r, 0)?, r.get(4)?))
            })
            .ok();
        let Some((seen, missing)) = episode else {
            return (false, "episode row missing".into());
        };
        let file_path = seen.path.clone();
        if crate::GuardCache::default().file_protected(Path::new(&file_path)) {
            return (false, PROTECTED_ERROR.into());
        }
        if missing != 0 || !Path::new(&file_path).exists() {
            return (false, "file missing".into());
        }
        let mut duration_ms = seen.duration.unwrap_or(0);
        if duration_ms == 0 {
            if let Some(d) = self.probe_duration_ms(Path::new(&file_path)) {
                // kept only if the row still holds the file measured (the still uses it anyway)
                let _ = store_duration(&conn, job.target_id, &seen, d);
                duration_ms = d;
            }
        }
        let seek_sec = (duration_ms as f64 / 1000.0) * THUMB_SEEK_PCT / 100.0;
        let ext = self.ext();
        let out_dir = self.thumbs_dir.join("episode");
        let _ = std::fs::create_dir_all(&out_dir);
        let out = out_dir.join(format!("{}.{}", job.target_id, ext));
        let webp = ext == "webp";
        // written beside it, then renamed into place: the app never reads a half-written still
        let part = out_dir.join(format!("{}.part.{}", job.target_id, ext));
        let written = |p: &Path| std::fs::metadata(p).is_ok_and(|m| m.len() > 0);
        let cmd = self.frame_cmd(Path::new(&file_path), seek_sec, &part, webp);
        let (mut ok, mut error) = self.run_ffmpeg(&cmd);
        if !(ok && written(&part)) && seek_sec > 1.0 {
            // a seek past the video's last frame (a file whose stated length is too long) writes
            // an empty still and calls it success: once more from earlier on
            let _ = std::fs::remove_file(&part);
            (ok, error) = self.run_ffmpeg(&self.frame_cmd(Path::new(&file_path), (seek_sec / 2.0).min(60.0), &part, webp));
        }
        let ok = ok && written(&part) && std::fs::rename(&part, &out).is_ok();
        let _ = std::fs::remove_file(&part);
        if ok && written(&out) {
            let _ = conn.execute(
                "UPDATE episodes SET thumb_status = 'done' WHERE id = ?1",
                [job.target_id],
            );
            return (true, String::new());
        }
        (false, if error.is_empty() { "no output produced".into() } else { error })
    }

    fn process_cover(&self, job: &Job) -> (bool, String) {
        let conn = match self.db.conn() {
            Ok(c) => c,
            Err(e) => return (false, e),
        };
        let title: Option<String> = conn
            .query_row(
                "SELECT name FROM titles WHERE id = ?1",
                [job.target_id],
                |r| r.get(0),
            )
            .ok();
        if title.is_none() {
            return (false, "title missing".into());
        }
        let episode: Option<(String, Option<i64>)> = conn
            .query_row(
                "SELECT file_path, duration_ms FROM episodes WHERE title_id = ?1
                 ORDER BY season, episode_number LIMIT 1",
                [job.target_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .ok();
        let Some((file_path, duration_ms)) = episode else {
            return (false, "no episode file for cover".into());
        };
        if crate::GuardCache::default().file_protected(Path::new(&file_path)) {
            return (false, PROTECTED_ERROR.into());
        }
        if !Path::new(&file_path).exists() {
            return (false, "no episode file for cover".into());
        }
        let ext = self.ext();
        let out_dir = self.thumbs_dir.join("title");
        let _ = std::fs::create_dir_all(&out_dir);
        let out = out_dir.join(format!("{}.{}", job.target_id, ext));
        // attached-picture trick, then frame fallback
        let attached = self.run_ffmpeg(&[
            "-i".into(),
            file_path.clone(),
            "-map".into(),
            "0:v".into(),
            "-map".into(),
            "-0:V".into(),
            "-frames:v".into(),
            "1".into(),
            // encoded, not stream-copied: the cover is a JPEG or PNG and `out` may be .webp
            out.to_string_lossy().into_owned(),
        ]);
        let mut ok = attached.0 && out.exists();
        if !ok {
            let _ = std::fs::remove_file(&out);
            let duration_ms = duration_ms
                .unwrap_or(0)
                .max(self.probe_duration_ms(Path::new(&file_path)).unwrap_or(0));
            let seek_sec = (duration_ms as f64 / 1000.0) * THUMB_SEEK_PCT / 100.0;
            let webp = ext == "webp";
            let cmd = self.frame_cmd(Path::new(&file_path), seek_sec, &out, webp);
            let r = self.run_ffmpeg(&cmd);
            ok = r.0 && out.exists();
        }
        if ok {
            let _ = conn.execute(
                // a video-frame cover is the fallback: never over AniList / Kitsu art that
                // arrived while this job waited (or failed and was retried)
                "UPDATE titles SET art_path = ?1 WHERE id = ?2 AND coalesce(art_source, '') NOT IN ('anilist', 'kitsu')",
                rusqlite::params![format!("title/{}", out.file_name().unwrap().to_string_lossy()), job.target_id],
            );
            return (true, String::new());
        }
        (false, "cover extraction failed".into())
    }

    pub fn queue_status(&self) -> serde_json::Value {
        let conn = self.db.conn().ok();
        let (pending, failed) = match conn {
            Some(c) => (
                c.query_row(
                    "SELECT COUNT(*) FROM thumb_jobs WHERE status IN ('pending','claimed')",
                    [],
                    |r| r.get::<_, i64>(0),
                )
                .unwrap_or(0),
                c.query_row(
                    "SELECT COUNT(*) FROM thumb_jobs WHERE status = 'failed'",
                    [],
                    |r| r.get::<_, i64>(0),
                )
                .unwrap_or(0),
            ),
            None => (0, 0),
        };
        serde_json::json!({
            "pending": pending,
            "failed": failed,
            "worker_alive": true,
            "worker_error": self.last_error.lock().clone(),
        })
    }
}

struct Job {
    id: i64,
    target_type: String,
    target_id: i64,
    job_type: String,
    attempts: i64,
}

/// An episode row's file and length as read before measuring it.
struct Seen {
    path: String,
    size: Option<i64>,
    mtime: Option<String>,
    duration: Option<i64>,
}

/// The columns [`Seen::read`] reads, in order.
const SEEN_COLS: &str = "file_path, file_size, file_mtime, duration_ms";

impl Seen {
    fn read(r: &rusqlite::Row, at: usize) -> rusqlite::Result<Self> {
        Ok(Seen { path: r.get(at)?, size: r.get(at + 1)?, mtime: r.get(at + 2)?, duration: r.get(at + 3)? })
    }
}

/// Keeps a length measured on `seen`'s file for episode `id`, only while the row still holds
/// that file and the length read with it: measuring takes a while, and a scan may meanwhile
/// put another file (or the same one re-encoded) in the slot and clear its length. Whether it
/// was kept.
fn store_duration(conn: &rusqlite::Connection, id: i64, seen: &Seen, real: i64) -> rusqlite::Result<bool> {
    conn.execute(
        "UPDATE episodes SET duration_ms = ?1
         WHERE id = ?2 AND file_path = ?3 AND file_size IS ?4 AND file_mtime IS ?5 AND duration_ms IS ?6",
        rusqlite::params![real, id, seen.path, seen.size, seen.mtime, seen.duration],
    )
    .map(|n| n == 1)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::Db;

    #[test]
    fn a_length_comes_from_the_video_and_audio_not_a_runaway_subtitle_track() {
        let probe = br#"{"streams": [
            {"codec_type": "video", "tags": {"DURATION": "00:23:41.125000000"}},
            {"codec_type": "audio", "tags": {"DURATION": "00:23:41.250000000"}},
            {"codec_type": "subtitle", "duration": "36750.480000", "tags": {"DURATION": "10:12:30.480000000"}}],
            "format": {"duration": "36750.480000"}}"#;
        assert_eq!(media_duration_ms(probe), Some(1_421_250));
        // no stream lengths (some containers): the container's
        assert_eq!(media_duration_ms(br#"{"streams": [{"codec_type": "video"}], "format": {"duration": "1420.5"}}"#), Some(1_420_500));
        assert_eq!(media_duration_ms(br#"{"streams": [{"codec_type": "video", "duration": "61.0"}], "format": {"duration": "70"}}"#), Some(61_000));
        assert_eq!(media_duration_ms(b"{}"), None);
    }

    #[test]
    fn empty_or_lost_stills_and_rows_without_a_job_are_queued_again() {
        let root = std::env::temp_dir().join(format!("anime_core_heal_{}_{}", std::process::id(), crate::scanner::monotonic().to_bits()));
        let dir = root.join("thumbs").join("episode");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("1.webp"), b"RIFF....WEBP").unwrap(); // fine
        std::fs::write(dir.join("2.webp"), b"").unwrap(); // empty
        // 6: a usable jpg with an empty webp beside it (the lookup's first pick)
        std::fs::write(dir.join("6.jpg"), b"\xFF\xD8\xFF\xE0jpeg").unwrap();
        std::fs::write(dir.join("6.webp"), b"").unwrap();
        // 3: done, no file at all; 4: waiting with no job; 5: waiting, its job failed (kept)
        let db: SharedDb = Arc::new(Db::new(root.join("t.db")).unwrap());
        let conn = db.conn().unwrap();
        conn.execute_batch(
            "INSERT INTO titles(id, name, folder_path, path_key) VALUES(1,'H','h','h');
             INSERT INTO episodes(id, title_id, season, episode_number, file_path, path_key, thumb_status) VALUES
               (1,1,1,1,'a','a','done'), (2,1,1,2,'b','b','done'), (3,1,1,3,'c','c','done'),
               (4,1,1,4,'d','d','pending'), (5,1,1,5,'e','e','pending'), (6,1,1,6,'f','f','done');
             INSERT INTO thumb_jobs(target_type, target_id, job_type, status) VALUES
               ('episode',1,'frame','done'), ('episode',2,'frame','done'), ('episode',3,'frame','done'), ('episode',5,'frame','failed');",
        ).unwrap();
        assert_eq!(heal_episode_stills(&conn, &root.join("thumbs")).unwrap(), 2);
        let queued: Vec<i64> = conn.prepare("SELECT target_id FROM thumb_jobs WHERE status = 'pending' ORDER BY target_id").unwrap()
            .query_map([], |r| r.get(0)).unwrap().flatten().collect();
        assert_eq!(queued, vec![2, 3, 4]);
        assert!(!dir.join("2.webp").exists());
        assert!(!dir.join("6.webp").exists() && dir.join("6.jpg").exists(), "the empty webp no longer hides the jpg");
        // a second start adds nothing
        assert_eq!(heal_episode_stills(&conn, &root.join("thumbs")).unwrap(), 0);
        assert_eq!(conn.query_row("SELECT COUNT(*) FROM thumb_jobs WHERE status = 'pending'", [], |r| r.get::<_, i64>(0)).unwrap(), 3);
        drop(conn);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_length_measured_on_a_file_a_scan_has_since_replaced_is_not_kept() {
        let root = std::env::temp_dir().join(format!("anime_core_durrace_{}_{}", std::process::id(), crate::scanner::monotonic().to_bits()));
        std::fs::create_dir_all(&root).unwrap();
        let db: SharedDb = Arc::new(Db::new(root.join("t.db")).unwrap());
        let conn = db.conn().unwrap();
        conn.execute_batch(
            "INSERT INTO titles(id, name, folder_path, path_key) VALUES(1,'R','r','r');
             INSERT INTO episodes(id, title_id, season, episode_number, file_path, path_key, file_size, file_mtime, duration_ms)
               VALUES(1, 1, 1, 1, 'r/old.mkv', 'r/old.mkv', 4000, 't1', 1500), (2, 1, 1, 2, 'r/two.mkv', 'r/two.mkv', 5000, 't2', NULL);",
        )
        .unwrap();
        let seen = |id: i64| conn.query_row(&format!("SELECT {SEEN_COLS} FROM episodes WHERE id = ?1"), [id], |r| Seen::read(r, 0)).unwrap();
        let duration = |id: i64| -> Option<i64> { conn.query_row("SELECT duration_ms FROM episodes WHERE id = ?1", [id], |r| r.get(0)).unwrap() };
        // the old file is measured; meanwhile a scan puts another file in the slot and clears its length
        let before = seen(1);
        conn.execute("UPDATE episodes SET file_path = 'r/new.mkv', path_key = 'r/new.mkv', file_size = 9000, file_mtime = 't3', duration_ms = NULL WHERE id = 1", []).unwrap();
        assert!(!store_duration(&conn, 1, &before, 1_440_000).unwrap());
        assert_eq!(duration(1), None, "the new file's length is still to be measured");
        // the same file re-encoded in place (another size): not kept either
        let before = seen(2);
        conn.execute("UPDATE episodes SET file_size = 6000 WHERE id = 2", []).unwrap();
        assert!(!store_duration(&conn, 2, &before, 1_440_000).unwrap());
        assert_eq!(duration(2), None);
        // nothing changed: kept
        let before = seen(2);
        assert!(store_duration(&conn, 2, &before, 1_440_000).unwrap());
        assert_eq!(duration(2), Some(1_440_000));
        drop(conn);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn wrong_durations_carried_over_are_measured_again_once() {
        let (Some(ffmpeg), Some(ffprobe)) = resolve_binaries(None) else {
            eprintln!("no ffmpeg/ffprobe here: skipped");
            return;
        };
        let root = std::env::temp_dir().join(format!("anime_core_durfix_{}_{}", std::process::id(), crate::scanner::monotonic().to_bits()));
        std::fs::create_dir_all(&root).unwrap();
        let clip = root.join("ep01.mkv");
        let made = Command::new(&ffmpeg)
            .args(["-v", "error", "-f", "lavfi", "-i", "color=c=black:s=64x36:d=30", "-c:v", "libx264", "-y"])
            .arg(&clip)
            .status()
            .unwrap();
        assert!(made.success());
        let db: SharedDb = Arc::new(Db::new(root.join("t.db")).unwrap());
        db.conn().unwrap().execute_batch(&format!(
            "INSERT INTO titles(id, name, folder_path, path_key) VALUES(1,'F','{r}','f');
             INSERT INTO episodes(id, title_id, season, episode_number, file_path, path_key, file_size, duration_ms)
               VALUES(1, 1, 1, 1, '{c}', 'f/1', 4000, 1500);",
            r = root.display(),
            c = clip.display()
        )).unwrap();
        // a second title in a protected folder, its length as wrong: never opened
        let prot = root.join("GuardedLengths");
        std::fs::create_dir_all(&prot).unwrap();
        let guarded = prot.join("ep01.mkv");
        std::fs::copy(&clip, &guarded).unwrap();
        crate::add_protected_dir(&prot);
        db.conn().unwrap().execute_batch(&format!(
            "INSERT INTO titles(id, name, folder_path, path_key) VALUES(2,'G','{p}','g');
             INSERT INTO episodes(id, title_id, season, episode_number, file_path, path_key, file_size, duration_ms)
               VALUES(2, 2, 1, 1, '{g}', 'g/1', 4000, 1500);
             INSERT INTO online_title_state(title_id, title_path_key, episodes_sig, outcome, checked_at, retry_at)
               VALUES(1, 'f', 's', 'mapped', 'x', NULL), (2, 'g', 's', 'mapped', 'x', NULL);",
            p = prot.display(),
            g = guarded.display()
        )).unwrap();
        let w = ThumbnailWorker::idle(db.clone(), root.join("thumbs"), Some(ffmpeg), Some(ffprobe), None, crate::events::EventBus::new());
        assert_eq!(w.repair_durations(10).unwrap(), (1, true));
        let d: i64 = db.conn().unwrap().query_row("SELECT duration_ms FROM episodes WHERE id = 1", [], |r| r.get(0)).unwrap();
        assert!((29_000..=31_000).contains(&d), "{d}");
        let d: i64 = db.conn().unwrap().query_row("SELECT duration_ms FROM episodes WHERE id = 2", [], |r| r.get(0)).unwrap();
        assert_eq!(d, 1500, "a protected file is never probed");
        // the corrected title is looked at online again (counts weigh running time), the other not
        let retry = |t: i64| -> Option<i64> {
            db.conn().unwrap().query_row("SELECT retry_at FROM online_title_state WHERE title_id = ?1", [t], |r| r.get(0)).unwrap()
        };
        assert_eq!((retry(1), retry(2)), (Some(0), None));
        // once only
        db.conn().unwrap().execute("UPDATE episodes SET duration_ms = 1500", []).unwrap();
        assert_eq!(w.repair_durations(10).unwrap(), (0, true));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn files_in_protected_dirs_are_never_thumbnailed() {
        let root = std::env::temp_dir().join(format!(
            "anime_core_thumb_guard_{}_{}",
            std::process::id(),
            crate::scanner::monotonic().to_bits()
        ));
        let prot = root.join("GuardedThumbs");
        std::fs::create_dir_all(&prot).unwrap();
        std::fs::write(prot.join("ep01.mkv"), b"x").unwrap();
        crate::add_protected_dir(&prot);
        let db: SharedDb = Arc::new(Db::new(root.join("t.db")).unwrap());
        let conn = db.conn().unwrap();
        conn.execute_batch(&format!(
            "INSERT INTO titles(id, name, folder_path, path_key) VALUES(1,'G','{p}','g');
             INSERT INTO episodes(id, title_id, season, episode_number, file_path, path_key)
               VALUES(1, 1, 1, 1, '{f}', 'g/1');
             INSERT INTO thumb_jobs(target_type, target_id, job_type) VALUES('episode', 1, 'frame');
             INSERT INTO thumb_jobs(target_type, target_id, job_type) VALUES('title', 1, 'cover');",
            p = prot.display(),
            f = prot.join("ep01.mkv").display()
        ))
        .unwrap();
        // the "binaries" do not exist: any attempt to run them would record
        // a spawn error instead of the guard's error
        let w = ThumbnailWorker::idle(
            db.clone(),
            root.join("thumbs"),
            Some(root.join("ffmpeg.exe")),
            Some(root.join("ffprobe.exe")),
            None,
            crate::events::EventBus::new(),
        );
        w.cycle().unwrap();
        let rows: Vec<(String, i64, String)> = conn
            .prepare("SELECT status, attempts, error FROM thumb_jobs ORDER BY id")
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .unwrap()
            .map(|r| r.unwrap())
            .collect();
        assert_eq!(
            rows,
            vec![
                ("failed".to_string(), 1, PROTECTED_ERROR.to_string()),
                ("failed".to_string(), 1, PROTECTED_ERROR.to_string()),
            ],
            "failed at once, never retried"
        );
        assert!(!root.join("thumbs").join("episode").exists());
        drop(conn);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn amnesty_is_marked_done_only_after_its_update_succeeds() {
        let root = std::env::temp_dir().join(format!(
            "anime_core_thumb_amnesty_{}_{}",
            std::process::id(),
            crate::scanner::monotonic().to_bits()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let db: SharedDb = Arc::new(Db::new(root.join("t.db")).unwrap());
        let conn = db.conn().unwrap();
        conn.execute_batch(
            "INSERT INTO thumb_jobs(target_type, target_id, job_type, status, attempts, error)
               VALUES('episode', 1, 'frame', 'failed', 3, 'boom');
             CREATE TRIGGER no_amnesty BEFORE UPDATE ON thumb_jobs
               WHEN OLD.status = 'failed' AND NEW.status = 'pending'
               BEGIN SELECT RAISE(ABORT, 'amnesty blocked'); END;",
        )
        .unwrap();
        // binaries that "exist" (never run: the claimed job has no episode row)
        let w = ThumbnailWorker::idle(
            db.clone(),
            root.join("thumbs"),
            Some(root.join("ffmpeg.exe")),
            Some(root.join("ffprobe.exe")),
            None,
            crate::events::EventBus::new(),
        );
        assert!(w.cycle().is_err(), "the amnesty UPDATE fails");
        assert!(!w.amnesty_done.load(Ordering::SeqCst), "not marked done after a failure");
        conn.execute_batch("DROP TRIGGER no_amnesty").unwrap();
        w.cycle().unwrap();
        assert!(w.amnesty_done.load(Ordering::SeqCst));
        let state = || -> (String, i64) {
            conn.query_row("SELECT status, attempts FROM thumb_jobs", [], |r| Ok((r.get(0)?, r.get(1)?))).unwrap()
        };
        // the amnesty reset it to 0 and the worker tried it once; the retry waits its minute
        assert_eq!(state(), ("pending".to_string(), 1));
        w.cycle().unwrap();
        assert_eq!(state(), ("pending".to_string(), 1), "no retry before the backoff");
        conn.execute_batch("UPDATE thumb_jobs SET updated_at = datetime('now', '-61 seconds')").unwrap();
        w.cycle().unwrap();
        assert_eq!(state().1, 2, "retried once the minute passed");
        drop(conn);
        let _ = std::fs::remove_dir_all(root);
    }
}
