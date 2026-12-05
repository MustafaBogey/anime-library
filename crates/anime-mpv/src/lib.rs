//! libmpv video player for AnimeRune.
//!
//! libmpv decodes (hwdec copy-back) and renders video, subtitles and OSD through its render
//! API, and the frames go to a [`rune::NativeSurface`]. MKV, ASS subtitles and track switching
//! all come from mpv; Rune draws the video and composites UI over it.
//!
//! Two render paths (see [`Stats::gpu`] for the one in use):
//! - **GPU** (Windows): mpv's OpenGL renderer draws into D3D11 textures shared with Rune
//!   (`gpu.rs`), at the element's full size, with high-quality scaling: sharper video and
//!   subtitles on a large window, little CPU.
//! - **software**: `sw`, BGRA into memory, then `NativeSurface::push_bytes`. The fallback when any
//!   GPU step fails (once, logged to stderr), and the path off Windows.
//!
//! `ANIME_MPV_RENDER=sw` forces software; `ANIME_MPV_RENDER=gpu` forces the GPU path, with no
//! fallback, and logs its failures loudly (a player that can't start it fails to start).
//!
//! ```no_run
//! let player = anime_mpv::Player::new(anime_mpv::find_dll().unwrap()).unwrap();
//! let surface = rune::NativeSurface::new();
//! player.attach(surface.clone());
//! player.load(r"E:\Anime\episode.mkv", 0).unwrap();
//! // UI thread, every poll: never blocks, never calls into mpv.
//! let s = player.state();
//! println!("{:.1}/{:.1} paused={}", s.time, s.duration, s.paused);
//! ```
//!
//! Threads (all owned by the `Player`, joined by [`Player::shutdown`] or on drop):
//! - **events**: `mpv_wait_event` → owned copies → the snapshot and the event queue, then the
//!   app's waker. It never calls back into mpv and holds the state lock only to apply a batch.
//! - **render**: owns mpv's render context (and the GL context, on the GPU path), from making
//!   it to freeing it. Woken by mpv's render-update callback; `mpv_render_context_render`, then
//!   the push to the surface.
//! - the caller's thread only issues `mpv_command_async` (queued, returns at once).
//!
//! Loads. Every [`Player::load_with`] returns a load serial, and
//! [`Player::poll_tagged_events`] hands out each event with the serial of the load it belongs
//! to (by mpv's playlist entry ids), so a `FileLoaded` or `Ended` left over from an earlier load
//! (even of the same file) can't be taken for the latest one's.

mod audio;
mod ffi;
mod loads;
mod state;

pub use state::{Chapter, EndReason, Event, Snapshot, Stats, Track, TrackKind};
pub use audio::{AudioRead, read_audio};

use ffi::{Api, Value};
use rune::NativeSurface;
use rune::native_surface::{ByteFrame, ColorInfo, Format};
use std::collections::{HashMap, VecDeque};
use std::ffi::{CString, c_char, c_int, c_void};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, RwLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// Errors from setting up mpv or issuing a command. Failures that happen later inside mpv
/// arrive as [`Event::Error`] or [`EndReason::Error`].
#[derive(Clone, Debug)]
pub struct Error(pub String);
impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for Error {}
pub type Result<T> = std::result::Result<T, Error>;

pub(crate) fn debug_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("ANIME_MPV_DEBUG").is_some())
}
macro_rules! debug {
    ($($t:tt)*) => { if $crate::debug_enabled() { eprintln!("[anime-mpv] {}", format!($($t)*)); } };
}

// After `debug!`, which it uses.
#[cfg(windows)]
mod gpu;

/// The GPU render path is Windows-only: elsewhere every player renders in software.
#[cfg(not(windows))]
mod gpu {
    use std::ffi::{c_char, c_void};
    pub const GL_RGBA8: i32 = 0x8058;
    pub enum Gpu {}
    pub struct Target {
        pub fbo: i32,
    }
    pub fn rune_adapter() -> Option<(i32, u32)> {
        None
    }
    pub unsafe extern "C" fn get_proc_address(_: *mut c_void, _: *const c_char) -> *mut c_void {
        std::ptr::null_mut()
    }
    impl Gpu {
        pub fn new(_: Option<(i32, u32)>) -> Result<Gpu, String> {
            Err("the GPU render path is Windows-only".into())
        }
        pub fn luid(&self) -> (i32, u32) {
            match *self {}
        }
        pub fn renderer(&self) -> &str {
            match *self {}
        }
        pub fn begin(&mut self, _: u32, _: u32, _: Option<u64>) -> Result<Target, String> {
            match *self {}
        }
        pub fn finish(&mut self, _: &Target) -> Result<(), String> {
            match *self {}
        }
        pub fn push(&mut self, _: &Target, _: u64, _: &rune::NativeSurface) -> Result<(), String> {
            match *self {}
        }
    }
}

/// libmpv's file name on this system.
pub const LIB_NAME: &str = if cfg!(windows) {
    "libmpv-2.dll"
} else if cfg!(target_os = "macos") {
    "libmpv.2.dylib"
} else {
    "libmpv.so.2"
};

/// Finds libmpv ([`LIB_NAME`]): `$ANIMERUNE_MPV`, then next to the executable, `bin/` and `lib/`
/// beside it, a macOS bundle's `Frameworks/`, then the system's own copy (Homebrew on macOS, the
/// distribution's package on Linux, which the loader also finds by name).
pub fn find_dll() -> Option<PathBuf> {
    let mut candidates = Vec::new();
    if let Some(p) = std::env::var_os("ANIMERUNE_MPV") {
        candidates.push(PathBuf::from(p));
    }
    if let Some(dir) = std::env::current_exe().ok().and_then(|e| e.parent().map(Path::to_path_buf)) {
        candidates.push(dir.join(LIB_NAME));
        candidates.push(dir.join("bin").join(LIB_NAME));
        candidates.push(dir.join("lib").join(LIB_NAME));
        if cfg!(target_os = "macos") {
            candidates.push(dir.join("..").join("Frameworks").join(LIB_NAME));
        }
    }
    let system: &[&str] = if cfg!(windows) {
        &[]
    } else if cfg!(target_os = "macos") {
        &["/opt/homebrew/lib", "/usr/local/lib"]
    } else {
        &["/usr/lib", "/usr/lib64", "/usr/lib/x86_64-linux-gnu", "/usr/lib/aarch64-linux-gnu", "/usr/local/lib"]
    };
    candidates.extend(system.iter().map(|d| Path::new(d).join(LIB_NAME)));
    candidates.into_iter().find(|p| p.is_file()).or_else(|| {
        // Linux: wherever the dynamic loader finds it by name (ldconfig's cache)
        (cfg!(all(unix, not(target_os = "macos")))
            && unsafe { libloading::Library::new(LIB_NAME) }.is_ok())
        .then(|| PathBuf::from(LIB_NAME))
    })
}

/// Start-up settings. Everything else can change at run time through the player's methods.
#[derive(Clone, Debug)]
pub struct Options {
    /// Initial volume, 0..=130.
    pub volume: f64,
    pub muted: bool,
    /// Preferred audio and subtitle languages (mpv `alang` / `slang` lists).
    pub alang: String,
    pub slang: String,
    /// Hardware decoding. Copy-back modes suit the software renderer: frames come back to
    /// system memory, where mpv converts and blends subtitles anyway.
    pub hwdec: String,
    /// mpv's own log, at verbose level.
    pub log_file: Option<PathBuf>,
    /// Extra mpv options, applied last (they override the defaults above).
    pub extra: Vec<(String, String)>,
}

impl Default for Options {
    fn default() -> Self {
        Options {
            volume: 100.0,
            muted: false,
            alang: "jpn,ja,jp".into(),
            slang: "eng,en".into(),
            hwdec: default_hwdec(),
            log_file: None,
            extra: Vec::new(),
        }
    }
}

/// `$ANIMERUNE_HWDEC` if set, else `auto-copy`; on Linux, software decoding. A VA-API driver
/// runs inside our process and aborts it on a GPU fault (radeonsi on an older Radeon did, on the
/// first frame), and the software renderer gains little from it, so Linux opts in instead.
fn default_hwdec() -> String {
    match std::env::var("ANIMERUNE_HWDEC") {
        Ok(v) if !v.trim().is_empty() => v.trim().to_string(),
        _ if cfg!(target_os = "linux") => "no".into(),
        _ => "auto-copy".into(),
    }
}

/// How [`Player::load_with`] reaches a file's start position.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Start {
    /// The exact millisecond: mpv decodes from the keyframe before it (hundreds of ms on a
    /// long-GOP HEVC encode) before the first frame shows.
    #[default]
    Exact,
    /// The keyframe at or before the position: the first frame shows at once.
    Keyframe,
}

