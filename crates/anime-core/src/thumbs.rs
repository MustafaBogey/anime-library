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
        if let Err(e) = self.repair_durations() {
            *self.last_error.lock() = Some(e);
        }
        loop {
            if self.stopping() {
                break;
            }
            match self.cycle() {
                Ok(true) => continue,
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

    /// Once: durations that can't be right are measured again. The library copied from the old
    /// app carried about 260 episodes at 1½–3 minutes (Elsira 01: 91 s for a 26-minute,
    /// 800 MB file), and a stored duration was never re-measured, so their rows showed '1m'
    /// and 'Continue' showed '0m left' minutes in. Suspect: under 5 minutes, or a bitrate over
    /// 40 Mbit/s (no anime episode file has one); a re-measure only ever corrects. Returns how
    /// many were corrected.
    fn repair_durations(&self) -> Result<usize, String> {
        const KEY: &str = "duration_repair_v1";
        if self.ffprobe.is_none() || self.db.get_setting_bool(KEY, false) {
            return Ok(0);
        }
        let suspects: Vec<(i64, String, i64)> = {
            let conn = self.db.conn()?;
            let mut stmt = conn
                .prepare(
                    "SELECT id, file_path, duration_ms FROM episodes WHERE missing = 0 AND duration_ms > 0
                     AND (duration_ms < 300000 OR file_size * 8.0 / (duration_ms / 1000.0) > 40000000.0)",
                )
                .map_err(|e| e.to_string())?;
            let rows = stmt
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
                .map_err(|e| e.to_string())?;
            rows.flatten().collect()
        };
        let mut fixed = 0;
        for (id, path, stored) in suspects {
            if self.stopping() {
                return Ok(fixed); // not marked done: the rest next time
            }
            let Some(real) = self.probe_duration_ms(Path::new(&path)) else { continue };
            if (real - stored).abs() > 10_000 {
                self.db
                    .conn()?
                    .execute("UPDATE episodes SET duration_ms = ?1 WHERE id = ?2", rusqlite::params![real, id])
                    .map_err(|e| e.to_string())?;
                fixed += 1;
            }
        }
        self.db.set_setting_json(KEY, &serde_json::Value::Bool(true))?;
        Ok(fixed)
    }

    fn probe_duration_ms(&self, file: &Path) -> Option<i64> {
        let ffprobe = self.ffprobe.as_ref()?;
        let mut cmd = Command::new(ffprobe);
        cmd.args([
            "-v",
            "error",
            "-show_entries",
            "format=duration",
            "-of",
            "csv=p=0",
        ])
        .arg(file);
        let (_, out, _) = self.run_cmd(cmd).ok()?;
        let s = String::from_utf8_lossy(&out);
        let first = s.lines().next()?;
        let v: f64 = first.trim().parse().ok()?;
        Some((v * 1000.0) as i64)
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
        let episode: Option<(String, i64, i64)> = conn
            .query_row(
                "SELECT file_path, duration_ms, missing FROM episodes WHERE id = ?1",
                [job.target_id],
                |r| Ok((r.get(0)?, r.get::<_, Option<i64>>(1)?.unwrap_or(0), r.get(2)?)),
            )
            .ok();
        let Some((file_path, duration_ms, missing)) = episode else {
            return (false, "episode row missing".into());
        };
        if crate::GuardCache::default().file_protected(Path::new(&file_path)) {
            return (false, PROTECTED_ERROR.into());
        }
        if missing != 0 || !Path::new(&file_path).exists() {
            return (false, "file missing".into());
        }
        let mut duration_ms = duration_ms;
        if duration_ms == 0 {
            if let Some(d) = self.probe_duration_ms(Path::new(&file_path)) {
                let _ = conn.execute(
                    "UPDATE episodes SET duration_ms = ?1 WHERE id = ?2",
                    rusqlite::params![d, job.target_id],
                );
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
        let cmd = self.frame_cmd(Path::new(&file_path), seek_sec, &part, webp);
        let (ok, error) = self.run_ffmpeg(&cmd);
        let ok = ok && part.exists() && std::fs::rename(&part, &out).is_ok();
        let _ = std::fs::remove_file(&part);
        if ok && out.exists() {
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::Db;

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
        let w = ThumbnailWorker::idle(db.clone(), root.join("thumbs"), Some(ffmpeg), Some(ffprobe), None, crate::events::EventBus::new());
        assert_eq!(w.repair_durations().unwrap(), 1);
        let d: i64 = db.conn().unwrap().query_row("SELECT duration_ms FROM episodes WHERE id = 1", [], |r| r.get(0)).unwrap();
        assert!((29_000..=31_000).contains(&d), "{d}");
        // once only
        db.conn().unwrap().execute("UPDATE episodes SET duration_ms = 1500", []).unwrap();
        assert_eq!(w.repair_durations().unwrap(), 0);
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