/// The size the render thread asks mpv for, in physical pixels. The aspect ratio is always the
/// video's, so the frame has no letterbox of its own; Rune fits it into the element.
///
/// On the GPU path `Fit` renders like `FitUpscale`: mpv's GPU scaler and screen-size subtitles
/// cost little there, so the video always fills the element at its own resolution.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum RenderSize {
    /// The video's display size (`dwidth`×`dheight`). The default.
    #[default]
    Native,
    /// Fit into this box (the element's size in physical pixels), never above native size: a
    /// small window renders fewer pixels, so less CPU.
    Fit { width: u32, height: u32 },
    /// Fit into this box, above native size too (up to 4K worth of pixels): ASS subtitles are
    /// rasterised at screen resolution, sharper on a large window, for more CPU.
    FitUpscale { width: u32, height: u32 },
}

/// The most pixels a frame gets: 4K's.
const MAX_FRAME_PIXELS: f64 = 3840.0 * 2160.0;

/// mpv's `loadfile` takes an index argument (0.38 and later) going by `mpv-version` ("mpv
/// 0.37.0", "mpv v0.38.0-dirty"); a version it can't read (a git build) counts as new.
pub fn loadfile_takes_index(version: &str) -> bool {
    let v = version.trim();
    let v = v.strip_prefix("mpv").unwrap_or(v).trim().trim_start_matches('v');
    let mut parts = v.split(|c: char| !c.is_ascii_digit()).map(|n| n.parse::<u32>().ok());
    match (parts.next().flatten(), parts.next().flatten()) {
        (Some(major), Some(minor)) => (major, minor) >= (0, 38),
        _ => true,
    }
}

impl RenderSize {
    /// The frame size for a video of `vw`×`vh`: at most 4K worth of pixels, so a file claiming
    /// an absurd size (16384 on a side) can't make every frame a gigabyte.
    pub fn target(self, vw: u32, vh: u32) -> (u32, u32) {
        let (w, h) = self.fit(vw, vh);
        let px = w as f64 * h as f64;
        if px <= MAX_FRAME_PIXELS {
            return (w, h);
        }
        let s = (MAX_FRAME_PIXELS / px).sqrt();
        let even = |v: f64| ((v.floor() as u32) & !1).max(2);
        (even(w as f64 * s), even(h as f64 * s))
    }

    fn fit(self, vw: u32, vh: u32) -> (u32, u32) {
        let (bw, bh, upscale) = match self {
            RenderSize::Native => return (vw, vh),
            RenderSize::Fit { width, height } => (width, height, false),
            RenderSize::FitUpscale { width, height } => (width, height, true),
        };
        if bw < 16 || bh < 16 || vw == 0 || vh == 0 {
            return (vw, vh);
        }
        let mut s = (bw as f64 / vw as f64).min(bh as f64 / vh as f64);
        if upscale {
            s = s.min((3840.0 * 2160.0 / (vw as f64 * vh as f64)).sqrt());
        } else {
            s = s.min(1.0);
        }
        if s >= 1.0 && !upscale {
            return (vw, vh);
        }
        let even = |v: f64| ((v.round() as u32) & !1).clamp(16, 16384);
        (even(vw as f64 * s), even(vh as f64 * s))
    }

    /// What the GPU path renders for this size: `Fit` upscales too.
    fn upscaled(self) -> RenderSize {
        match self {
            RenderSize::Fit { width, height } => RenderSize::FitUpscale { width, height },
            other => other,
        }
    }
}

/// Observed properties: index + 1 is the observe id.
const PROPS: &[(&str, c_int)] = &[
    ("time-pos", ffi::FORMAT_DOUBLE),
    ("duration", ffi::FORMAT_DOUBLE),
    ("pause", ffi::FORMAT_FLAG),
    ("mute", ffi::FORMAT_FLAG),
    ("volume", ffi::FORMAT_DOUBLE),
    ("eof-reached", ffi::FORMAT_FLAG),
    ("idle-active", ffi::FORMAT_FLAG),
    ("seeking", ffi::FORMAT_FLAG),
    ("paused-for-cache", ffi::FORMAT_FLAG),
    ("dwidth", ffi::FORMAT_INT64),
    ("dheight", ffi::FORMAT_INT64),
    ("track-list", ffi::FORMAT_NODE),
    ("aid", ffi::FORMAT_STRING),
    ("sid", ffi::FORMAT_STRING),
    ("chapter", ffi::FORMAT_INT64),
    ("chapter-list", ffi::FORMAT_NODE),
    ("container-fps", ffi::FORMAT_DOUBLE),
    ("frame-drop-count", ffi::FORMAT_INT64),
    ("decoder-frame-drop-count", ffi::FORMAT_INT64),
    ("path", ffi::FORMAT_STRING),
    ("media-title", ffi::FORMAT_STRING),
];

#[derive(Clone, Copy, PartialEq, Eq)]
enum Prop {
    TimePos = 1,
    Duration,
    Pause,
    Mute,
    Volume,
    EofReached,
    IdleActive,
    Seeking,
    PausedForCache,
    Dwidth,
    Dheight,
    TrackList,
    Aid,
    Sid,
    Chapter,
    ChapterList,
    ContainerFps,
    VoDrops,
    DecoderDrops,
    Path,
    MediaTitle,
}

impl Prop {
    fn from_id(id: u64) -> Option<Prop> {
        use Prop::*;
        const ALL: [Prop; 21] = [
            TimePos, Duration, Pause, Mute, Volume, EofReached, IdleActive, Seeking, PausedForCache, Dwidth, Dheight,
            TrackList, Aid, Sid, Chapter, ChapterList, ContainerFps, VoDrops, DecoderDrops, Path, MediaTitle,
        ];
        ALL.get((id as usize).checked_sub(1)?).copied()
    }
}

/// An mpv event, copied out of mpv's buffer before the next `mpv_wait_event`.
enum Raw {
    Prop(Prop, Value),
    StartFile { entry: Option<i64> },
    EndFile { reason: c_int, error: c_int, entry: Option<i64> },
    FileLoaded,
    PlaybackRestart,
    Reply { userdata: u64, error: c_int, entry: Option<i64> },
    Shutdown,
}

#[derive(Clone, Copy)]
struct Ptr(*mut c_void);
// SAFETY: the mpv client handle is thread-safe. (The render context never leaves the render
// thread: `Renderer` owns it.)
unsafe impl Send for Ptr {}
unsafe impl Sync for Ptr {}

#[derive(Default)]
struct RenderSignal {
    update: bool,
    redraw: bool,
    stop: bool,
}

struct StateCell {
    work: Snapshot,
    published: Arc<Snapshot>,
}

impl StateCell {
    fn publish(&mut self) -> Arc<Snapshot> {
        self.work.rev += 1;
        self.published = Arc::new(self.work.clone());
        self.published.clone()
    }
}

type Callback = Arc<dyn Fn(&Event) + Send + Sync>;

#[derive(Default)]
struct Hooks {
    waker: Option<rune::Waker>,
    callback: Option<Callback>,
}

struct Shared {
    api: Api,
    handle: Ptr,
    /// Readers hold it to issue commands; `shutdown` takes it exclusively before destroying.
    alive: RwLock<bool>,
    state: Mutex<StateCell>,
    /// Events, each with the serial of the load it belongs to.
    queue: Mutex<VecDeque<(u64, Event)>>,
    loads: Mutex<loads::Loads>,
    hooks: Mutex<Hooks>,
    surface: Mutex<Option<NativeSurface>>,
    signal: Mutex<RenderSignal>,
    signal_cv: Condvar,
    render_size: Mutex<RenderSize>,
    /// `dwidth << 32 | dheight`, written by the event thread for the render thread.
    video_size: AtomicU64,
    stats: Mutex<Stats>,
    pending: Mutex<HashMap<u64, String>>,
    next_userdata: AtomicU64,
    stop_events: AtomicBool,
    time_wake_ms: AtomicU64,
    /// Bumped whenever the surface is cleared; a frame rendered across a bump is dropped, so a
    /// render in flight during `stop` can't put the old picture back.
    epoch: AtomicU64,
    /// mpv older than 0.38: `loadfile` takes its per-file options third (no index argument).
    legacy_loadfile: bool,
}

const QUEUE_CAP: usize = 1024;

impl Shared {
    fn clear_surface(&self) {
        self.epoch.fetch_add(1, Ordering::SeqCst);
        if let Some(s) = self.surface.lock().unwrap().as_ref() {
            s.clear();
        }
    }

    fn request_redraw(&self) {
        if let Ok(mut s) = self.signal.lock() {
            s.redraw = true;
        }
        self.signal_cv.notify_one();
    }

    fn wake(&self) {
        let waker = self.hooks.lock().unwrap().waker.clone();
        if let Some(w) = waker {
            w();
        }
    }

    fn emit(&self, events: Vec<(u64, Event)>) {
        if events.is_empty() {
            return;
        }
        let callback = self.hooks.lock().unwrap().callback.clone();
        if let Some(cb) = &callback {
            for (_, e) in &events {
                cb(e);
            }
        }
        let mut q = self.queue.lock().unwrap();
        for e in events {
            if q.len() >= QUEUE_CAP {
                q.pop_front();
            }
            q.push_back(e);
        }
    }

    fn command(&self, args: &[&str]) -> Result<()> {
        self.command_for(args, None)
    }

    /// [`command`](Self::command); with `load`, the command is that load's `loadfile` (its
    /// reply names the playlist entry whose events are the load's).
    fn command_for(&self, args: &[&str], load: Option<u64>) -> Result<()> {
        let owned = args
            .iter()
            .map(|a| CString::new(*a).map_err(|_| Error(format!("NUL in mpv argument {a:?}"))))
            .collect::<Result<Vec<_>>>()?;
        let mut argv: Vec<*const c_char> = owned.iter().map(|c| c.as_ptr()).collect();
        argv.push(std::ptr::null());
        let alive = self.alive.read().unwrap();
        if !*alive {
            return Err(Error("player is shut down".into()));
        }
        let userdata = self.next_userdata.fetch_add(1, Ordering::Relaxed);
        self.pending.lock().unwrap().insert(userdata, args.join(" "));
        if let Some(n) = load {
            self.loads.lock().unwrap().sent(userdata, n);
        }
        // SAFETY: live handle (guarded by `alive`), NULL-terminated argv of live CStrings; mpv
        // copies the arguments before returning.
        let r = unsafe { (self.api.command_async)(self.handle.0, userdata, argv.as_ptr()) };
        if r < 0 {
            self.pending.lock().unwrap().remove(&userdata);
            self.loads.lock().unwrap().reply(userdata, None);
            return Err(Error(format!("{}: {}", args.join(" "), self.api.err(r))));
        }
        Ok(())
    }
}

unsafe extern "C" fn on_render_update(data: *mut c_void) {
    // SAFETY: `data` is the `Shared` the player keeps alive until after the callback is unset
    // and the render context freed. Never panic across the FFI boundary.
    let sh = unsafe { &*(data as *const Shared) };
    if let Ok(mut s) = sh.signal.lock() {
        s.update = true;
    }
    sh.signal_cv.notify_one();
}

/// The player. Create one per app (it owns one mpv core) and reuse it across files.
pub struct Player {
    sh: Arc<Shared>,
    events_thread: Mutex<Option<JoinHandle<()>>>,
    render_thread: Mutex<Option<JoinHandle<()>>>,
    down: AtomicBool,
    started: Instant,
}

impl Player {
    pub fn new(dll: impl AsRef<Path>) -> Result<Arc<Player>> {
        Self::with_options(dll, Options::default())
    }

    pub fn with_options(dll: impl AsRef<Path>, opts: Options) -> Result<Arc<Player>> {
        let api = Api::load(dll.as_ref()).map_err(Error)?;
        // SAFETY: the documented libmpv sequence: create → options → initialize → observe →
        // render context (made on the render thread, which owns it). Every failure path destroys
        // what it created.
        unsafe {
            debug!("libmpv client API {:#x}", (api.client_api_version)());
            let h = (api.create)();
            if h.is_null() {
                return Err(Error("mpv_create failed".into()));
            }
            let set = |k: &str, v: &str| -> c_int {
                let (Ok(kc), Ok(vc)) = (CString::new(k), CString::new(v)) else { return -1 };
                let r = (api.set_option_string)(h, kc.as_ptr(), vc.as_ptr());
                if r < 0 {
                    debug!("option {k}={v}: {}", api.err(r));
                }
                r
            };
            let volume = format!("{}", opts.volume.clamp(0.0, 130.0));
            for (k, v) in [
                ("vo", "libmpv"),
                ("hwdec", opts.hwdec.as_str()),
                ("keep-open", "yes"),
                ("idle", "yes"),
                ("terminal", "no"),
                ("osc", "no"),
                ("input-default-bindings", "no"),
                ("input-vo-keyboard", "no"),
                ("load-scripts", "no"),
                ("ytdl", "no"),
                // The app draws its own controls; mpv's OSD is only for `show_text`.
                ("osd-level", "1"),
                ("osd-bar", "no"),
                ("osd-on-seek", "no"),
                ("alang", opts.alang.as_str()),
                ("slang", opts.slang.as_str()),
                ("volume-max", "130"),
                ("volume", volume.as_str()),
                ("mute", if opts.muted { "yes" } else { "no" }),
                ("audio-client-name", "AnimeRune"),
                ("hr-seek", "default"),
            ] {
                set(k, v);
            }
            if let Some(log) = &opts.log_file {
                set("log-file", &log.to_string_lossy());
                set("msg-level", "all=v");
            }
            for (k, v) in &opts.extra {
                set(k, v);
            }
            let r = (api.initialize)(h);
            if r < 0 {
                (api.terminate_destroy)(h);
                return Err(Error(format!("mpv_initialize: {}", api.err(r))));
            }
            for (i, (name, format)) in PROPS.iter().enumerate() {
                let n = CString::new(*name).unwrap();
                let r = (api.observe_property)(h, i as u64 + 1, n.as_ptr(), *format);
                if r < 0 {
                    debug!("observe {name}: {}", api.err(r));
                }
            }
            if debug_enabled() {
                // ANIME_MPV_DEBUG=info (or v, debug…) picks mpv's log level; anything else: warn.
                let level = std::env::var("ANIME_MPV_DEBUG").ok().filter(|l| ["fatal", "error", "warn", "info", "v", "debug", "trace"].contains(&l.as_str()));
                let level = CString::new(level.unwrap_or_else(|| "warn".into())).unwrap();
                (api.request_log_messages)(h, level.as_ptr());
            }
            let version = {
                let name = CString::new("mpv-version").unwrap();
                let p = (api.get_property_string)(h, name.as_ptr());
                if p.is_null() {
                    String::new()
                } else {
                    let v = std::ffi::CStr::from_ptr(p).to_string_lossy().into_owned();
                    (api.free)(p as *mut c_void);
                    v
                }
            };
            debug!("{version}");
            let legacy_loadfile = !loadfile_takes_index(&version);
            let work = Snapshot { idle: true, volume: opts.volume, muted: opts.muted, ..Snapshot::default() };
            let sh = Arc::new(Shared {
                api,
                handle: Ptr(h),
                alive: RwLock::new(true),
                state: Mutex::new(StateCell { published: Arc::new(work.clone()), work }),
                queue: Mutex::default(),
                loads: Mutex::default(),
                hooks: Mutex::default(),
                surface: Mutex::default(),
                signal: Mutex::default(),
                signal_cv: Condvar::new(),
                render_size: Mutex::default(),
                video_size: AtomicU64::new(0),
                stats: Mutex::default(),
                pending: Mutex::default(),
                next_userdata: AtomicU64::new(1),
                stop_events: AtomicBool::new(false),
                time_wake_ms: AtomicU64::new(250),
                epoch: AtomicU64::new(0),
                legacy_loadfile,
            });
            let events = {
                let sh = sh.clone();
                std::thread::Builder::new().name("mpv-events".into()).spawn(move || event_loop(sh))
            };
            // The render thread makes the render context and says whether it could.
            let (ready_tx, ready_rx) = std::sync::mpsc::sync_channel::<Result<()>>(1);
            let render = {
                let sh = sh.clone();
                let extra: Vec<String> = opts.extra.iter().map(|(k, _)| k.clone()).collect();
                std::thread::Builder::new().name("mpv-render".into()).spawn(move || match Renderer::new(sh, extra) {
                    Ok(r) => {
                        let _ = ready_tx.send(Ok(()));
                        drop(ready_tx);
                        render_loop(r);
                    }
                    Err(e) => {
                        let _ = ready_tx.send(Err(e));
                    }
                })
            };
            let player = Arc::new(Player {
                sh: sh.clone(),
                events_thread: Mutex::new(None),
                render_thread: Mutex::new(None),
                down: AtomicBool::new(false),
                started: Instant::now(),
            });
            match (events, render) {
                (Ok(e), Ok(r)) => {
                    *player.events_thread.lock().unwrap() = Some(e);
                    *player.render_thread.lock().unwrap() = Some(r);
                    // A load reaching mpv before the render context exists would find no VO
                    // and play without video: return only once it is made.
                    let made = ready_rx.recv().unwrap_or_else(|_| Err(Error("the render thread stopped while starting".into())));
                    match made {
                        Ok(()) => Ok(player),
                        Err(e) => {
                            player.shutdown();
                            Err(e)
                        }
                    }
                }
                (e, r) => {
                    *player.events_thread.lock().unwrap() = e.ok();
                    *player.render_thread.lock().unwrap() = r.ok();
                    player.shutdown();
                    Err(Error("could not start mpv threads".into()))
                }
            }
        }
    }

    // -- wiring ----------------------------------------------------------------------------

    /// Sends frames to `surface` (replacing any earlier one). Rendering starts at once; a
    /// paused frame is redrawn into the new surface.
    pub fn attach(&self, surface: NativeSurface) {
        *self.sh.surface.lock().unwrap() = Some(surface);
        self.sh.request_redraw();
    }

    /// Stops sending frames (and clears the surface that was attached).
    pub fn detach(&self) {
        self.sh.epoch.fetch_add(1, Ordering::SeqCst);
        if let Some(s) = self.sh.surface.lock().unwrap().take() {
            s.clear();
        }
    }

    /// Called (from the event thread) whenever the snapshot or event queue changes, so pass the
    /// Rune `Waker` from `setup`. Time-only changes wake at most every
    /// [`set_time_wake_interval`](Self::set_time_wake_interval).
    pub fn set_waker(&self, waker: rune::Waker) {
        self.sh.hooks.lock().unwrap().waker = Some(waker);
    }

    /// Runs on the event thread for every event, before it is queued. Keep it short; it may
    /// call the player's command methods.
    pub fn set_event_callback(&self, f: impl Fn(&Event) + Send + Sync + 'static) {
        self.sh.hooks.lock().unwrap().callback = Some(Arc::new(f));
    }

    /// The longest the waker stays quiet while only the clock moves (default 250 ms).
    pub fn set_time_wake_interval(&self, interval: Duration) {
        self.sh.time_wake_ms.store(interval.as_millis() as u64, Ordering::Relaxed);
    }

    /// Takes the queued events (up to the last 1024).
    pub fn poll_events(&self) -> Vec<Event> {
        self.sh.queue.lock().unwrap().drain(..).map(|(_, e)| e).collect()
    }

    /// [`poll_events`](Self::poll_events), each with the serial of the load it belongs to (what
    /// [`load_with`](Self::load_with) returned; 0 before the first load). `FileLoaded` and
    /// `Ended` carry their own file's load, so a stale one (the same file loaded again, or an
    /// earlier file's error) is told apart from the latest load's.
    pub fn poll_tagged_events(&self) -> Vec<(u64, Event)> {
        self.sh.queue.lock().unwrap().drain(..).collect()
    }

    /// The serial of the last load handed to mpv (0 before the first).
    pub fn last_load(&self) -> u64 {
        self.sh.loads.lock().unwrap().issued()
    }

    /// The latest state. Never blocks on mpv; costs a mutex lock and an `Arc` clone.
    pub fn state(&self) -> Arc<Snapshot> {
        self.sh.state.lock().unwrap().published.clone()
    }

    pub fn tracks(&self) -> Arc<[Track]> {
        self.state().tracks.clone()
    }

    pub fn stats(&self) -> Stats {
        *self.sh.stats.lock().unwrap()
    }

    /// See [`RenderSize`]. Call it when the video element's physical size changes.
    pub fn set_render_size(&self, size: RenderSize) {
        let mut cur = self.sh.render_size.lock().unwrap();
        if *cur != size {
            *cur = size;
            drop(cur);
            self.sh.request_redraw();
        }
    }

    pub fn render_size(&self) -> RenderSize {
        *self.sh.render_size.lock().unwrap()
    }

    // -- playback --------------------------------------------------------------------------

    /// Opens `path`, replacing the current file, starting at `start_ms` (0: the beginning),
    /// playing (unpaused), with audio and subtitles chosen afresh by the language preferences
    /// (re-apply a remembered per-title choice with `set_track` after `FileLoaded`).
    /// The snapshot shows `loading` at once; `FileLoaded` then `PlaybackRestart` follow, or
    /// `Ended(Error)`. Returns the load's serial (see
    /// [`poll_tagged_events`](Self::poll_tagged_events)).
    pub fn load(&self, path: impl AsRef<Path>, start_ms: i64) -> Result<u64> {
        self.load_with(path, start_ms, Start::Exact)
    }

    /// [`load`](Self::load), choosing how `start_ms` is reached. [`Start::Keyframe`] starts at
    /// the keyframe at or before `start_ms` (a resume a few seconds early) and shows the first
    /// frame several hundred milliseconds sooner on long-GOP encodes; it applies to this file's
    /// start only, so later seeks stay exact. Returns the load's serial.
    pub fn load_with(&self, path: impl AsRef<Path>, start_ms: i64, mode: Start) -> Result<u64> {
        self.open(path.as_ref(), start_ms, mode, false)
    }

    /// [`load`](Self::load), but paused: the file opens at `start_ms` and its first frame is
    /// decoded and drawn once (into the attached surface), then nothing more renders and no
    /// audio plays until [`set_pause(false)`](Self::set_pause). For warming a file the user is
    /// likely to play: the unpause then shows motion at once. Returns the load's serial.
    pub fn preload(&self, path: impl AsRef<Path>, start_ms: i64) -> Result<u64> {
        self.open(path.as_ref(), start_ms, Start::Exact, true)
    }

    fn open(&self, path: &Path, start_ms: i64, mode: Start, paused: bool) -> Result<u64> {
        let p = path.to_str().ok_or_else(|| Error(format!("path is not UTF-8: {}", path.display())))?;
        let mut start = format!("start={:.3}", start_ms.max(0) as f64 / 1000.0);
        if mode == Start::Keyframe {
            start.push_str(",hr-seek=no");
        }
        // loadfile <url> <flags> <index> <options>: the per-file `start` applies to this file
        // only, so the first frame shown is already the resume point. Before mpv 0.38 (the
        // libmpv2 Debian and Ubuntu ship) there is no index: the options come third.
        let args: Vec<&str> = match (start_ms > 0, self.sh.legacy_loadfile) {
            (true, false) => vec!["loadfile", p, "replace", "-1", &start],
            (true, true) => vec!["loadfile", p, "replace", &start],
            (false, _) => vec!["loadfile", p, "replace"],
        };
        // `pause` outlives the file, and keep-open pauses at EOF: start the new file playing
        // (or held, for a preload). Async commands run in order, so this lands before the load.
        self.sh.command(&["set", "pause", if paused { "yes" } else { "no" }])?;
        // A selection set at run time is sticky in mpv: without this, episode 1's "subtitles
        // off" or "audio #2" would carry into episode 2, where #2 may be another language.
        self.sh.command(&["set", "aid", "auto"])?;
        self.sh.command(&["set", "sid", "auto"])?;
        let load = self.sh.loads.lock().unwrap().next();
        self.sh.command_for(&args, Some(load))?;
        {
            let mut st = self.sh.state.lock().unwrap();
            let w = &mut st.work;
            w.loading = true;
            w.idle = false;
            w.eof = false;
            w.ended = None;
            w.path = Some(Arc::from(p));
            w.time = start_ms.max(0) as f64 / 1000.0;
            w.duration = 0.0;
            st.publish();
        }
        self.sh.wake();
        Ok(load)
    }

    pub fn set_pause(&self, paused: bool) -> Result<()> {
        self.sh.command(&["set", "pause", if paused { "yes" } else { "no" }])
    }

    pub fn toggle_pause(&self) -> Result<()> {
        self.sh.command(&["cycle", "pause"])
    }

    /// Exact seek to `ms` from the start.
    pub fn seek_abs(&self, ms: i64) -> Result<()> {
        self.sh.command(&["seek", &secs(ms.max(0)), "absolute+exact"])
    }

    /// Exact seek by `ms` (negative: back). Repeated calls accumulate inside mpv.
    pub fn seek_rel(&self, ms: i64) -> Result<()> {
        self.sh.command(&["seek", &secs(ms), "relative+exact"])
    }

    /// Volume 0..=130.
    pub fn set_volume(&self, volume: f64) -> Result<()> {
        self.sh.command(&["set", "volume", &format!("{:.1}", volume.clamp(0.0, 130.0))])
    }

    pub fn add_volume(&self, delta: f64) -> Result<()> {
        let v = self.state().volume + delta;
        self.set_volume(v)
    }

    pub fn set_mute(&self, muted: bool) -> Result<()> {
        self.sh.command(&["set", "mute", if muted { "yes" } else { "no" }])
    }

    pub fn toggle_mute(&self) -> Result<()> {
        self.sh.command(&["cycle", "mute"])
    }

    /// Selects a track by its id, or turns the kind off with `None` (subtitles off).
    pub fn set_track(&self, kind: TrackKind, id: Option<i64>) -> Result<()> {
        let v = id.map(|i| i.to_string()).unwrap_or_else(|| "no".into());
        self.sh.command(&["set", kind.property(), &v])
    }

    /// Selects the next track of `kind`, by the latest snapshot. Subtitles cycle through "off"
    /// too; audio and video don't.
    pub fn cycle_track(&self, kind: TrackKind) -> Result<Option<i64>> {
        let s = self.state();
        let mut ids: Vec<Option<i64>> = s.tracks_of(kind).map(|t| Some(t.id)).collect();
        if ids.is_empty() {
            return Ok(None);
        }
        if kind == TrackKind::Sub {
            ids.push(None);
        }
        let cur = match kind {
            TrackKind::Audio => s.aid,
            TrackKind::Sub => s.sid,
            TrackKind::Video => s.current(kind).map(|t| t.id),
        };
        let next = match ids.iter().position(|i| *i == cur) {
            Some(i) => ids[(i + 1) % ids.len()],
            None => ids[0],
        };
        self.set_track(kind, next)?;
        Ok(next)
    }

    /// Jumps `delta` chapters (mpv clamps, and seeks to the end past the last one).
    pub fn add_chapter(&self, delta: i64) -> Result<()> {
        self.sh.command(&["add", "chapter", &delta.to_string()])
    }

    pub fn set_chapter(&self, index: i64) -> Result<()> {
        self.sh.command(&["set", "chapter", &index.to_string()])
    }

    /// mpv's OSD message, drawn into the video frame (so it shows in screenshots of the
    /// surface too). The app's own overlay is usually the better place for text.
    pub fn show_text(&self, text: &str, ms: u32) -> Result<()> {
        self.sh.command(&["show-text", text, &ms.to_string()])
    }

    /// Any mpv command, asynchronously (failures arrive as `Event::Error`).
    pub fn command(&self, args: &[&str]) -> Result<()> {
        self.sh.command(args)
    }

    /// Any mpv property, as a string, asynchronously.
    pub fn set_property(&self, name: &str, value: &str) -> Result<()> {
        self.sh.command(&["set", name, value])
    }

    /// Stops playback and clears the surface; the player stays ready for the next `load`.
    pub fn stop(&self) -> Result<()> {
        let r = self.sh.command(&["stop"]);
        self.sh.clear_surface();
        r
    }

    /// `stop` and `detach`: the player screen went away.
    pub fn close(&self) -> Result<()> {
        let r = self.stop();
        self.detach();
        r
    }

    /// Orderly teardown, idempotent: pause (audio stops at once) → render thread frees the
    /// render context (and GL) and is joined → event thread woken and joined →
    /// `mpv_terminate_destroy`.
    /// Returns the last snapshot, for a final progress save. Also runs on drop.
    pub fn shutdown(&self) -> Arc<Snapshot> {
        let last = self.state();
        if self.down.swap(true, Ordering::SeqCst) {
            return last;
        }
        let t0 = Instant::now();
        let sh = &self.sh;
        let _ = sh.command(&["set", "pause", "yes"]);
        if let Ok(mut s) = sh.signal.lock() {
            s.stop = true;
        }
        sh.signal_cv.notify_all();
        // Joining from a player thread (the last `Arc<Player>` dropped inside an event
        // callback) would wait for itself: leave that thread to finish on its own.
        let join = |slot: &Mutex<Option<JoinHandle<()>>>| {
            if let Some(t) = slot.lock().unwrap().take()
                && t.thread().id() != std::thread::current().id()
            {
                let _ = t.join();
            }
        };
        // The render thread unsets the update callback and frees the render context as it
        // leaves (`Renderer`'s drop, which runs on unwind too): it is gone before the core.
        join(&self.render_thread);
        // Waits for commands in flight; later ones fail with "shut down". Released at once,
        // so an event callback issuing a command can't block the join below.
        *sh.alive.write().unwrap() = false;
        sh.stop_events.store(true, Ordering::SeqCst);
        // SAFETY: the handle is still valid; wakeup makes wait_event return so the loop sees stop.
        unsafe { (sh.api.wakeup)(sh.handle.0) };
        join(&self.events_thread);
        // SAFETY: no command can reach mpv (`alive` is false) and the event loop has exited, or
        // is this thread, which returns to the loop only to see `stop_events` and leave.
        unsafe { (sh.api.terminate_destroy)(sh.handle.0) };
        sh.epoch.fetch_add(1, Ordering::SeqCst);
        if let Some(s) = sh.surface.lock().unwrap().take() {
            s.clear();
        }
        debug!("shutdown in {:?} (uptime {:?})", t0.elapsed(), self.started.elapsed());
        last
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn secs(ms: i64) -> String {
    format!("{:.3}", ms as f64 / 1000.0)
}

// -- event thread ----------------------------------------------------------------------------

fn read_event(api: &Api, ev: &ffi::Event) -> Option<Raw> {
    // SAFETY: `ev` and the data it points to stay valid until the next mpv_wait_event; every
    // field is copied out here. Data layouts follow the event id.
    unsafe {
        Some(match ev.event_id {
            ffi::EVENT_SHUTDOWN => Raw::Shutdown,
            ffi::EVENT_START_FILE => Raw::StartFile {
                entry: (!ev.data.is_null()).then(|| (*(ev.data as *const ffi::EventStartFile)).playlist_entry_id),
            },
            ffi::EVENT_FILE_LOADED => Raw::FileLoaded,
            ffi::EVENT_PLAYBACK_RESTART => Raw::PlaybackRestart,
            ffi::EVENT_END_FILE if !ev.data.is_null() => {
                let e = &*(ev.data as *const ffi::EventEndFile);
                Raw::EndFile { reason: e.reason, error: e.error, entry: Some(e.playlist_entry_id).filter(|&id| id > 0) }
            }
            ffi::EVENT_COMMAND_REPLY | ffi::EVENT_SET_PROPERTY_REPLY => {
                // loadfile's result: { playlist_entry_id = N }
                let entry = if ev.event_id == ffi::EVENT_COMMAND_REPLY && !ev.data.is_null() && ev.error >= 0 {
                    let c = &*(ev.data as *const ffi::EventCommand);
                    match Value::from_node(&c.result).get("playlist_entry_id") {
                        Some(Value::Int(i)) => Some(*i),
                        _ => None,
                    }
                } else {
                    None
                };
                Raw::Reply { userdata: ev.reply_userdata, error: ev.error, entry }
            }
            ffi::EVENT_PROPERTY_CHANGE if !ev.data.is_null() => {
                let p = &*(ev.data as *const ffi::EventProperty);
                let prop = Prop::from_id(ev.reply_userdata)?;
                let value = if p.data.is_null() {
                    Value::None
                } else {
                    match p.format {
                        ffi::FORMAT_FLAG => Value::Flag(*(p.data as *const c_int) != 0),
                        ffi::FORMAT_INT64 => Value::Int(*(p.data as *const i64)),
                        ffi::FORMAT_DOUBLE => Value::Double(*(p.data as *const f64)),
                        ffi::FORMAT_STRING => {
                            ffi::cstr(*(p.data as *const *const c_char)).map(Value::Str).unwrap_or(Value::None)
                        }
                        ffi::FORMAT_NODE => Value::from_node(p.data as *const ffi::Node),
                        _ => Value::None,
                    }
                };
                Raw::Prop(prop, value)
            }
            ffi::EVENT_LOG_MESSAGE if !ev.data.is_null() => {
                let m = &*(ev.data as *const ffi::EventLogMessage);
                debug!(
                    "mpv {} [{}] {}",
                    ffi::cstr(m.level).unwrap_or_default(),
                    ffi::cstr(m.prefix).unwrap_or_default(),
                    ffi::cstr(m.text).unwrap_or_default().trim_end()
                );
                return None;
            }
            ffi::EVENT_NONE => return None,
            _ => {
                let _ = api;
                return None;
            }
        })
    }
}

struct Ticker {
    last_wake: Instant,
    last_progress: Instant,
}

fn event_loop(sh: Arc<Shared>) {
    let mut tick = Ticker { last_wake: Instant::now(), last_progress: Instant::now() - Duration::from_secs(2) };
    let mut raws: Vec<Raw> = Vec::with_capacity(64);
    loop {
        // Block for the first event (or `mpv_wakeup`), then drain what's queued without waiting.
        let mut timeout = -1.0;
        let mut quit = false;
        raws.clear();
        for _ in 0..512 {
            // SAFETY: the handle outlives this thread (joined before terminate_destroy).
            let ev = unsafe { &*(sh.api.wait_event)(sh.handle.0, timeout) };
            timeout = 0.0;
            if ev.event_id == ffi::EVENT_NONE {
                break;
            }
            match read_event(&sh.api, ev) {
                Some(Raw::Shutdown) => {
                    quit = true;
                    break;
                }
                Some(r) => raws.push(r),
                None => {}
            }
        }
        apply(&sh, raws.drain(..), &mut tick);
        if quit || sh.stop_events.load(Ordering::SeqCst) {
            if quit {
                let load = sh.loads.lock().unwrap().current();
                sh.emit(vec![(load, Event::Ended(EndReason::Quit))]);
                sh.wake();
            }
            break;
        }
    }
}

fn apply(sh: &Shared, raws: impl Iterator<Item = Raw>, tick: &mut Ticker) {
    let mut events: Vec<(u64, Event)> = Vec::new();
    let mut loads = sh.loads.lock().unwrap();
    let mut changed = false;
    let mut significant = false;
    let mut time_moved = false;
    let mut redraw = false;
    let mut clear = false;
    let mut st = sh.state.lock().unwrap();
    for raw in raws {
        changed = true;
        let w = &mut st.work;
        match raw {
            Raw::Prop(Prop::TimePos, v) => {
                w.time = num(&v).unwrap_or(0.0).max(0.0);
                time_moved = true;
                continue;
            }
            Raw::Prop(prop, v) => {
                let mut evs = Vec::new();
                apply_prop(sh, w, prop, v, &mut evs, &mut redraw, &mut clear);
                events.extend(evs.into_iter().map(|e| (loads.current(), e)));
            }
            Raw::StartFile { entry } => {
                loads.started(entry);
                w.loading = true;
                w.idle = false;
                w.eof = false;
                w.ended = None;
                clear = true;
            }
            Raw::FileLoaded => {
                if let Some(p) = &w.path {
                    events.push((loads.current(), Event::FileLoaded { path: p.clone() }));
                }
            }
            Raw::PlaybackRestart => {
                w.loading = false;
                w.seeking = false;
                events.push((loads.current(), Event::PlaybackRestart));
            }
            Raw::EndFile { reason, error, entry } => {
                let why = match reason {
                    ffi::END_EOF => EndReason::Eof,
                    ffi::END_STOP => EndReason::Stopped,
                    ffi::END_QUIT => EndReason::Quit,
                    ffi::END_ERROR => EndReason::Error(sh.api.err(error)),
                    _ => EndReason::Stopped,
                };
                let load = loads.ended(entry);
                // an older load's end (a file a newer load already replaced) leaves the state be
                if load == loads.current() {
                    w.loading = false;
                    w.ended = Some(why.clone());
                }
                events.push((load, Event::Ended(why)));
            }
            Raw::Reply { userdata, error, entry } => {
                let what = sh.pending.lock().unwrap().remove(&userdata);
                let load = loads.reply(userdata, entry);
                if error < 0 {
                    let msg = format!("{}: {}", what.unwrap_or_else(|| "mpv command".into()), sh.api.err(error));
                    debug!("{msg}");
                    events.push((load.unwrap_or(0), Event::Error(msg)));
                }
                continue;
            }
            Raw::Shutdown => {}
        }
        significant = true;
    }
    let now = Instant::now();
    if time_moved && now.duration_since(tick.last_progress) >= Duration::from_millis(1000) {
        tick.last_progress = now;
        events.push((loads.current(), Event::Progress { time: st.work.time, duration: st.work.duration }));
    }
    drop(loads);
    if changed {
        st.publish();
    }
    drop(st);
    if clear {
        sh.clear_surface();
    }
    if redraw {
        sh.request_redraw();
    }
    let has_events = !events.is_empty();
    sh.emit(events);
    let quiet = Duration::from_millis(sh.time_wake_ms.load(Ordering::Relaxed));
    if significant || has_events || (time_moved && now.duration_since(tick.last_wake) >= quiet) {
        tick.last_wake = now;
        sh.wake();
    }
}

fn num(v: &Value) -> Option<f64> {
    match v {
        Value::Double(d) if d.is_finite() => Some(*d),
        Value::Int(i) => Some(*i as f64),
        _ => None,
    }
}

fn flag(v: &Value) -> bool {
    matches!(v, Value::Flag(true))
}

fn text(v: Value) -> Option<Arc<str>> {
    match v {
        Value::Str(s) => Some(Arc::from(s)),
        _ => None,
    }
}

fn track_id(v: &Value) -> Option<i64> {
    match v {
        Value::Str(s) => s.parse().ok(),
        Value::Int(i) => Some(*i),
        _ => None,
    }
}

fn apply_prop(
    sh: &Shared,
    w: &mut Snapshot,
    prop: Prop,
    v: Value,
    events: &mut Vec<Event>,
    redraw: &mut bool,
    clear: &mut bool,
) {
    match prop {
        Prop::TimePos => {}
        Prop::Duration => w.duration = num(&v).unwrap_or(0.0).max(0.0),
        Prop::Pause => w.paused = flag(&v),
        Prop::Mute => w.muted = flag(&v),
        Prop::Volume => w.volume = num(&v).unwrap_or(w.volume),
        Prop::EofReached => {
            let eof = flag(&v);
            if eof && !w.eof && w.path.is_some() && !w.idle {
                w.ended = Some(EndReason::Eof);
                events.push(Event::Ended(EndReason::Eof));
            } else if !eof && w.ended == Some(EndReason::Eof) {
                w.ended = None;
            }
            w.eof = eof;
        }
        Prop::IdleActive => {
            w.idle = flag(&v);
            if w.idle {
                w.loading = false;
                w.path = None;
                w.media_title = None;
                w.time = 0.0;
                w.duration = 0.0;
                *clear = true;
            }
        }
        Prop::Seeking => w.seeking = flag(&v),
        Prop::PausedForCache => w.buffering = flag(&v),
        Prop::Dwidth | Prop::Dheight => {
            let d = match v {
                Value::Int(i) if i > 0 => i.min(16384) as u32,
                _ => 0,
            };
            // The halves arrive as separate events; keep each until both are known.
            let old = sh.video_size.load(Ordering::Relaxed);
            let (mut vw, mut vh) = ((old >> 32) as u32, old as u32);
            if prop == Prop::Dwidth { vw = d } else { vh = d }
            let packed = (vw as u64) << 32 | vh as u64;
            sh.video_size.store(packed, Ordering::Relaxed);
            w.video_size = (vw > 0 && vh > 0).then_some((vw, vh));
            if old != packed && w.video_size.is_some() {
                *redraw = true;
            }
        }
        Prop::TrackList => {
            let tracks: Arc<[Track]> = Track::list_from(&v).into();
            if tracks[..] != w.tracks[..] {
                w.tracks = tracks.clone();
                events.push(Event::TracksChanged(tracks));
            }
        }
        Prop::Aid => w.aid = track_id(&v),
        Prop::Sid => w.sid = track_id(&v),
        Prop::Chapter => {
            w.chapter = match v {
                Value::Int(i) if i >= 0 => Some(i),
                _ => None,
            }
        }
        Prop::ChapterList => w.chapters = Chapter::list_from(&v).into(),
        Prop::ContainerFps => w.fps = num(&v).unwrap_or(0.0),
        Prop::VoDrops => w.vo_drops = num(&v).unwrap_or(0.0) as i64,
        Prop::DecoderDrops => w.decoder_drops = num(&v).unwrap_or(0.0) as i64,
        Prop::Path => {
            if let Some(p) = text(v) {
                w.path = Some(p);
            }
        }
        Prop::MediaTitle => w.media_title = text(v),
    }
}

// -- render thread ---------------------------------------------------------------------------

/// Sets the padding byte of each `bgr0` pixel to 255 (Rune's BGRA path honours alpha).
fn make_opaque(buf: &mut [u8]) {
    // SAFETY: u32 has no invalid bit patterns; align_to_mut handles any misalignment.
    let (head, mid, tail) = unsafe { buf.align_to_mut::<u32>() };
    if head.is_empty() && tail.is_empty() {
        for px in mid {
            *px |= 0xFF00_0000; // little-endian B,G,R,X: X is the top byte
        }
    } else {
        // Not 4-byte aligned (heap buffers are): keep the pixel phase from the slice start.
        for a in buf.iter_mut().skip(3).step_by(4) {
            *a = 255;
        }
    }
}

/// The render path `ANIME_MPV_RENDER` asks for: `sw` or `gpu` forces one; anything else (or
/// nothing) tries the GPU and falls back to software.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Mode {
    Auto,
    Sw,
    Gpu,
}

impl Mode {
    fn parse(v: Option<&str>) -> Mode {
        match v.map(str::trim) {
            Some(m) if m.eq_ignore_ascii_case("sw") => Mode::Sw,
            Some(m) if m.eq_ignore_ascii_case("gpu") => Mode::Gpu,
            _ => Mode::Auto,
        }
    }
}

/// mpv options for its GPU renderer only (they'd mean nothing to `sw`): sharp, low-ringing
/// upscaling (anime is mostly upscaled to the screen), linear-light downscaling, and dithering
/// to the 8-bit target. Light work at 4K for the GPU Rune draws with. `Options::extra` wins.
const GPU_OPTIONS: &[(&str, &str)] = &[
    ("scale", "ewa_lanczossharp"),
    ("cscale", "spline36"),
    ("dscale", "mitchell"),
    ("sigmoid-upscaling", "yes"),
    ("correct-downscaling", "yes"),
    ("linear-downscaling", "yes"),
    ("dither-depth", "auto"),
];

/// One rendered frame, for the stats.
struct Drawn {
    render_ms: f64,
    copy_ms: f64,
    pushed: bool,
}

/// mpv's render context and, on the GPU path, the GL context and textures it draws into. Made,
/// used and dropped on the render thread: GL wants every call on the thread its context is
/// current on, mpv's render context included.
struct Renderer {
    sh: Arc<Shared>,
    /// Null only after a fallback that couldn't make the software context either.
    ctx: ffi::Ctx,
    mode: Mode,
    gpu: Option<gpu::Gpu>,
    /// The keys of `Options::extra`, left as the app set them.
    extra: Vec<String>,
    /// The forced GPU path's last error, logged once until another comes.
    last_error: Option<String>,
    /// `ANIME_MPV_GPU_FAIL_AT=<frame>`: the GPU path fails from that frame on (to test the
    /// fallback).
    fail_at: Option<u64>,
    /// A shared frame went to a surface: from then on the surface's import error is ours.
    pushed_shared: bool,
    sw_format: CString,
    fix_alpha: bool,
}

impl Renderer {
    fn new(sh: Arc<Shared>, extra: Vec<String>) -> Result<Renderer> {
        let mode = Mode::parse(std::env::var("ANIME_MPV_RENDER").ok().as_deref());
        let format = std::env::var("ANIME_MPV_SW_FORMAT").unwrap_or_else(|_| "bgr0".into());
        let mut r = Renderer {
            sh,
            ctx: std::ptr::null_mut(),
            mode,
            gpu: None,
            extra,
            last_error: None,
            fail_at: std::env::var("ANIME_MPV_GPU_FAIL_AT").ok().and_then(|v| v.parse().ok()),
            pushed_shared: false,
            fix_alpha: format != "bgra",
            sw_format: CString::new(format).map_err(|_| Error("NUL in ANIME_MPV_SW_FORMAT".into()))?,
        };
        if mode != Mode::Sw {
            match r.start_gpu() {
                Ok(()) => return Ok(r),
                Err(e) if mode == Mode::Gpu => {
                    eprintln!("[anime-mpv] GPU RENDER PATH FAILED (ANIME_MPV_RENDER=gpu, no fallback): {e}");
                    return Err(Error(format!("GPU render path: {e}")));
                }
                Err(e) => eprintln!("[anime-mpv] GPU render path unavailable, rendering in software: {e}"),
            }
        }
        r.start_sw()?;
        Ok(r)
    }

    fn start_gpu(&mut self) -> std::result::Result<(), String> {
        let t0 = Instant::now();
        let g = gpu::Gpu::new(gpu::rune_adapter())?;
        let opengl = CString::new("opengl").unwrap();
        let mut init = ffi::OpenGlInitParams { get_proc_address: Some(gpu::get_proc_address), get_proc_address_ctx: std::ptr::null_mut() };
        let mut params = [
            ffi::RenderParam { kind: ffi::RP_API_TYPE, data: opengl.as_ptr() as *mut c_void },
            ffi::RenderParam { kind: ffi::RP_OPENGL_INIT_PARAMS, data: &mut init as *mut _ as *mut c_void },
            ffi::RenderParam { kind: ffi::RP_INVALID, data: std::ptr::null_mut() },
        ];
        // `g`'s GL context is current: mpv initialises its renderer on it. On failure `g` drops
        // with nothing of mpv's on it.
        self.create(&mut params).map_err(|e| format!("{e} (opengl)"))?;
        for (k, v) in GPU_OPTIONS.iter().filter(|(k, _)| !self.extra.iter().any(|e| e == k)) {
            let (Ok(kc), Ok(vc)) = (CString::new(*k), CString::new(*v)) else { continue };
            // SAFETY: live handle; after mpv_initialize this sets the property, synchronously.
            let r = unsafe { (self.sh.api.set_option_string)(self.sh.handle.0, kc.as_ptr(), vc.as_ptr()) };
            if r < 0 {
                debug!("gpu option {k}={v}: {}", self.sh.api.err(r));
            }
        }
        debug!("GPU render path on {} in {:?}", g.renderer(), t0.elapsed());
        self.gpu = Some(g);
        Ok(())
    }

    fn start_sw(&mut self) -> Result<()> {
        let sw = CString::new("sw").unwrap();
        let mut params = [
            ffi::RenderParam { kind: ffi::RP_API_TYPE, data: sw.as_ptr() as *mut c_void },
            ffi::RenderParam { kind: ffi::RP_INVALID, data: std::ptr::null_mut() },
        ];
        self.create(&mut params).map_err(|e| Error(format!("{e} (sw)")))
    }

    /// `mpv_render_context_create` with `params`, then the update callback.
    fn create(&mut self, params: &mut [ffi::RenderParam]) -> Result<()> {
        let mut ctx: ffi::Ctx = std::ptr::null_mut();
        // SAFETY: live handle; `params` is INVALID-terminated and lives for the call.
        let r = unsafe { (self.sh.api.rc_create)(&mut ctx, self.sh.handle.0, params.as_mut_ptr()) };
        if r < 0 {
            return Err(Error(format!("mpv_render_context_create: {}", self.sh.api.err(r))));
        }
        // SAFETY: `Shared` outlives the context: it is freed (callback unset first) by this
        // `Renderer`, which holds an `Arc` to it.
        unsafe { (self.sh.api.rc_set_update_callback)(ctx, Some(on_render_update), Arc::as_ptr(&self.sh) as *mut c_void) };
        self.ctx = ctx;
        Ok(())
    }

    fn free_ctx(&mut self) {
        if self.ctx.is_null() {
            return;
        }
        // SAFETY: this thread's context, GL (if any) still current; the callback is unset before
        // the context is freed, and the context is freed before the core, as libmpv requires.
        unsafe {
            (self.sh.api.rc_set_update_callback)(self.ctx, None, std::ptr::null_mut());
            (self.sh.api.rc_free)(self.ctx);
        }
        self.ctx = std::ptr::null_mut();
    }

    /// The GPU path failed while running: software from now on. Freeing the GL render context
    /// makes mpv drop its VO (video stops); with the software context made, selecting the video
    /// track again brings the VO back on it, where playback is.
    fn fall_back(&mut self, why: &str) {
        eprintln!("[anime-mpv] GPU render path failed, switching to software: {why}");
        self.free_ctx();
        self.gpu = None;
        if let Err(e) = self.start_sw() {
            eprintln!("[anime-mpv] software render context after the GPU path: {e}");
            return;
        }
        for v in ["no", "auto"] {
            let _ = self.sh.command(&["set", "vid", v]);
        }
    }

    fn render_sw(&mut self, w: u32, h: u32, epoch: u64, id: u64) -> Option<Drawn> {
        let t0 = Instant::now();
        let stride = w as usize * 4;
        let mut buf = vec![0u8; stride * h as usize];
        let mut size = [w as c_int, h as c_int];
        let mut stride_v: usize = stride;
        let mut params = [
            ffi::RenderParam { kind: ffi::RP_SW_SIZE, data: size.as_mut_ptr() as *mut c_void },
            ffi::RenderParam { kind: ffi::RP_SW_FORMAT, data: self.sw_format.as_ptr() as *mut c_void },
            ffi::RenderParam { kind: ffi::RP_SW_STRIDE, data: &mut stride_v as *mut usize as *mut c_void },
            ffi::RenderParam { kind: ffi::RP_SW_POINTER, data: buf.as_mut_ptr() as *mut c_void },
            ffi::RenderParam { kind: ffi::RP_INVALID, data: std::ptr::null_mut() },
        ];
        // SAFETY: `buf` holds stride*h bytes; the params live for the call; this thread owns
        // the render context.
        let r = unsafe { (self.sh.api.rc_render)(self.ctx, params.as_mut_ptr()) };
        if r < 0 {
            debug!("render {w}x{h}: {}", self.sh.api.err(r));
            return None;
        }
        let render_ms = t0.elapsed().as_secs_f64() * 1000.0;
        let t1 = Instant::now();
        if self.fix_alpha {
            make_opaque(&mut buf);
        }
        let sh = &self.sh;
        let surface = sh.surface.lock().unwrap().clone().filter(|_| sh.epoch.load(Ordering::SeqCst) == epoch);
        let pushed = match surface {
            Some(s) => s
                .push_bytes(ByteFrame { width: w, height: h, format: Format::Bgra, color: ColorInfo::default(), planes: [buf, Vec::new()] }, id)
                .map_err(|e| debug!("push_bytes: {e}"))
                .is_ok(),
            None => true,
        };
        // SAFETY: as above; tells mpv's frame timing the frame was handed on.
        unsafe { (sh.api.rc_report_swap)(self.ctx) };
        Some(Drawn { render_ms, copy_ms: t1.elapsed().as_secs_f64() * 1000.0, pushed })
    }

    fn render_gpu(&mut self, w: u32, h: u32, epoch: u64, id: u64) -> Option<Drawn> {
        match self.try_gpu(w, h, epoch, id) {
            Ok(drawn) => {
                self.last_error = None;
                drawn
            }
            Err(e) if self.mode == Mode::Gpu => {
                if self.last_error.as_deref() != Some(e.as_str()) {
                    eprintln!("[anime-mpv] GPU RENDER FAILED (ANIME_MPV_RENDER=gpu, no fallback): {e}");
                    self.last_error = Some(e);
                }
                None
            }
            Err(e) => {
                self.fall_back(&e);
                None
            }
        }
    }

    fn try_gpu(&mut self, w: u32, h: u32, epoch: u64, id: u64) -> std::result::Result<Option<Drawn>, String> {
        let sh = &self.sh;
        let Some(g) = self.gpu.as_mut() else { return Ok(None) };
        if let Some(luid) = gpu::rune_adapter()
            && luid != g.luid()
        {
            return Err(format!("Rune draws on another GPU ({luid:x?}) than GL ({:x?})", g.luid()));
        }
        if self.fail_at.is_some_and(|n| id >= n) {
            return Err("simulated failure (ANIME_MPV_GPU_FAIL_AT)".into());
        }
        let t0 = Instant::now();
        let surface = sh.surface.lock().unwrap().clone();
        // Rune couldn't open or copy a shared frame (no D3D12 backend, another GPU): the video
        // would stay black. It clears the error on the next frame it imports.
        if self.pushed_shared
            && let Some(e) = surface.as_ref().and_then(NativeSurface::last_error)
        {
            return Err(format!("Rune can't read the shared frames: {e}"));
        }
        // The last frame Rune drew, which tells a frame it skipped from one it may still read.
        let drawn = surface.as_ref().and_then(NativeSurface::timing).map(|t| t.frame_id);
        let target = g.begin(w, h, drawn)?;
        let mut fbo = ffi::OpenGlFbo { fbo: target.fbo, w: w as c_int, h: h as c_int, internal_format: gpu::GL_RGBA8 };
        // GL's row 0 is the texture's first row, which D3D (and Rune) take as the top.
        let mut flip: c_int = 0;
        let mut params = [
            ffi::RenderParam { kind: ffi::RP_OPENGL_FBO, data: &mut fbo as *mut _ as *mut c_void },
            ffi::RenderParam { kind: ffi::RP_FLIP_Y, data: &mut flip as *mut c_int as *mut c_void },
            ffi::RenderParam { kind: ffi::RP_INVALID, data: std::ptr::null_mut() },
        ];
        // SAFETY: the FBO is the locked slot's, `w`×`h`, on the GL context current here; the
        // params live for the call; this thread owns the render context.
        let r = unsafe { (sh.api.rc_render)(self.ctx, params.as_mut_ptr()) };
        let render_ms = t0.elapsed().as_secs_f64() * 1000.0;
        let t1 = Instant::now();
        g.finish(&target)?;
        if r < 0 {
            debug!("render {w}x{h}: {}", sh.api.err(r));
            return Ok(None);
        }
        let surface = sh.surface.lock().unwrap().clone().filter(|_| sh.epoch.load(Ordering::SeqCst) == epoch);
        let pushed = match surface {
            Some(s) => g.push(&target, id, &s).map_err(|e| debug!("push_shared: {e}")).is_ok(),
            None => true,
        };
        self.pushed_shared |= pushed;
        // SAFETY: as above; tells mpv's frame timing the frame was handed on.
        unsafe { (sh.api.rc_report_swap)(self.ctx) };
        Ok(Some(Drawn { render_ms, copy_ms: t1.elapsed().as_secs_f64() * 1000.0, pushed }))
    }
}

impl Drop for Renderer {
    fn drop(&mut self) {
        // mpv's context first, while the GL context it was made on is still current; `gpu`
        // drops after (fields drop after this body).
        self.free_ctx();
    }
}

fn render_loop(mut r: Renderer) {
    let sh = r.sh.clone();
    let mut frame_id = 0u64;
    let (mut avg, mut copy_avg) = (0.0f64, 0.0f64);
    let mut last_size = (0u32, 0u32);
    loop {
        let (update, redraw) = {
            let mut s = sh.signal.lock().unwrap();
            while !(s.stop || s.update || s.redraw) {
                s = sh.signal_cv.wait(s).unwrap();
            }
            if s.stop {
                break;
            }
            (std::mem::take(&mut s.update), std::mem::take(&mut s.redraw))
        };
        if r.ctx.is_null() {
            continue;
        }
        let mut draw = redraw;
        let mut new_frame = false;
        if update {
            // SAFETY: the render context is used only on this thread.
            let flags = unsafe { (sh.api.rc_update)(r.ctx) };
            new_frame = flags & ffi::RENDER_UPDATE_FRAME != 0;
            draw |= new_frame;
        }
        if !draw {
            continue;
        }
        let packed = sh.video_size.load(Ordering::Relaxed);
        let (mut vw, mut vh) = ((packed >> 32) as u32, packed as u32);
        if vw == 0 || vh == 0 {
            if !new_frame {
                // A redraw with nothing to show yet; the size arrives through the event thread,
                // which then asks for one.
                continue;
            }
            // A new file's first frame. mpv publishes `dwidth`/`dheight` only after the VO has
            // shown it, and the VO waits up to 200 ms for this thread to render it: skipping
            // here stalled every load by that long. Render it at the last file's size (1080p
            // for the first file); mpv letterboxes inside the buffer, and the real size, once
            // it arrives, asks for a redraw at the right shape.
            (vw, vh) = if last_size.0 > 0 { last_size } else { (1920, 1080) };
        } else {
            last_size = (vw, vh);
        }
        let gpu = r.gpu.is_some();
        let mut size = *sh.render_size.lock().unwrap();
        if gpu {
            size = size.upscaled();
        }
        let (w, h) = size.target(vw, vh);
        let epoch = sh.epoch.load(Ordering::SeqCst);
        let drawn = if gpu { r.render_gpu(w, h, epoch, frame_id + 1) } else { r.render_sw(w, h, epoch, frame_id + 1) };
        let Some(d) = drawn else {
            if gpu && r.gpu.is_none() {
                // Fell back to software mid-frame: draw this frame again there.
                sh.request_redraw();
            }
            continue;
        };
        frame_id += 1;
        let ease = |a: f64, x: f64| if frame_id == 1 { x } else { a * 0.95 + x * 0.05 };
        avg = ease(avg, d.render_ms);
        copy_avg = ease(copy_avg, d.copy_ms);
        let mut stats = sh.stats.lock().unwrap();
        stats.frames = frame_id;
        stats.render_ms_last = d.render_ms;
        stats.render_ms_avg = avg;
        stats.copy_ms_avg = copy_avg;
        stats.render_size = (w, h);
        stats.gpu = r.gpu.is_some();
        if !d.pushed {
            stats.push_errors += 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loadfile_index_from_the_version() {
        for (v, new) in [
            ("mpv 0.37.0", false),
            ("mpv 0.35.1+dfsg-1", false),
            ("mpv v0.38.0", true),
            ("mpv v0.39.0-dirty", true),
            ("mpv 1.0.0", true),
            ("mpv git-2024-05-01-abcdef", true),
            ("", true),
        ] {
            assert_eq!(loadfile_takes_index(v), new, "{v:?}");
        }
    }

    #[test]
    fn a_huge_claimed_size_is_capped() {
        let (w, h) = RenderSize::Native.target(16384, 16384);
        assert!(w as f64 * h as f64 <= MAX_FRAME_PIXELS && w == h && w % 2 == 0, "{w}x{h}");
        let (w, h) = RenderSize::Fit { width: 0, height: 0 }.target(16384, 4096);
        assert!(w as f64 * h as f64 <= MAX_FRAME_PIXELS && w == 4 * h, "{w}x{h}");
        assert_eq!(RenderSize::Native.target(3840, 2160), (3840, 2160), "4K itself stays");
    }

    #[test]
    fn render_size_targets() {
        assert_eq!(RenderSize::Native.target(1920, 1080), (1920, 1080));
        assert_eq!(RenderSize::Fit { width: 3840, height: 2160 }.target(1920, 1080), (1920, 1080));
        assert_eq!(RenderSize::Fit { width: 1280, height: 1000 }.target(1920, 1080), (1280, 720));
        assert_eq!(RenderSize::FitUpscale { width: 2560, height: 1440 }.target(1920, 1080), (2560, 1440));
        assert_eq!(RenderSize::FitUpscale { width: 8000, height: 8000 }.target(1920, 1080), (3840, 2160));
        assert_eq!(RenderSize::Fit { width: 0, height: 0 }.target(1920, 1080), (1920, 1080));
    }

    #[test]
    fn render_mode_from_env_value() {
        assert_eq!(Mode::parse(None), Mode::Auto);
        assert_eq!(Mode::parse(Some("sw")), Mode::Sw);
        assert_eq!(Mode::parse(Some(" GPU ")), Mode::Gpu);
        assert_eq!(Mode::parse(Some("auto")), Mode::Auto);
        assert_eq!(Mode::parse(Some("")), Mode::Auto);
    }

    #[test]
    fn gpu_path_fits_with_upscale() {
        assert_eq!(RenderSize::Fit { width: 3840, height: 2160 }.upscaled().target(1920, 1080), (3840, 2160));
        assert_eq!(RenderSize::Fit { width: 1280, height: 1000 }.upscaled().target(1920, 1080), (1280, 720));
        assert_eq!(RenderSize::Native.upscaled(), RenderSize::Native);
    }

    #[test]
    fn opaque_sets_alpha() {
        let mut b = vec![1u8, 2, 3, 0, 4, 5, 6, 7];
        make_opaque(&mut b);
        assert_eq!(b, [1, 2, 3, 255, 4, 5, 6, 255]);
    }
}
