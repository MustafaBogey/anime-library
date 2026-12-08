//! The player's UI side: the one `anime_mpv::Player`, the state the player screen draws, and
//! every action a key, a click or a timer takes on it.
//!
//! Threads. The mpv core is created once, on a thread of its own at launch (loading the 115 MB
//! libmpv takes a moment), and handed to the UI over a channel; its waker then wakes `poll`
//! whenever the snapshot or the event queue changes. `poll` reads the snapshot (a mutex and an
//! `Arc` clone), drains the events and forwards them to the store worker, which owns the
//! `PlaybackSession` (see `data.rs`). Nothing here blocks: every mpv call is an async command
//! and every library write is a message.
//!
//! Gating. Every `load_with` returns a load serial and every mpv event carries the serial of the
//! load it belongs to. After each load the UI ignores mpv's clock, end and errors until
//! `FileLoaded` arrives for that very load (a replay of the same file, or an earlier file's late
//! error, carries an older serial), and the session itself is gated until the first fresh
//! position, so the previous episode's position can never be saved on the next one.
//!
//! Starting fast. A press that knows its file (an open title's row, a Continue card) hands it to
//! mpv on that very press (`Early`), while the store starts the session in parallel; the store's
//! `PlayLoad` then adopts that load when it names the same file and resume point, or loads again.
//! mpv's clock is ignored until the `PlayLoad` arrives, so nothing is saved before the session
//! exists. Adopting tells the store (`PlayAdopted`): mpv may have played on well past the resume
//! point while the store was busy, and the session must take that file's next position as fresh
//! instead of as a stale one. The episode's still holds the frame until the first real frame is on the surface and
//! the flight in has (nearly) landed, then dissolves into the video; the eclipse ring shows only
//! when a picture takes longer than `LOADING_GRACE`. Measured with a release build (an HEVC
//! 10-bit 1080p file resumed mid-file): press → first frame 375–450 ms before, ~100–180 ms after
//! (most of the old wait was the mpv render thread skipping a new file's first frame).
//!
//! Warming. Resting the pointer (or keyboard focus) on a play target for `WARM_AFTER` preloads
//! its file in mpv: paused at the resume point, its first frame drawn once onto the (unseen)
//! surface, no audio, no session and no progress. Only one file is warm at a time; it is stopped
//! `WARM_KEEP` after the intent ends, and never while the player screen is open. A press on the
//! warm target unpauses it and adopts it exactly as the early load above (`PlayAdopted`), so the
//! video is on screen on the press's own frame. A press before it is ready adopts the load in
//! flight the same way. The session contract is untouched: a preload is only ever an `Early`.
//!
//! The chrome's motion. The bar sinks below the bottom edge on an ease-in (`sink`), its glass
//! and controls fading in the last third and its controls blurring as they go, while the header
//! lifts away in step; both spring back with a touch of overshoot. They ride `Live` values, so
//! the view never re-runs for a frame of it, and a reveal mid-sink merges from where the bar is.
//! `ChromeMotion` models the same travel so the subtitles' lift follows the bar down and up.

use crate::app::{self, App, Screen};
use crate::data::{PlayLoad, Req};
use anime_core::skip_times::{OnlineSkip, SkipWindow};
use anime_mpv::{EndReason, Event, Options, Player, RenderSize, Snapshot, Start, TrackKind};
use rune::{Anim, AnimExt, Blend, Curve, Easing, Live, NativeSurface, Spring, Tx, Waker};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};

/// The control bar and cursor hide after this long without real pointer movement.
pub const HIDE_AFTER: Duration = Duration::from_secs(2);
/// The up-next card appears this many seconds before the end.
pub const UP_NEXT_LEAD: f64 = 20.0;
/// A file that ends before the card showed (a seek into the credits) still counts down this long.
pub const EOF_COUNTDOWN: f64 = 6.0;
/// The episode-info overlay's time on screen after a file loads.
const INFO_FOR: Duration = Duration::from_millis(5200);
/// The loading ring only shows when the first picture takes longer than this.
pub const LOADING_GRACE: Duration = Duration::from_millis(300);
/// The still holds at least this long before it dissolves into the video: just enough for the
/// flight to be under way, not to land (the first frame shows as soon as it arrives).
const STILL_HOLD: Duration = Duration::from_millis(90);
/// The still's slow push-in while it waits for the first frame.
pub const PUSH_IN: f32 = 1.04;
/// How long the pointer or keyboard focus rests on a play target before its file is preloaded.
pub const WARM_AFTER: Duration = Duration::from_millis(150);
/// How long a preload outlives the intent that started it.
const WARM_KEEP: Duration = Duration::from_millis(1500);
const NOTE_FOR: Duration = Duration::from_millis(1500);
/// How long a run of skips stays on screen after its last press; a press within it adds to the run.
const BURST_FOR: Duration = Duration::from_millis(850);

/// A run of skips the same way (the ±10 buttons, the arrow keys, J and L): the bubble on that side
/// of the video counts them up, +10, +20, +30, so each press says how far it went.
#[derive(Clone, Copy, Debug)]
pub struct Burst {
    /// The run's total, in ms (negative: back).
    pub ms: i64,
    pub at: Instant,
    /// The run's id: a new run (or the other way) is a new bubble.
    pub id: u64,
}
/// How long the title card takes to shrink into the compact header.
pub const DOCK_FOR: Duration = Duration::from_millis(900);
/// The top chrome stays up this long after the card docks, so the handoff lands somewhere
/// visible, then hides with the rest of the chrome.
const HEADER_HOLD: Duration = Duration::from_millis(2600);
/// The scale the title card shrinks to as it docks into the header: its 32 pt title lands at
/// the header's 12.5 pt episode line.
pub const DOCK_SCALE: f32 = 12.5 / 32.0;
/// Where the title card rests, from the window's left.
pub const CARD_X: f32 = 56.0;
/// Where the card's title line starts below the card's top (kicker, gap, label, gap), unscaled,
/// until its first layout says.
const CARD_TITLE_Y: f32 = 62.0;

/// The title card's handoff, driven by live values (they spring in the runtime, frame by
/// frame, without re-running the view): scale about its top-left, the glide, and its fade.
#[derive(Clone)]
pub struct Dock {
    pub scale: Live<f32>,
    pub offset: Live<[f32; 2]>,
    pub fade: Live<f32>,
}

impl Dock {
    fn new() -> Dock {
        Dock { scale: Live::new(1.0), offset: Live::new([0.0, 0.0]), fade: Live::new(1.0) }
    }
    /// A new card: at rest, full size, no spring from the last one.
    fn reset(&self) {
        self.scale.snap(1.0);
        self.offset.snap([0.0, 0.0]);
        self.fade.snap(1.0);
    }
}

/// The card's top: below the top chrome when it shows.
pub fn card_y(top_visible: bool) -> f32 {
    if top_visible { 104.0 } else { 64.0 }
}
/// mpv's default `sub-margin-y` (in 720p-scaled units of the video frame): where a bottom
/// subtitle sits before any lift.
const SUB_MARGIN: f32 = 22.0;
/// Where the header title sits before its first layout (Back button's right edge, roughly).
const MARGIN_X_GUESS: f32 = 180.0;
/// The control bar's top, in points from the window's bottom (24 margin + the bar), plus air.
const BAR_CLEARANCE: f32 = 24.0 + 100.0 + 14.0;

// ----------------------------------------------------------------------------- chrome motion --

/// How far the bar sinks: its own height, its margin and its shadow, so nothing of it shows.
pub const BAR_SINK: f32 = 100.0 + 24.0 + 30.0;
/// How far the header lifts: its 24 pt margin, its height and a little more.
pub const TOP_LIFT: f32 = 24.0 + 48.0 + 18.0;
/// The sink's length, and its ease-in (slow to leave, then gone).
pub const SINK_S: f32 = 0.65;
pub const SINK_EASE: Easing = Easing::cubic(0.52, 0.0, 0.78, 0.18);
/// The reveal: a quick spring with a touch of overshoot.
pub const REVEAL: Spring = Spring::new(0.28, 0.16);
const REVEAL_S: f32 = 0.28;
/// The blur the controls gather as they leave (points of Gaussian sigma).
pub const SINK_BLUR: f32 = 7.0;

/// The travel of hidden chrome: a tween that merges from wherever a reveal left it.
pub fn sink() -> Anim {
    Curve::tween(SINK_S, SINK_EASE).blend(Blend::Merge)
}
/// The glass and contents fade in the sink's last third.
pub fn sink_fade() -> Anim {
    Curve::tween(SINK_S * 0.36, Easing::EASE_IN).blend(Blend::Merge).delay(SINK_S * 0.64)
}
pub fn sink_blur() -> Anim {
    Curve::tween(SINK_S, Easing::EASE_IN).blend(Blend::Merge)
}
pub fn reveal_fade() -> Anim {
    Spring::new(0.2, 0.0).into()
}

/// The chrome's live values (bound in `screens::player`), and a model of the bar's travel for
/// the subtitle lift. Set only through `ChromeMotion::aim`.
#[derive(Clone)]
pub struct ChromeMotion {
    pub bar: Live<[f32; 2]>,
    pub top: Live<[f32; 2]>,
    pub bar_fade: Live<f32>,
    pub top_fade: Live<f32>,
    pub blur: Live<f32>,
    pub bar_shown: bool,
    pub top_shown: bool,
    /// The bar's offset when its last move began, where it is going, and since when.
    from: f32,
    to: f32,
    at: Instant,
}

impl ChromeMotion {
    fn new() -> ChromeMotion {
        ChromeMotion {
            bar: Live::new([0.0, 0.0]),
            top: Live::new([0.0, 0.0]),
            bar_fade: Live::new(1.0),
            top_fade: Live::new(1.0),
            blur: Live::new(0.0),
            bar_shown: true,
            top_shown: true,
            from: 0.0,
            to: 0.0,
            at: Instant::now(),
        }
    }

    /// The bar's modelled offset now (0 shown, `BAR_SINK` gone).
    pub fn bar_y(&self, now: Instant) -> f32 {
        let t = now.saturating_duration_since(self.at).as_secs_f32();
        let k = if self.to > self.from {
            SINK_EASE.eval((t / SINK_S).clamp(0.0, 1.0))
        } else {
            // the reveal spring, near enough (its overshoot is a few points)
            let x = (t / REVEAL_S).clamp(0.0, 1.0);
            1.0 - (1.0 - x).powi(3)
        };
        self.from + (self.to - self.from) * k
    }

    /// The bar is still on its way.
    pub fn moving(&self, now: Instant) -> bool {
        let t = now.saturating_duration_since(self.at).as_secs_f32();
        self.from != self.to && t < if self.to > self.from { SINK_S } else { REVEAL_S } + 0.05
    }

    /// Points the chrome at what the screen shows: the bar and the header each hide or show.
    /// The view binds each value with the animation for its current direction.
    fn aim(&mut self, bar: bool, top: bool) -> bool {
        let mut moved = false;
        if bar != self.bar_shown {
            let now = Instant::now();
            self.from = self.bar_y(now);
            self.to = if bar { 0.0 } else { BAR_SINK };
            self.at = now;
            self.bar_shown = bar;
            self.bar.set([0.0, self.to]);
            self.bar_fade.set(if bar { 1.0 } else { 0.0 });
            self.blur.set(if bar { 0.0 } else { SINK_BLUR });
            moved = true;
        }
        if top != self.top_shown {
            self.top_shown = top;
            self.top.set([0.0, if top { 0.0 } else { -TOP_LIFT }]);
            self.top_fade.set(if top { 1.0 } else { 0.0 });
            moved = true;
        }
        moved
    }
}

// ----------------------------------------------------------------------------------- engine --

/// The mpv core and the surface its frames go to.
pub struct Engine {
    pub surface: NativeSurface,
    pub player: Option<Arc<Player>>,
    rx: Option<Receiver<Result<Arc<Player>, String>>>,
    /// Why the engine couldn't start (no libmpv, or mpv refused).
    pub error: Option<String>,
    waker: Option<Waker>,
}

impl Engine {
    pub fn new() -> Engine {
        Engine { surface: NativeSurface::new(), player: None, rx: None, error: None, waker: None }
    }

    /// Starts creating the player off the UI thread.
    pub fn start(&mut self, waker: Waker) {
        self.surface.set_waker(waker.clone());
        self.waker = Some(waker.clone());
        let (tx, rx) = mpsc::channel();
        self.rx = Some(rx);
        let spawned = std::thread::Builder::new().name("animerune-mpv-init".into()).spawn(move || {
            let r = match dll() {
                Some(d) => {
                    // ANIMERUNE_MPV_LOG=<file>: mpv's verbose log, for diagnosing loads
                    let opts = Options { log_file: std::env::var_os("ANIMERUNE_MPV_LOG").map(PathBuf::from), ..Options::default() };
                    Player::with_options(&d, opts).map_err(|e| e.to_string())
                }
                None => Err(if cfg!(windows) {
                    format!("{} wasn't found next to AnimeRune.exe", anime_mpv::LIB_NAME)
                } else if cfg!(target_os = "macos") {
                    format!("the video engine ({}) wasn't found: install mpv (brew install mpv)", anime_mpv::LIB_NAME)
                } else {
                    format!("the video engine ({}) wasn't found: install mpv from your distribution", anime_mpv::LIB_NAME)
                }),
            };
            let _ = tx.send(r);
            waker();
        });
        if let Err(e) = spawned {
            self.error = Some(format!("couldn't start the video thread: {e}"));
        }
    }

    /// Takes the player once it is ready; true on the poll it arrives.
    fn receive(&mut self) -> bool {
        let Some(rx) = &self.rx else { return false };
        match rx.try_recv() {
            Ok(Ok(p)) => {
                if let Some(w) = &self.waker {
                    p.set_waker(w.clone());
                }
                p.attach(self.surface.clone());
                self.player = Some(p);
                self.rx = None;
                true
            }
            Ok(Err(e)) => {
                self.error = Some(e);
                self.rx = None;
                true
            }
            Err(mpsc::TryRecvError::Empty) => false,
            Err(mpsc::TryRecvError::Disconnected) => {
                self.rx = None;
                self.error.get_or_insert_with(|| "the video engine stopped while starting".into());
                true
            }
        }
    }
}

/// libmpv: `$ANIMERUNE_MPV`, next to the exe (or `bin\`), else the repo's copy in development:
/// found from `CARGO_MANIFEST_DIR` at run time under `cargo run`, or from the build path in debug
/// builds only, so a release exe carries no build path.
pub fn dll() -> Option<PathBuf> {
    anime_mpv::find_dll().or_else(|| {
        let mut dev = Vec::new();
        if let Some(dir) = std::env::var_os("CARGO_MANIFEST_DIR") {
            dev.push(PathBuf::from(dir).join("..").join("bin").join(anime_mpv::LIB_NAME));
        }
        #[cfg(debug_assertions)]
        dev.push(PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/../bin")).join(anime_mpv::LIB_NAME));
        dev.into_iter().find(|p| p.is_file())
    })
}

// ------------------------------------------------------------------------------------ state --

/// How the screen ended up with nothing playing.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum End {
    /// The playlist's last episode finished.
    Last,
    /// An episode finished after its up-next card was dismissed.
    Finished,
}

/// A load handed to mpv on the press, before the store's answer.
#[derive(Clone, Debug)]
struct Early {
    /// The file, normalised.
    path: String,
    resume_ms: i64,
    /// mpv's serial for the load.
    load: u64,
    /// mpv reported `FileLoaded` for it.
    loaded: bool,
}

/// A remembered track choice, re-applied to each next episode of the session.
#[derive(Clone, Debug)]
pub struct Pref {
    off: bool,
    lang: Option<String>,
    title: Option<String>,
}

pub struct Play {
    /// Bumped by every Play; the store's answers carry it.
    pub serial: u64,
    /// Where Esc / Back returns.
    pub from: Screen,
    /// A session was asked for and hasn't been closed.
    pub active: bool,
    /// The episode that was pressed: its picture stands in until the first load arrives.
    pub start_ep: i64,
    pub load: Option<PlayLoad>,
    /// The load waits for the engine to finish starting.
    queued: bool,
    /// A load started on the press, waiting for the store's `PlayLoad` to adopt it.
    early: Option<Early>,
    /// mpv's clock is ignored until `FileLoaded` arrives for this load serial; `Some(0)` while a
    /// switch is on its way from the store (or the engine is still starting).
    awaiting: Option<u64>,
    /// The load whose events count (the latest one handed to mpv for this session).
    mpv_load: u64,
    pub loading_since: Instant,
    pub snap: Arc<Snapshot>,
    pub snap_at: Instant,
    pub info_until: Option<Instant>,
    /// Re-keys the info overlay so it springs in again for each file.
    pub info_rev: u64,
    /// The title card is shrinking into the compact header (since then).
    pub docking: Option<Instant>,
    /// The top chrome shows until then, whatever the pointer does (the card's handoff).
    pub header_until: Option<Instant>,
    pub dock: Dock,
    /// The card's top while it docks (held, so the glide has one target).
    pub dock_y: f32,
    /// The compact header's episode title (its `on_layout`): where the card's title lands.
    pub head_rect: Option<[f32; 4]>,
    /// The card's own title line (its `on_layout`), at rest.
    pub card_title_rect: Option<[f32; 4]>,
    last_move: Instant,
    last_xy: Option<(f32, f32)>,
    pub shown: bool,
    pub over_bar: bool,
    pub menu: Option<TrackKind>,
    /// The seek bar under a drag, as a fraction.
    pub scrub: Option<f32>,
    /// A committed seek, held on the bar until playback gets there (no snap-back).
    pub pending_seek: Option<(f32, Instant)>,
    /// The pointer over the seek bar, as a fraction (the time bubble).
    pub hover: Option<f32>,
    pub vol_drag: bool,
    /// The volume the UI asked for (0–100), ahead of mpv's confirmation.
    pub volume: f64,
    vol_save_at: Option<Instant>,
    pub upnext_cancelled: bool,
    upnext_seen: bool,
    pub end: Option<End>,
    pub eof_auto_at: Option<Instant>,
    pub failed: Option<String>,
    /// The video element's size in physical pixels.
    pub px: (u32, u32),
    pub fullscreen: bool,
    prefs: [Option<Pref>; 2],
    prefs_pending: bool,
    wheel_acc: f32,
    pub note: Option<(String, Instant)>,
    pub note_rev: u64,
    pub burst: Option<Burst>,
    burst_n: u64,
    leave_now: bool,
    /// The window's scale (physical px per point), from the video element's layout.
    scale: f32,
    /// The `sub-margin-y` last sent to mpv.
    /// The `sub-pos` last sent to mpv (NaN: not yet this session).
    sub_pos: f32,
    /// Frames the render thread had pushed when this file was handed to mpv; the still stays
    /// until a newer one lands on the surface.
    frames_at_load: u64,
    first_frame: bool,
    still_was: bool,
    /// The press adopted a warm preload whose first frame was already on the surface: no still.
    pub warm: bool,
    /// The still's slow push-in (1 to `PUSH_IN` while it waits).
    pub push: Live<f32>,
    pushed: bool,
    pub chrome: ChromeMotion,
    /// AniSkip openings and endings this session heard about, by episode (newest last, a few kept).
    pub online_skips: Vec<(i64, OnlineSkip)>,
}

impl Play {
    pub fn new() -> Play {
        let now = Instant::now();
        Play {
            serial: 0,
            from: Screen::Home,
            active: false,
            start_ep: 0,
            load: None,
            queued: false,
            early: None,
            awaiting: None,
            mpv_load: 0,
            loading_since: now,
            snap: Arc::new(Snapshot::default()),
            snap_at: now,
            info_until: None,
            info_rev: 0,
            docking: None,
            header_until: None,
            dock: Dock::new(),
            dock_y: 64.0,
            head_rect: None,
            card_title_rect: None,
            last_move: now,
            last_xy: None,
            shown: true,
            over_bar: false,
            menu: None,
            scrub: None,
            pending_seek: None,
            hover: None,
            vol_drag: false,
            volume: 100.0,
            vol_save_at: None,
            upnext_cancelled: false,
            upnext_seen: false,
            end: None,
            eof_auto_at: None,
            failed: None,
            px: (0, 0),
            fullscreen: false,
            prefs: [None, None],
            prefs_pending: false,
            wheel_acc: 0.0,
            note: None,
            note_rev: 0,
            burst: None,
            burst_n: 0,
            leave_now: false,
            scale: 1.0,
            sub_pos: f32::NAN,
            frames_at_load: 0,
            first_frame: false,
            still_was: true,
            warm: false,
            push: Live::new(1.0),
            pushed: false,
            chrome: ChromeMotion::new(),
            online_skips: Vec::new(),
        }
    }

    /// The file has loaded and mpv's clock belongs to it.
    pub fn ready(&self) -> bool {
        self.load.is_some() && self.awaiting.is_none() && !self.snap.loading && self.failed.is_none()
    }

    /// The episode's picture covers the frame: from the press until the new file's first
    /// frame is on the surface (and the flight in has nearly landed).
    pub fn still_showing(&self) -> bool {
        self.failed.is_none()
            && self.end.is_none()
            && !self.warm
            && (self.loading() || !self.first_frame || self.loading_since.elapsed() < STILL_HOLD)
    }

    /// Still waiting for a picture (the eclipse ring's condition, after `LOADING_GRACE`).
    pub fn waiting_for_picture(&self) -> bool {
        self.failed.is_none() && self.end.is_none() && !self.warm && (self.loading() || !self.first_frame)
    }

    pub fn loading(&self) -> bool {
        self.failed.is_none() && self.end.is_none() && (self.load.is_none() || self.awaiting.is_some() || self.snap.loading)
    }

    /// The opening, while the playhead is in it (its last two seconds aside): (start, end).
    pub fn intro_now(&self) -> Option<(f64, f64)> {
        if !self.ready() || self.end.is_some() || self.failed.is_some() || self.awaiting.is_some() {
            return None;
        }
        let (a, b) = self.intro_window()?;
        let t = self.time();
        (t >= a && t < b - 2.0).then_some((a, b))
    }

    /// The ending song, while the playhead is in it (its last two seconds aside), whatever
    /// follows it: "Skip ending" shows then (in the up-next card's corner, or in the card when
    /// it's up and something plays before the next episode).
    pub fn ending_now(&self) -> Option<Ending> {
        if !self.ready() || self.end.is_some() || self.failed.is_some() || self.awaiting.is_some() {
            return None;
        }
        let e = self.ending(self.snap.duration)?;
        let t = self.time();
        (t >= e.start && t < e.end - 2.0).then_some(e)
    }

    /// What AniSkip said about the playing episode, once it answered.
    fn online(&self) -> Option<&OnlineSkip> {
        let episode = self.load.as_ref()?.entry.episode_id;
        self.online_skips.iter().rev().find(|(e, _)| *e == episode).map(|(_, o)| o)
    }

    /// The opening of the playing file: its chapters', else AniSkip's when it fits the file.
    pub fn intro_window(&self) -> Option<(f64, f64)> {
        let duration = self.snap.duration;
        intro_window(&self.snap.chapters, duration).or_else(|| {
            let i = self.online()?.op?;
            anime_core::skip_times::opening_fits(&i, duration).then_some((i.start, i.end))
        })
    }

    /// The ending song of the playing file (`duration` seconds long): its chapters', else
    /// AniSkip's when it fits the file.
    pub fn ending(&self, duration: f64) -> Option<Ending> {
        ending(&self.snap.chapters, duration, self.online().and_then(|o| o.ed.as_ref()))
    }

    /// The playhead, moving on between snapshots while playing.
    pub fn time(&self) -> f64 {
        let s = &self.snap;
        let mut t = s.time;
        if self.ready() && !s.paused && !s.seeking && !s.eof {
            t += self.snap_at.elapsed().as_secs_f64().min(0.5);
        }
        if s.duration > 0.0 { t.min(s.duration) } else { t }
    }

    /// The position the bar shows: a drag, a seek on its way, or the playhead.
    pub fn shown_frac(&self) -> f32 {
        let d = self.snap.duration;
        self.scrub
            .or(self.pending_seek.map(|p| p.0))
            .unwrap_or(if d > 0.0 { (self.time() / d) as f32 } else { 0.0 })
            .clamp(0.0, 1.0)
    }

    /// (time, duration) to save with: zero until the file is the session's.
    fn clock(&self) -> (f64, f64) {
        if self.ready() || (self.awaiting.is_none() && self.load.is_some()) {
            (self.snap.time, self.snap.duration)
        } else {
            (0.0, 0.0)
        }
    }

    /// The up-next card's countdown, 0 → 1, while it shows.
    pub fn up_next(&self) -> Option<f32> {
        let l = self.load.as_ref()?;
        l.next.as_ref()?;
        if self.end.is_some() || self.failed.is_some() || self.awaiting.is_some() {
            return None;
        }
        if let Some(at) = self.eof_auto_at {
            let left = at.saturating_duration_since(Instant::now()).as_secs_f64();
            return Some((1.0 - left / EOF_COUNTDOWN).clamp(0.0, 1.0) as f32);
        }
        if self.upnext_cancelled {
            return None;
        }
        let d = self.snap.duration;
        if d < 120.0 {
            return None;
        }
        let lead = up_next_lead(self.ending(d), d);
        let left = d - self.time();
        (left <= lead).then(|| (1.0 - left / lead).clamp(0.0, 1.0) as f32)
    }

    /// Seconds until the up-next card plays the next episode.
    pub fn up_next_left(&self) -> f64 {
        match self.eof_auto_at {
            Some(at) => at.saturating_duration_since(Instant::now()).as_secs_f64(),
            None => (self.snap.duration - self.time()).max(0.0),
        }
    }
}

/// A chapter name without a numbered "Part 8 - " (or "Chapter 3: ") in front of it, so "Part 8 -
/// Ending Song" reads as "ending song". `t` is lowercase; a bare "Part 2" is left as it is.
fn without_part(t: &str) -> &str {
    for w in ["part", "chapter", "ch."] {
        let Some(rest) = t.strip_prefix(w) else { continue };
        let rest = rest.trim_start();
        let n = rest.find(|c: char| !c.is_alphanumeric()).unwrap_or(rest.len());
        if n == 0 || n > 3 {
            continue;
        }
        if let Some(name) = rest[n..].trim_start().strip_prefix(['-', '–', ':', '.']) {
            let name = name.trim_start();
            if !name.is_empty() {
                return name;
            }
        }
    }
    t
}

/// The opening song from the file's chapters, as (start, end) seconds. Only when it's certain:
/// a chapter named OP / Opening of a plausible length early in the episode; else one named Intro
/// of an opening's length (some releases call the cold open "Intro"); else, when no chapter has
/// a name, the single early chapter of a TV opening's 84–96 s. A file with an OP chapter that
/// doesn't fit gets nothing rather than a guess.
pub fn intro_window(chapters: &[anime_mpv::Chapter], duration: f64) -> Option<(f64, f64)> {
    if duration < 300.0 || chapters.len() < 2 {
        return None;
    }
    let spans: Vec<(String, f64, f64)> = chapters
        .iter()
        .enumerate()
        .map(|(i, c)| {
            let end = chapters.get(i + 1).map_or(duration, |n| n.time);
            (c.title.as_deref().unwrap_or("").trim().to_lowercase(), c.time, end)
        })
        .collect();
    let fits = |a: f64, b: f64, lo: f64, hi: f64| a < duration * 0.4 && (lo..=hi).contains(&(b - a));
    let is_op = |t: &str| {
        let t = without_part(t).trim_end_matches(|c: char| c.is_ascii_digit() || c == ' ' || c == '.');
        matches!(
            t,
            "op" | "opening" | "ncop" | "nc op" | "op song" | "opening song" | "opening theme" | "theme song" | "abertura" | "опенинг"
        )
    };
    if spans.iter().any(|(t, ..)| is_op(t)) {
        return spans.iter().find(|(t, a, b)| is_op(t) && fits(*a, *b, 20.0, 150.0)).map(|(_, a, b)| (*a, *b));
    }
    if let Some((_, a, b)) = spans.iter().find(|(t, a, b)| t == "intro" && fits(*a, *b, 70.0, 110.0)) {
        return Some((*a, *b));
    }
    let unnamed = |t: &str| {
        let t = t.strip_prefix("chapter").unwrap_or(t).trim();
        t.chars().all(|c| c.is_ascii_digit() || ":. ".contains(c))
    };
    if spans.iter().all(|(t, ..)| unnamed(t)) {
        let mut hits = spans.iter().filter(|(_, a, b)| fits(*a, *b, 84.0, 96.0));
        if let (Some((_, a, b)), None) = (hits.next(), hits.next()) {
            return Some((*a, *b));
        }
    }
    None
}

/// Where the ending song starts, from the file's chapters: one named ED / Ending / Credits /
/// Outro (or "ED: <song>", "Ending [<artist>]") starting in the episode's last 40 %; else a song
/// chapter named OP / Opening / Song of a song's length (60–150 s) in the last 40 % that only a
/// short preview (≤ 90 s) follows (an episode closing on its opening song, or a release that
/// labels the ending so); else, when no chapter has a name, the late chapter of a song's length
/// that only a short preview follows, the one nearest a TV ending's 90 s. The episode counts as
/// watched from there.
pub fn ending_start(chapters: &[anime_mpv::Chapter], duration: f64) -> Option<f64> {
    if duration < 300.0 {
        return None;
    }
    let is_ed = |t: &str| {
        let t = t.trim().to_lowercase();
        let t = without_part(&t);
        // "ED: Beautiful Song", "Ending [Artist]": the word, then punctuation before the song's
        // name ("Ed Builds a Raft", a chapter title, isn't one; "Ending <words>" is)
        for w in ["ending", "encerramento", "ed"] {
            if let Some(rest) = t.strip_prefix(w) {
                let next = rest.trim_start().chars().next();
                if next.is_some_and(|c| ":[(-–｢「\"".contains(c)) || (w != "ed" && rest.starts_with(' ') && !rest.trim().is_empty()) {
                    return true;
                }
            }
        }
        let t = t.trim_end_matches(|c: char| c.is_ascii_digit() || c == ' ' || c == '.');
        matches!(
            t,
            "ed" | "ending" | "nced" | "nc ed" | "ed song" | "ending song" | "ending theme" | "credits" | "end credits"
                | "credits start" | "ending credits" | "closing credits" | "staff credits" | "credits roll" | "ed theme"
                | "outro" | "encerramento" | "эндинг" | "エンディング"
        )
    };
    if let Some(c) = chapters.iter().find(|c| c.title.as_deref().is_some_and(is_ed) && c.time >= duration * 0.6 && c.time < duration) {
        return Some(c.time);
    }
    let spans = || {
        chapters.iter().enumerate().map(|(i, c)| {
            let end = chapters.get(i + 1).map_or(duration, |n| n.time).min(duration);
            (c, end - c.time, duration - end)
        })
    };
    let is_song = |t: &str| {
        let t = t.trim().to_lowercase();
        let t = without_part(&t).trim_end_matches(|c: char| c.is_ascii_digit() || c == ' ' || c == '.');
        matches!(t, "op" | "opening" | "op song" | "opening song" | "opening theme" | "theme song" | "song")
    };
    if let Some((c, ..)) = spans().rfind(|(c, len, after)| {
        c.title.as_deref().is_some_and(is_song) && c.time >= duration * 0.6 && (60.0..=150.0).contains(len) && *after <= 90.0
    }) {
        return Some(c.time);
    }
    let unnamed = |t: &str| {
        let t = t.trim().to_lowercase();
        let t = t.strip_prefix("chapter").unwrap_or(&t).trim().to_string();
        t.chars().all(|c| c.is_ascii_digit() || ":. ".contains(c))
    };
    if chapters.len() < 2 || !chapters.iter().all(|c| c.title.as_deref().is_none_or(unnamed)) {
        return None;
    }
    chapters
        .iter()
        .enumerate()
        .filter_map(|(i, c)| {
            let end = chapters.get(i + 1).map_or(duration, |n| n.time).min(duration);
            let (len, after) = (end - c.time, duration - end);
            (c.time >= duration * 0.6 && (60.0..=150.0).contains(&len) && after <= 90.0).then_some((c.time, (len - 90.0).abs()))
        })
        .min_by(|a, b| a.1.total_cmp(&b.1))
        .map(|(at, _)| at)
}

/// How long before the file's end the up-next card comes up: with the ending song when only a
/// preview (or nothing) follows it (the preview still plays; the card's Play now skips it, its
/// Skip ending lands on it), else the last `UP_NEXT_LEAD` seconds.
pub fn up_next_lead(ending: Option<Ending>, duration: f64) -> f64 {
    match ending {
        // a scene after the song: "Skip ending" lands on it, and the card waits for the end
        Some(e) if e.after != After::Scene => (duration - e.start).max(UP_NEXT_LEAD),
        _ => UP_NEXT_LEAD,
    }
}

/// The ending song as (start, end): from `ending_start` to the next chapter, else the file's end.
pub fn ending_window(chapters: &[anime_mpv::Chapter], duration: f64) -> Option<(f64, f64)> {
    let a = ending_start(chapters, duration)?;
    let b = chapters.iter().map(|c| c.time).filter(|t| *t > a + 1.0).fold(duration, f64::min);
    Some((a, b.min(duration)))
}

/// What follows an ending song.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum After {
    /// Under 10 s: the song runs to the file's end.
    Nothing,
    /// The next episode's preview, a cast list, an end card.
    Preview,
    /// Something to stay for: an epilogue, a post-credits scene.
    Scene,
}

/// An ending song: where it starts and ends (seconds), and what follows it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Ending {
    pub start: f64,
    pub end: f64,
    pub after: After,
}

/// The file's ending song: the chapters' (`ending_window`), else AniSkip's `online` one when it
/// fits the file. Nothing when neither knows it: a file without chapters isn't guessed at.
pub fn ending(chapters: &[anime_mpv::Chapter], duration: f64, online: Option<&SkipWindow>) -> Option<Ending> {
    let (start, end) = ending_window(chapters, duration).or_else(|| {
        let w = online.filter(|w| anime_core::skip_times::ending_fits(w, duration))?;
        Some((w.start, w.end.min(duration)))
    })?;
    Some(Ending { start, end, after: after_ending(chapters, duration, end) })
}

/// What follows an ending song that ends at `b`: nothing (under 10 s); a scene to stay for when
/// a chapter is named like one (Epilogue, Extra, Part C, After credits…) or when 45 s or more
/// follow that aren't all preview, cast list or end card; else a preview.
fn after_ending(chapters: &[anime_mpv::Chapter], duration: f64, b: f64) -> After {
    if duration - b < 10.0 {
        return After::Nothing;
    }
    let norm = |t: &str| {
        t.trim().to_lowercase().trim_end_matches(|c: char| c.is_ascii_digit() || c == ' ' || c == '.').to_string()
    };
    let after: Vec<(String, f64)> = chapters
        .iter()
        .enumerate()
        .filter(|(_, c)| c.time >= b - 1.0 && c.time < duration)
        .map(|(i, c)| {
            let end = chapters.get(i + 1).map_or(duration, |n| n.time).min(duration);
            (norm(c.title.as_deref().unwrap_or("")), end - c.time)
        })
        .collect();
    let story = |t: &str| {
        matches!(t, "epilogue" | "extra" | "part c" | "c part" | "c-part" | "post-credits scene" | "post credits scene"
            | "post-credits" | "after credits" | "after the credits" | "post episode" | "post-episode" | "stinger"
            | "bonus" | "omake")
    };
    let filler = |t: &str| {
        matches!(t, "preview" | "pv" | "next" | "next episode" | "next ep" | "next ep preview" | "next episode preview"
            | "next ep title" | "next episode title" | "preview end" | "credits end" | "end card" | "endcard" | "cast"
            | "outro" | "eyecatch" | "yokoku" | "trailer" | "next time" | "予告" | "次回予告")
    };
    if after.iter().any(|(t, len)| story(t) && *len >= 5.0) {
        return After::Scene;
    }
    // (no chapters after it, as with AniSkip's times: only the length tells)
    if !after.is_empty() && after.iter().all(|(t, _)| filler(t)) {
        return After::Preview;
    }
    if duration - b >= 45.0 { After::Scene } else { After::Preview }
}

/// Jump past the ending song: to what follows it, or to the file's end when nothing does (the
/// end of file then plays the next episode, or shows the end state).
pub fn skip_ending(s: &mut App) {
    let Some(e) = s.play.ending_now() else { return };
    let d = s.play.snap.duration;
    let to = if e.after == After::Nothing { d } else { e.end };
    if let Some(p) = player(s)
        && d > 0.0
    {
        let _ = p.seek_abs((to * 1000.0) as i64);
        s.play.pending_seek = Some(((to / d) as f32, Instant::now()));
    }
    note(s, "Ending skipped");
    poke(s);
}

/// Jump past the opening.
pub fn skip_intro(s: &mut App) {
    let Some((_, end)) = s.play.intro_now() else { return };
    let d = s.play.snap.duration;
    if let Some(p) = player(s)
        && d > 0.0
    {
        let _ = p.seek_abs((end * 1000.0) as i64);
        s.play.pending_seek = Some(((end / d) as f32, Instant::now()));
    }
    note(s, "Intro skipped");
    poke(s);
}

#[cfg(test)]
mod up_next_tests {
    use super::{ending, up_next_lead, After, Ending, UP_NEXT_LEAD};
    use anime_core::skip_times::SkipWindow;
    use anime_mpv::Chapter;

    fn ch(list: &[(&str, f64)]) -> Vec<Chapter> {
        list.iter().map(|(t, at)| Chapter { title: Some(t.to_string()), time: *at }).collect()
    }

    fn lead(c: &[Chapter], d: f64) -> f64 {
        up_next_lead(ending(c, d, None), d)
    }

    fn after(c: &[Chapter], d: f64) -> Option<After> {
        ending(c, d, None).map(|e| e.after)
    }

    fn aniskip(start: f64, end: f64, timed_on: Option<f64>) -> SkipWindow {
        SkipWindow { start, end, timed_on }
    }

    #[test]
    fn comes_up_with_the_ending_song_even_before_a_preview() {
        let c = ch(&[("Opening", 0.0), ("Part A", 88.0), ("Part B", 655.0), ("Ending", 1282.0), ("Preview", 1371.0)]);
        assert_eq!(lead(&c, 1409.0), 127.0);
    }

    #[test]
    fn without_an_ending_chapter_it_is_the_last_seconds() {
        let c = ch(&[("Chapter 1", 0.0), ("Chapter 2", 84.0)]);
        assert_eq!(lead(&c, 1395.0), UP_NEXT_LEAD);
        assert_eq!(lead(&[], 1395.0), UP_NEXT_LEAD);
    }

    #[test]
    fn unnamed_chapters_find_the_ending_by_its_shape() {
        use super::ending_start;
        // an 89 s song, then an 18 s preview
        let c = ch(&[("Chapter 01", 0.0), ("Chapter 02", 24.0), ("Chapter 03", 114.0), ("Chapter 04", 702.0), ("Chapter 05", 1297.0), ("Chapter 06", 1386.0)]);
        assert_eq!(ending_start(&c, 1404.0), Some(1297.0));
        // a finale's longer last chapter, running to the end
        let c = ch(&[("Chapter 01", 0.0), ("Chapter 02", 31.0), ("Chapter 03", 121.0), ("Chapter 04", 688.0), ("Chapter 05", 1262.0)]);
        assert_eq!(ending_start(&c, 1395.0), Some(1262.0));
        // a preview and an extra after it: the song-length one nearest 90 s
        let c = ch(&[("Chapter 01", 0.0), ("Chapter 02", 655.0), ("Chapter 03", 1290.0), ("Chapter 04", 1379.0), ("Chapter 05", 1394.0)]);
        assert_eq!(ending_start(&c, 1456.0), Some(1290.0));
        // timestamps for names count as unnamed
        let c = ch(&[("00:00:00.000", 0.0), ("00:20:48.112", 1248.0), ("00:22:19.270", 1339.0)]);
        assert_eq!(ending_start(&c, 1397.0), Some(1248.0));
        // a film's long late chapters aren't an ending
        let c = ch(&[("Chapter 1", 0.0), ("Chapter 8", 2510.0), ("Chapter 9", 2652.0)]);
        assert_eq!(ending_start(&c, 2811.0), None);
        // named chapters without an ending name aren't guessed at
        let c = ch(&[("Opening", 0.0), ("Episode", 86.0), ("Scene", 1288.0), ("Preview", 1377.0)]);
        assert_eq!(ending_start(&c, 1399.0), None);
        // "Credits Start" is an ending
        let c = ch(&[("Opening", 0.0), ("Credits Start", 1302.0), ("Credits End", 1389.0)]);
        assert_eq!(ending_start(&c, 1389.0), Some(1302.0));
    }

    #[test]
    fn a_scene_after_the_ending_gets_skip_ending_and_a_late_card() {
        use super::ending_window;
        // a three-minute extra after the song
        let c = ch(&[("Opening", 0.0), ("ED", 1103.0), ("Extra", 1192.0), ("PV", 1371.0)]);
        assert_eq!(after(&c, 1377.0), Some(After::Scene));
        assert_eq!(ending_window(&c, 1377.0), Some((1103.0, 1192.0)));
        assert_eq!(lead(&c, 1377.0), UP_NEXT_LEAD);
        // a short epilogue, named
        let c = ch(&[("Opening", 0.0), ("Ending", 1236.0), ("Epilogue", 1325.0)]);
        assert_eq!(after(&c, 1352.0), Some(After::Scene));
        // unnamed: 77 s after the song
        let c = ch(&[("Chapter 01", 0.0), ("Chapter 02", 655.0), ("Chapter 03", 1290.0), ("Chapter 04", 1379.0), ("Chapter 05", 1394.0)]);
        assert_eq!(after(&c, 1456.0), Some(After::Scene));
    }

    #[test]
    fn a_preview_after_the_ending_gets_the_early_card() {
        let short = ch(&[("Opening", 0.0), ("Ending", 1344.0), ("Preview", 1433.0)]);
        assert_eq!(after(&short, 1446.0), Some(After::Preview));
        assert_eq!(lead(&short, 1446.0), 102.0);
        // a long preview, named
        let long = ch(&[("Opening", 0.0), ("ED", 1318.0), ("PV", 1407.0)]);
        assert_eq!(after(&long, 1468.0), Some(After::Preview));
        // a cast list and preview
        let cast = ch(&[("Opening", 0.0), ("ED", 1352.0), ("PV", 1441.0), ("Cast", 1455.0)]);
        assert_eq!(after(&cast, 1509.0), Some(After::Preview));
        // the song runs to the end
        let none = ch(&[("Opening", 0.0), ("Ending", 1299.0)]);
        assert_eq!(after(&none, 1388.0), Some(After::Nothing));
    }

    #[test]
    fn never_shorter_than_the_usual_lead() {
        let c = ch(&[("Opening", 0.0), ("Ending", 1391.0)]);
        assert_eq!(lead(&c, 1403.0), UP_NEXT_LEAD);
    }

    // Layouts below follow the shapes releases' chapters take (titles and timings invented):
    // every one of them gets "Skip ending" while its song plays, whatever follows it.

    #[test]
    fn generic_chapters_with_a_short_preview_after_the_song() {
        // a cold open before the opening, then an 88 s song and an 18.5 s preview
        let c = ch(&[("Chapter 1", 0.0), ("Chapter 2", 142.0), ("Chapter 3", 232.0), ("Chapter 4", 741.0), ("Chapter 5", 1318.0), ("Chapter 6", 1406.0)]);
        assert_eq!(ending(&c, 1424.5, None), Some(Ending { start: 1318.0, end: 1406.0, after: After::Preview }));
        assert_eq!(lead(&c, 1424.5), 106.5);
        // a 92 s song and a 27.5 s preview
        let c = ch(&[("Chapter 1", 0.0), ("Chapter 2", 87.0), ("Chapter 3", 712.0), ("Chapter 4", 1329.0), ("Chapter 5", 1421.0)]);
        assert_eq!(ending(&c, 1448.5, None), Some(Ending { start: 1329.0, end: 1421.0, after: After::Preview }));
        // a double-length episode: a 91 s song, then three short pieces (42 s in all)
        let c = ch(&[
            ("Chapter 01", 0.0), ("Chapter 02", 196.0), ("Chapter 03", 286.0), ("Chapter 04", 301.0), ("Chapter 05", 874.0), ("Chapter 06", 1502.0),
            ("Chapter 07", 2110.0), ("Chapter 08", 2788.0), ("Chapter 09", 2879.0), ("Chapter 10", 2891.0), ("Chapter 11", 2913.0),
        ]);
        assert_eq!(ending(&c, 2921.0, None), Some(Ending { start: 2788.0, end: 2879.0, after: After::Preview }));
    }

    #[test]
    fn generic_chapters_with_the_song_to_the_end() {
        // a series' last episode: numbering starts at 2, no preview
        let c = ch(&[("Chapter 2", 0.0), ("Chapter 3", 88.0), ("Chapter 4", 801.0), ("Chapter 5", 1321.0)]);
        assert_eq!(ending(&c, 1409.6, None), Some(Ending { start: 1321.0, end: 1409.6, after: After::Nothing }));
        // a 12 s eyecatch before the song, which runs to the end
        let c = ch(&[("Chapter 1", 0.0), ("Chapter 2", 52.0), ("Chapter 3", 97.0), ("Chapter 4", 703.0), ("Chapter 5", 1266.0), ("Chapter 6", 1278.0)]);
        assert_eq!(ending(&c, 1367.4, None), Some(Ending { start: 1278.0, end: 1367.4, after: After::Nothing }));
    }

    #[test]
    fn named_endings_followed_by_previews_and_extras() {
        // "Credits", then a 51 s end segment that isn't only a preview
        let c = ch(&[("Logo", 0.0), ("Opening", 5.0), ("Part A", 96.0), ("Part B", 612.0), ("Credits", 1289.0), ("Wrap-up/Preview", 1348.0)]);
        assert_eq!(ending(&c, 1399.2, None), Some(Ending { start: 1289.0, end: 1348.0, after: After::Scene }));
        // a preview chapter of no length, then an unnamed 19 s one
        let c = ch(&[("Opening", 0.0), ("Part A", 74.0), ("Part B", 690.0), ("Ending", 1296.0), ("Preview", 1385.0), ("Chapter 5", 1385.0)]);
        assert_eq!(ending(&c, 1404.0, None), Some(Ending { start: 1296.0, end: 1385.0, after: After::Preview }));
        // a long credits chapter, then a bonus segment
        let c = ch(&[("Part A", 0.0), ("Part B", 588.0), ("ED", 1197.0), ("Bonus", 1402.0)]);
        assert_eq!(ending(&c, 1433.8, None), Some(Ending { start: 1197.0, end: 1402.0, after: After::Scene }));
        assert_eq!(lead(&c, 1433.8), UP_NEXT_LEAD);
        // OP / Main / ED: the song runs to the end
        let c = ch(&[("OP", 0.0), ("Main", 89.0), ("ED", 1314.0)]);
        assert_eq!(after(&c, 1402.7), Some(After::Nothing));
    }

    #[test]
    fn japanese_chapter_names() {
        let c = ch(&[("オープニング", 0.0), ("Aパート", 92.0), ("Bパート", 640.0), ("エンディング", 1275.0), ("次回予告", 1365.0)]);
        assert_eq!(ending(&c, 1398.0, None), Some(Ending { start: 1275.0, end: 1365.0, after: After::Preview }));
    }

    #[test]
    fn files_without_chapters_take_aniskip_endings_that_fit() {
        // a 72 s song timed on this cut, a 13 s preview after it
        let e = aniskip(1263.0, 1335.0, Some(1348.0));
        assert_eq!(ending(&[], 1348.4, Some(&e)), Some(Ending { start: 1263.0, end: 1335.0, after: After::Preview }));
        assert_eq!(up_next_lead(ending(&[], 1348.4, Some(&e)), 1348.4), 1348.4 - 1263.0);
        // timed on a cut 14 s shorter: still close enough
        let e = aniskip(1251.318, 1340.318, Some(1356.874));
        assert!(ending(&[], 1371.2, Some(&e)).is_some());
        // the song runs to the file's end: Skip ending goes on to what's next
        let e = aniskip(1309.482, 1397.0, Some(1397.041));
        assert_eq!(ending(&[], 1397.1, Some(&e)).map(|e| e.after), Some(After::Nothing));
        // a minute after it, with no chapters to name it: the length says it's a scene
        let e = aniskip(1271.0, 1361.0, None);
        assert_eq!(ending(&[], 1424.0, Some(&e)).map(|e| e.after), Some(After::Scene));
    }

    #[test]
    fn no_ending_is_guessed() {
        // no chapters and nothing from AniSkip: no ending, the card at the last seconds
        assert_eq!(ending(&[], 1366.2, None), None);
        assert_eq!(lead(&[], 1366.2), UP_NEXT_LEAD);
        // AniSkip's times from a cut a minute longer don't apply
        assert_eq!(ending(&[], 1276.0, Some(&aniskip(1180.0, 1268.0, Some(1335.0)))), None);
        // nor an "ending" in the middle of the episode
        assert_eq!(ending(&[], 1412.0, Some(&aniskip(640.0, 728.0, None))), None);
    }

    #[test]
    fn chapters_win_over_aniskip_and_aniskip_fills_in_for_unclear_ones() {
        let online = aniskip(1268.0, 1361.0, None);
        let c = ch(&[("OP", 0.0), ("Part A", 91.0), ("ED", 1281.0), ("Preview", 1370.0)]);
        assert_eq!(ending(&c, 1396.0, Some(&online)).map(|e| e.start), Some(1281.0));
        // a final episode's 157 s song is too long to read from generic chapters
        let c = ch(&[("Chapter 1", 0.0), ("Chapter 2", 93.0), ("Chapter 3", 671.0), ("Chapter 4", 1188.0)]);
        assert_eq!(ending(&c, 1345.5, None), None);
        let online = aniskip(1192.0, 1341.0, Some(1345.0));
        assert_eq!(ending(&c, 1345.5, Some(&online)), Some(Ending { start: 1192.0, end: 1341.0, after: After::Nothing }));
    }

    #[test]
    fn an_ending_named_with_its_song_or_artist() {
        let c = ch(&[("Part A", 0.0), ("OP", 87.0), ("Part B", 664.0), ("ED: Copper~Rain", 1302.0), ("Preview", 1391.0)]);
        assert_eq!(ending(&c, 1410.0, None), Some(Ending { start: 1302.0, end: 1391.0, after: After::Preview }));
        let c = ch(&[("Part A", 0.0), ("Ending [Tamsin Vale]", 1263.0), ("Preview", 1398.0)]);
        assert_eq!(ending(&c, 1417.0, None).map(|e| e.start), Some(1263.0));
        let c = ch(&[("Parte A", 0.0), ("Encerramento 「Varanda」", 618.0)]);
        assert_eq!(ending(&c, 684.0, None).map(|e| e.start), Some(618.0));
        // a chapter titled after a character isn't one
        let c = ch(&[("Part A", 0.0), ("Ed Builds a Raft", 1084.0), ("Preview", 1366.0)]);
        assert_eq!(ending(&c, 1409.0, None), None);
        // a film's numbered parts: "Part 8 - Ending Song"
        let c = ch(&[("Part 1 - Departure", 0.0), ("Part 7 - The Bridge", 3870.0), ("Part 8 - Ending Song", 4912.3)]);
        assert_eq!(ending(&c, 5106.9, None).map(|e| e.start), Some(4912.3));
        let c = ch(&[("Part 1", 0.0), ("Part 2", 655.0), ("Part 3", 1270.0)]);
        assert_eq!(super::without_part("part 2"), "part 2");
        assert_eq!(super::intro_window(&c, 1404.0), None);
    }

    #[test]
    fn a_portuguese_opening_and_a_numbered_one() {
        let c = ch(&[("Prólogo", 0.0), ("Abertura", 14.0), ("Parte A", 103.0), ("Encerramento", 1281.0)]);
        assert_eq!(super::intro_window(&c, 1398.0), Some((14.0, 103.0)));
        let c = ch(&[("Chapter 1 - Cold Open", 0.0), ("Chapter 2 - Opening", 97.0), ("Chapter 3 - Part A", 186.0)]);
        assert_eq!(super::intro_window(&c, 1391.0), Some((97.0, 186.0)));
    }

    #[test]
    fn a_closing_song_labelled_opening_is_the_ending() {
        // the episode closes on its opening song, a preview after it
        let c = ch(&[("Cold Open", 0.0), ("Part B", 588.0), ("Opening", 1309.0), ("Preview", 1398.0)]);
        assert_eq!(ending(&c, 1405.0, None), Some(Ending { start: 1309.0, end: 1398.0, after: After::Nothing }));
        let c = ch(&[("Part A", 0.0), ("OP Song", 1274.0), ("Preview", 1362.0)]);
        assert_eq!(ending(&c, 1395.0, None).map(|e| (e.start, e.after)), Some((1274.0, After::Preview)));
        // a film's long "Song" chapters: only the closing one, a song's length
        let c = ch(&[("Part C", 2980.0), ("Song", 4415.0), ("Song", 5871.0)]);
        assert_eq!(ending(&c, 5957.0, None).map(|e| e.start), Some(5871.0));
        // an opening song early is no ending, and one with a long scene after it isn't either
        let c = ch(&[("Opening", 0.0), ("Part A", 86.0), ("Part B", 641.0)]);
        assert_eq!(ending(&c, 1392.0, None), None);
        let c = ch(&[("Part A", 0.0), ("Opening", 2507.0), ("Episode", 2596.0)]);
        assert_eq!(ending(&c, 2984.0, None), None);
    }
}

#[cfg(test)]
mod intro_tests {
    use super::intro_window;
    use anime_mpv::Chapter;

    fn ch(list: &[(&str, f64)]) -> Vec<Chapter> {
        list.iter().map(|(t, at)| Chapter { title: (!t.is_empty()).then(|| t.to_string()), time: *at }).collect()
    }

    #[test]
    fn named_opening() {
        let c = ch(&[("Intro", 0.0), ("OP", 102.0), ("Part A", 191.0), ("Part B", 676.0), ("ED", 1307.0)]);
        assert_eq!(intro_window(&c, 1418.0), Some((102.0, 191.0)), "OP wins over a cold-open Intro");
        let c = ch(&[("Cold Open", 0.0), ("Opening", 133.0), ("Episode", 222.0), ("Credits Start", 1288.0)]);
        assert_eq!(super::intro_window(&c, 1404.0), Some((133.0, 222.0)));
    }

    #[test]
    fn intro_only_when_opening_length() {
        let c = ch(&[("Scene 1", 0.0), ("Intro", 71.0), ("Scene 3", 160.0), ("Credits", 1296.0)]);
        assert_eq!(super::intro_window(&c, 1399.0), Some((71.0, 160.0)));
        // a whole-episode "Intro" chapter is no opening
        let c = ch(&[("Intro", 0.0), ("Credits", 1296.0)]);
        assert_eq!(intro_window(&c, 1399.0), None);
    }

    #[test]
    fn unnamed_chapters_need_one_clear_opening() {
        let c = ch(&[("00:00:00.000", 0.0), ("00:01:46.022", 106.0), ("00:03:15.104", 195.0), ("00:11:21.051", 681.0)]);
        assert_eq!(intro_window(&c, 1412.0), Some((106.0, 195.0)));
        let c = ch(&[("Chapter 1", 0.0), ("Chapter 2", 88.0), ("Chapter 3", 177.0), ("Chapter 4", 652.0)]);
        assert_eq!(intro_window(&c, 1406.0), None, "two opening-length chapters: no guess");
    }

    #[test]
    fn no_guessing() {
        // an OP chapter of an odd length, or late in the file
        assert_eq!(intro_window(&ch(&[("Part A", 0.0), ("OP", 41.0), ("Part B", 388.0)]), 1417.0), None);
        assert_eq!(intro_window(&ch(&[("Part A", 0.0), ("OP", 872.0), ("Part B", 961.0)]), 1417.0), None);
        // short clips and files without chapters
        assert_eq!(intro_window(&ch(&[("OP", 0.0), ("Part A", 85.0)]), 131.0), None);
        assert_eq!(intro_window(&[], 1417.0), None);
    }
}

fn norm(p: &str) -> String {
    p.replace('\\', "/").to_lowercase()
}

// ------------------------------------------------------------------------------------ warm --

/// A file preloaded on intent: paused at its resume point, its first frame drawn once.
#[derive(Clone, Debug)]
struct Preload {
    episode: i64,
    /// The file, normalised, and the resume point (what a press must match to adopt it).
    path: String,
    resume_ms: i64,
    load: u64,
    loaded: bool,
    /// mpv reached the end while it sat paused (its resume point is at or past the file's end):
    /// never adopted, since no end-of-file would follow the unpause.
    eof: bool,
    /// Frames the render thread had pushed when it was handed to mpv.
    frames_at: u64,
}

/// What the pointer and keyboard focus rest on, and the one warm file.
#[derive(Default)]
pub struct Warm {
    /// The play target under the pointer, and since when.
    hover: Option<(i64, Instant)>,
    /// The focused element's key, and since when.
    focus: Option<(String, Instant)>,
    /// When the last intent ended.
    idle_since: Option<Instant>,
    preload: Option<Preload>,
    /// The last file and resume point mpv failed to open as a preload: not retried until the
    /// intent moves to something else (a missing or broken file would otherwise reload in a loop).
    failed: Option<(String, i64)>,
}

impl Warm {
    /// A file is preloaded (or loading) for the press under the pointer or focus.
    pub fn primed(&self) -> bool {
        self.preload.as_ref().is_some_and(|p| !p.eof)
    }
}

/// A play target's hover (Resume and Play buttons, Continue cards, episode rows): the handler
/// changes nothing the view reads, so it never re-runs the view.
pub fn hover_intent(s: &mut App, episode: i64, on: bool, tx: &mut Tx) {
    let now = Instant::now();
    let w = &mut s.warm;
    if on {
        if w.hover.is_none_or(|(e, _)| e != episode) {
            w.hover = Some((episode, now));
        }
        w.idle_since = None;
        tx.wake_after(WARM_AFTER);
    } else if w.hover.is_some_and(|(e, _)| e == episode) {
        w.hover = None;
        w.idle_since = Some(now);
        tx.wake_after(WARM_KEEP);
    }
    tx.live_only();
}

/// The episode a focused element plays when pressed.
pub fn focus_target(s: &App, key: &str) -> Option<i64> {
    match key {
        "hero-resume" | "sticky-resume" => s.cont.first().map(|c| c.episode),
        "detail-play" => s.detail.as_ref().and_then(|d| crate::screens::details::next_up(&d.t.episodes, &|n| app::is_real_season(&d.t, n), d.tabs.len() > 1, app::skips_filler(s))).map(|(e, _)| e),
        k => k.strip_prefix("cont-").or_else(|| k.strip_prefix("ep-row-")).and_then(|n| n.parse().ok()),
    }
}

fn stop_preload(s: &mut App, why: &str) {
    if let Some(w) = s.warm.preload.take() {
        crate::timing::note(&format!("preload of episode {} stopped ({why})", w.episode));
        if let Some(p) = &s.engine.player {
            let _ = p.stop();
        }
    }
}

/// Every frame the player screen is closed: preload what the pointer or focus rests on, and let
/// go of it a while after the intent ends.
fn warm_poll(s: &mut App, player: &Arc<Player>, tx: &mut Tx) {
    if s.play.active || s.screen == Screen::Player || s.fatal.is_some() {
        return;
    }
    let now = Instant::now();
    // keyboard focus counts as intent too
    let focused = tx.focused().filter(|_| tx.focus_visible()).map(str::to_string);
    if s.warm.focus.as_ref().map(|f| &f.0) != focused.as_ref() {
        let was = s.warm.focus.as_ref().is_some_and(|(k, _)| focus_target(s, k).is_some());
        s.warm.focus = focused.map(|k| (k, now));
        if was && s.warm.hover.is_none() {
            s.warm.idle_since = Some(now);
        }
    }
    let ripe = |since: Instant| now.saturating_duration_since(since) >= WARM_AFTER;
    let mut wait: Option<Duration> = None;
    let mut want = None;
    if let Some((ep, since)) = s.warm.hover {
        if ripe(since) {
            want = Some(ep)
        } else {
            wait = Some(WARM_AFTER - now.duration_since(since))
        }
    }
    if want.is_none()
        && let Some((key, since)) = s.warm.focus.clone()
        && let Some(ep) = focus_target(s, &key)
    {
        s.warm.idle_since = None;
        if ripe(since) {
            want = Some(ep)
        } else {
            wait = Some(WARM_AFTER - now.duration_since(since))
        }
    }
    match want {
        // start_preload keeps a warm file whose path and resume point still match, and refreshes
        // one whose resume point moved (the episode was just watched, toggled or refreshed)
        Some(ep) => start_preload(s, player, ep),
        None if wait.is_none() && s.warm.preload.is_some() => {
            let idle = *s.warm.idle_since.get_or_insert(now);
            let left = (idle + WARM_KEEP).saturating_duration_since(now);
            if left.is_zero() {
                stop_preload(s, "the pointer moved on");
            } else {
                tx.wake_after(left);
            }
        }
        None => {}
    }
    if let Some(d) = wait {
        tx.wake_after(d);
    }
}

fn start_preload(s: &mut App, player: &Arc<Player>, episode: i64) {
    let Some((path, resume_ms)) = app::play_hint(s, episode) else { return };
    let path_n = norm(&path);
    if s.warm.failed.as_ref().is_some_and(|(p, r)| *p == path_n && *r == resume_ms) {
        return;
    }
    if let Some(w) = &mut s.warm.preload
        && w.path == path_n
        && w.resume_ms == resume_ms
    {
        w.episode = episode;
        return;
    }
    let frames_at = player.stats().frames;
    match player.preload(&path, resume_ms) {
        Ok(load) => {
            crate::timing::note(&format!("preload episode {episode} at {resume_ms} ms (load {load})"));
            s.warm.preload = Some(Preload { episode, path: path_n, resume_ms, load, loaded: false, eof: false, frames_at });
        }
        Err(e) => crate::timing::note(&format!("preload episode {episode} failed: {e}")),
    }
}

/// A preload's own events, while it isn't (yet) a session's. True when taken.
fn warm_event(s: &mut App, load: u64, e: &Event) -> bool {
    let Some(w) = s.warm.preload.as_mut().filter(|w| load != 0 && w.load == load) else { return false };
    match e {
        Event::FileLoaded { .. } => {
            w.loaded = true;
            crate::timing::note(&format!("preload of episode {} loaded", w.episode));
        }
        Event::Ended(EndReason::Error(m)) => {
            crate::timing::note(&format!("preload of episode {} failed: {m}", w.episode));
            s.warm.failed = Some((w.path.clone(), w.resume_ms));
            s.warm.preload = None;
        }
        Event::Ended(EndReason::Eof) => w.eof = true,
        _ => {}
    }
    true
}

// ------------------------------------------------------------------------------- lifecycle --

/// Play / Resume anywhere in the app lands here (through `app::play_episode`). `hint` is the
/// file and resume point the press knows, handed to mpv at once.
pub fn start(s: &mut App, episode: i64, hint: Option<(String, i64)>) {
    if let Some(f) = &s.fatal {
        let f = f.clone();
        s.toast_error(f);
        return;
    }
    if let Some(e) = &s.engine.error {
        let e = e.clone();
        s.toast_error(format!("The video engine couldn't start: {e}"));
        return;
    }
    let from = if s.screen == Screen::Player { s.play.from } else { s.screen };
    // the warm file, if the press is for it (a session never starts on a preload otherwise)
    let warm = s.warm.preload.take();
    let had_warm = warm.is_some();
    s.warm.hover = None;
    if s.play.active {
        // a Play while another session runs (only reachable by scripts): close it first
        let (t, d) = s.play.clock();
        s.send(Req::PlayClose { time: t, duration: d });
    }
    let mut p = Play::new();
    p.serial = s.play.serial + 1;
    p.from = from;
    p.active = true;
    p.start_ep = episode;
    p.volume = s.volume.map(|v| v as f64).unwrap_or(s.play.volume).min(100.0);
    p.fullscreen = s.play.fullscreen;
    p.px = s.play.px;
    p.prefs = std::mem::take(&mut s.play.prefs);
    s.play = p;
    s.menu_open = false;
    s.screen = Screen::Player;
    crate::timing::begin(&format!("play episode {episode}"));
    s.send(Req::PlayStart { episode, serial: s.play.serial });
    if let (Some((path, resume_ms)), Some(player)) = (hint, s.engine.player.clone()) {
        s.play.first_frame = false;
        let _ = player.set_volume(s.play.volume);
        match warm.filter(|w| !w.eof && w.path == norm(&path) && w.resume_ms == resume_ms) {
            Some(w) => {
                // the preload becomes the early load: unpause it, and the store adopts it
                let _ = player.set_pause(false);
                s.play.frames_at_load = w.frames_at;
                s.play.early = Some(Early { path: w.path, resume_ms, load: w.load, loaded: w.loaded });
                if w.loaded && player.stats().frames > w.frames_at {
                    s.play.first_frame = true;
                    s.play.warm = true;
                    crate::timing::mark("ui: warm start (preload adopted, unpaused; its frame is on the surface)");
                    crate::timing::arm_present("first video frame (warm)");
                } else {
                    crate::timing::mark("ui: preload adopted before its first frame");
                }
            }
            None => {
                if had_warm {
                    crate::timing::note("the warm file was another; replaced");
                }
                s.play.frames_at_load = player.stats().frames;
                crate::timing::mark("ui: early player.load");
                if let Ok(load) = player.load_with(&path, resume_ms, Start::Exact) {
                    s.play.early = Some(Early { path: norm(&path), resume_ms, load, loaded: false });
                }
            }
        }
    } else if had_warm
        && let Some(p) = &s.engine.player
    {
        let _ = p.stop();
    }
}

/// An episode's AniSkip opening and ending arrived (they may come before or after its load).
pub fn on_intro(s: &mut App, serial: u64, episode: i64, intro: Option<OnlineSkip>) {
    if serial != s.play.serial {
        return;
    }
    if let Some(i) = intro {
        let list = &mut s.play.online_skips;
        list.retain(|(e, _)| *e != episode);
        list.push((episode, i));
        if list.len() > 8 {
            list.remove(0);
        }
    }
}

/// The store's answer: hand the file to mpv.
pub fn on_load(s: &mut App, l: PlayLoad) {
    if l.serial != s.play.serial || !s.play.active {
        return;
    }
    crate::timing::mark(&format!("ui: PlayLoad received (resume {} ms)", l.resume_ms));
    if let Some(v) = l.volume {
        s.volume = Some(v);
        s.play.volume = (v as f64).min(100.0);
    }
    if let Some(cache) = &s.cache {
        for e in [Some(&l.entry), l.next.as_ref()].into_iter().flatten() {
            if let Some(p) = &e.thumb {
                app::load_into(cache, &mut s.stills, e.episode_id, p, p, 1280.0);
            }
        }
    }
    // the load the press started, when the store agrees on the file and the resume point
    let adopt = s.play.early.take().filter(|e| e.path == norm(&l.entry.path) && e.resume_ms == l.resume_ms);
    if adopt.is_some() {
        crate::timing::mark("ui: adopts the early load");
        // mpv has been playing it since the press: its next position is fresh, however far on
        s.send(Req::PlayAdopted { path: l.entry.path.clone() });
    }
    let p = &mut s.play;
    p.awaiting = match &adopt {
        Some(e) if e.loaded => None,
        Some(e) => Some(e.load),
        None => Some(0),
    };
    if let Some(e) = &adopt {
        p.mpv_load = e.load;
    }
    p.load = Some(l);
    if adopt.is_none() {
        p.loading_since = Instant::now();
    }
    p.end = None;
    p.failed = None;
    p.upnext_cancelled = false;
    p.upnext_seen = false;
    p.eof_auto_at = None;
    p.scrub = None;
    p.pending_seek = None;
    p.menu = None;
    p.info_until = None;
    p.prefs_pending = true;
    match adopt {
        Some(e) if e.loaded => {
            // mpv already has the file: the info card and track choices happen now
            p.info_until = Some(Instant::now() + INFO_FOR);
            p.info_rev += 1;
            p.docking = None;
            p.dock.reset();
            if let Some(player) = s.engine.player.clone() {
                apply_prefs(s, &player);
            }
        }
        Some(_) => {}
        None => begin_load(s),
    }
}

fn begin_load(s: &mut App) {
    let Some(l) = &s.play.load else { return };
    let Some(player) = &s.engine.player else {
        s.play.queued = true;
        return;
    };
    s.play.queued = false;
    s.play.frames_at_load = player.stats().frames;
    s.play.first_frame = false;
    s.play.warm = false;
    s.play.pushed = false;
    let _ = player.set_volume(s.play.volume);
    crate::timing::mark("ui: player.load called");
    // the exact resume point: since the render thread's first-frame fix, an exact start shows
    // its first frame within the flight in (`Start::Keyframe` would start up to a GOP early)
    match player.load_with(&l.entry.path, l.resume_ms, Start::Exact) {
        Ok(load) => {
            s.play.mpv_load = load;
            s.play.awaiting = Some(load);
        }
        Err(e) => {
            s.play.failed = Some(e.to_string());
            s.play.awaiting = None;
        }
    }
}

pub fn on_failed(s: &mut App, serial: u64, msg: String) {
    if serial != s.play.serial || !s.play.active {
        return;
    }
    if s.play.load.is_none() {
        // the session never started: say why, and go back where we came from (next poll)
        s.toast_error(msg);
        s.play.leave_now = true;
    } else {
        s.play.awaiting = None;
        s.toast_error(msg);
    }
}

/// The store kept the current episode (a duplicate end-of-file the session swallowed, or a step
/// it found out of bounds): the switch the UI waits for isn't coming.
pub fn on_kept(s: &mut App, serial: u64) {
    let p = &mut s.play;
    if serial != p.serial || !p.active || p.awaiting != Some(0) {
        return; // a load already answered, or another session's reply
    }
    p.awaiting = None;
    if p.snap.eof {
        // still on the finished file: show the end state, with its Play next
        p.end = Some(End::Finished);
        p.shown = true;
    }
}

pub fn on_end(s: &mut App, serial: u64) {
    if serial == s.play.serial && s.play.active {
        s.play.end = Some(End::Last);
        s.play.shown = true;
    }
}

/// Leave the player: the final save, then back to the screen it was opened from.
pub fn leave(s: &mut App, tx: &mut Tx) {
    if s.play.active {
        let (t, d) = s.play.clock();
        s.send(Req::PlayClose { time: t, duration: d });
        s.play.active = false;
    }
    flush_volume(s);
    if let Some(p) = &s.engine.player {
        let _ = p.stop();
    }
    if s.play.fullscreen {
        tx.toggle_full_screen();
        s.play.fullscreen = false;
    }
    s.play.menu = None;
    s.play.load = None;
    s.play.awaiting = None;
    s.play.mpv_load = 0;
    s.play.early = None;
    let to = s.play.from;
    s.screen = to;
    match to {
        Screen::Details(id) => s.send(Req::Title(id)),
        Screen::Settings => s.send(Req::Settings),
        _ => {}
    }
    s.send(Req::Continue);
    app::restore_scroll(s, to, tx);
    if !tx.by_keys() {
        tx.blur();
    }
}

fn flush_volume(s: &mut App) {
    if s.play.vol_save_at.take().is_some() {
        let v = s.play.volume.round() as i64;
        s.volume = Some(v);
        s.send(Req::SetVolume(v));
    }
}

/// App teardown, in order: pause → final save → `Player::shutdown` → `Library::shutdown`.
/// Idempotent; blocks (well under a second when nothing is stuck).
pub fn shutdown(s: &mut App) {
    if s.down {
        return;
    }
    s.down = true;
    if let Some(p) = &s.engine.player {
        let _ = p.set_pause(true);
    }
    if s.play.active {
        let (t, d) = s.play.clock();
        s.send(Req::PlayClose { time: t, duration: d });
        s.play.active = false;
    }
    flush_volume(s);
    let wait = |s: &App, make: fn(mpsc::Sender<()>) -> Req, secs: u64| {
        let (ack, done) = mpsc::channel();
        if s.store.is_some() {
            s.send(make(ack));
            let _ = done.recv_timeout(Duration::from_secs(secs));
        }
    };
    wait(s, Req::Sync, 4);
    if let Some(p) = s.engine.player.take() {
        p.shutdown();
    }
    wait(s, Req::Shutdown, 8);
}

// ------------------------------------------------------------------------------------- poll --

fn visible_change(a: &Snapshot, b: &Snapshot) -> bool {
    let q = |x: &Snapshot| (x.time * 4.0) as i64;
    q(a) != q(b)
        || a.paused != b.paused
        || a.volume != b.volume
        || a.muted != b.muted
        || a.aid != b.aid
        || a.sid != b.sid
        || a.duration != b.duration
        || a.loading != b.loading
        || a.idle != b.idle
        || a.eof != b.eof
        || a.seeking != b.seeking
        || a.buffering != b.buffering
        || a.ended != b.ended
        || a.tracks.len() != b.tracks.len()
        || a.chapters.len() != b.chapters.len()
        || a.video_size != b.video_size
}

/// Every frame: the engine's arrival, the snapshot, mpv's events and the player's timers.
pub fn poll(s: &mut App, tx: &mut Tx) -> bool {
    let mut changed = false;
    if s.engine.receive() {
        changed = true;
        if let Some(p) = &s.engine.player {
            let (w, h) = s.play.px;
            p.set_render_size(RenderSize::Fit { width: w, height: h });
        }
        if s.play.queued {
            begin_load(s);
        }
        if let Some(e) = s.engine.error.clone().filter(|_| s.play.active) {
            s.toast_error(format!("The video engine couldn't start: {e}"));
            leave(s, tx);
        }
    }
    if std::mem::take(&mut s.play.leave_now) {
        leave(s, tx);
        changed = true;
    }
    let Some(player) = s.engine.player.clone() else { return changed };
    let snap = player.state();
    if snap.rev != s.play.snap.rev {
        changed |= visible_change(&s.play.snap, &snap);
        s.play.snap = snap;
        s.play.snap_at = Instant::now();
    }
    for (load, e) in player.poll_tagged_events() {
        if !s.play.active && warm_event(s, load, &e) {
            continue;
        }
        changed |= on_event(s, &player, load, e);
    }
    if !s.play.active {
        warm_poll(s, &player, tx);
        return changed;
    }

    let now = Instant::now();
    let mut next: Option<Duration> = None;
    let mut due = |d: Duration| next = Some(next.map_or(d, |n: Duration| n.min(d)));

    if !s.play.first_frame && s.play.load.is_some() && !s.play.queued {
        // count only frames pushed after mpv says the new file is in (the old one may still be
        // drawing while the load is on its way)
        let frames = player.stats().frames;
        if s.play.loading() {
            s.play.frames_at_load = frames;
        } else if frames > s.play.frames_at_load {
            s.play.first_frame = true;
            crate::timing::mark("ui: first new frame on the surface");
        }
    }
    crate::timing::playback(&player);
    let still = s.play.still_showing();
    if still && !s.play.pushed {
        // the still, now on screen, starts its slow push-in
        s.play.pushed = true;
        s.play.push.set(PUSH_IN);
    }
    if still != s.play.still_was {
        if !still {
            crate::timing::mark("ui: still starts fading out");
            if !s.play.warm {
                crate::timing::arm_present("first video frame (cold: the still starts to dissolve)");
            }
        }
        s.play.still_was = still;
        changed = true;
    }
    if still && s.play.load.is_some() {
        let hold = (s.play.loading_since + STILL_HOLD).saturating_duration_since(now);
        due(if hold.is_zero() { Duration::from_millis(16) } else { hold });
    }

    if let Some((frac, at)) = s.play.pending_seek {
        let d = s.play.snap.duration;
        let here = if d > 0.0 { (s.play.snap.time / d) as f32 } else { frac };
        if ((here - frac).abs() < 0.004 && !s.play.snap.seeking) || at.elapsed() > Duration::from_millis(2500) {
            s.play.pending_seek = None;
            changed = true;
        }
    }
    if let Some(b) = s.play.burst {
        let left = (b.at + BURST_FOR).saturating_duration_since(now);
        if left.is_zero() {
            s.play.burst = None;
            changed = true;
        } else {
            due(left);
        }
    }
    if let Some((_, at)) = &s.play.note {
        let left = (*at + NOTE_FOR).saturating_duration_since(now);
        if left.is_zero() {
            s.play.note = None;
            changed = true;
        } else {
            due(left);
        }
    }
    if let Some(until) = s.play.info_until {
        let left = until.saturating_duration_since(now);
        if left.is_zero() {
            // the card hands off to the compact header: it shrinks and glides into the header's
            // place, its title line onto the header's episode line, and dissolves as it lands
            let y = card_y(s.play.shown || s.play.header_until.is_some());
            let (hx, hy) = s.play.head_rect.map(|r| (r[0], r[1])).unwrap_or((MARGIN_X_GUESS, 45.0));
            // the card scales about its top-left; aim so its title's top-left lands on the
            // header title's
            let (tx, ty) = s.play.card_title_rect.map(|r| (r[0] - CARD_X, r[1] - y)).unwrap_or((0.0, CARD_TITLE_Y));
            s.play.dock_y = y;
            s.play.dock.scale.set(DOCK_SCALE);
            s.play.dock.offset.set([hx - CARD_X - tx * DOCK_SCALE, hy - y - ty * DOCK_SCALE]);
            s.play.dock.fade.set(0.0);
            s.play.info_until = None;
            s.play.docking = Some(now);
            s.play.header_until = Some(now + HEADER_HOLD);
            due(DOCK_FOR);
            changed = true;
        } else {
            due(left);
        }
    }
    if let Some(at) = s.play.docking {
        let left = (at + DOCK_FOR).saturating_duration_since(now);
        if left.is_zero() {
            s.play.docking = None;
            changed = true;
        } else {
            due(left);
        }
    }
    if let Some(at) = s.play.header_until {
        let left = at.saturating_duration_since(now);
        if left.is_zero() {
            s.play.header_until = None;
            changed = true;
        } else {
            due(left);
        }
    }
    if s.play.waiting_for_picture() {
        // the eclipse ring turns while a slow start runs
        let left = (s.play.loading_since + LOADING_GRACE).saturating_duration_since(now);
        due(if left.is_zero() { Duration::from_millis(33) } else { left });
        changed |= left.is_zero();
    }
    if let Some(at) = s.play.eof_auto_at
        && now >= at
    {
        s.play.eof_auto_at = None;
        advance(s);
        changed = true;
    }
    if s.play.up_next().is_some() {
        s.play.upnext_seen = true;
        // the countdown ring draws on frames while the card shows
        due(Duration::from_millis(33));
        changed = true;
    }
    if let Some(at) = s.play.vol_save_at
        && now >= at
    {
        flush_volume(s);
    } else if let Some(at) = s.play.vol_save_at {
        due(at - now);
    }

    let p = &s.play;
    let keep = p.snap.paused
        || p.menu.is_some()
        || p.scrub.is_some()
        || p.vol_drag
        || p.over_bar
        || p.loading()
        || p.end.is_some()
        || p.failed.is_some()
        || p.eof_auto_at.is_some();
    let idle = p.last_move.elapsed();
    let shown = keep || idle < HIDE_AFTER;
    if shown != p.shown {
        s.play.shown = shown;
        changed = true;
        // the scrims' fades and the bar's exit run on their curves, not at once
        tx.animated();
    }
    if shown && !keep {
        due(HIDE_AFTER.saturating_sub(idle) + Duration::from_millis(5));
    }
    let top = s.play.shown || s.play.header_until.is_some();
    let shown = s.play.shown;
    s.play.chrome.aim(shown, top);
    if s.play.chrome.moving(now) {
        // the subtitles follow the bar frame by frame
        due(Duration::from_millis(16));
    }
    lift_subtitles(s, &player);
    if let Some(d) = next {
        tx.wake_after(d);
    }
    changed
}

/// While the bar shows, subtitles rise above it, and they follow it down and up as it sinks and
/// springs back. mpv's `sub-pos` (libass's line position) moves ASS dialogue as well as text
/// subtitles (`sub-margin-y` moves only the latter, and this library's subtitles are mostly
/// ASS); positioned typesetting stays where its author put it.
fn lift_subtitles(s: &mut App, player: &Player) {
    let p = &s.play;
    let (pw, ph) = (p.px.0 as f32 / p.scale, p.px.1 as f32 / p.scale);
    let (vw, vh) = p.snap.video_size.filter(|v| v.0 > 0 && v.1 > 0).map(|(a, b)| (a as f32, b as f32)).unwrap_or((16.0, 9.0));
    let mut want = 100.0;
    // where the bar is on its way down or up
    let rise = BAR_CLEARANCE - p.chrome.bar_y(Instant::now());
    if rise > 0.0 && ph > 0.0 && pw > 0.0 {
        let shown_h = (pw / vw).min(ph / vh) * vh;
        let video_bottom = (ph + shown_h) / 2.0;
        // the bar's reach into the picture, less the margin a subtitle already keeps
        let overlap = video_bottom - (ph - rise) - SUB_MARGIN / 720.0 * shown_h;
        if overlap > 0.0 {
            // libass moves a line by its share of the frame less the line's own height
            // (about a tenth of it for two lines)
            let lift = overlap / (shown_h * 0.9) * 100.0;
            want = (100.0 - (lift * 2.0).ceil() / 2.0).max(50.0);
        }
    }
    if want != p.sub_pos {
        s.play.sub_pos = want;
        let _ = player.set_property("sub-pos", &format!("{want:.1}"));
    }
}

/// One mpv event; `load` is the serial of the load it belongs to. Only the latest load's events
/// count: an earlier load's `FileLoaded`, end or error (even for the same file) is ignored.
fn on_event(s: &mut App, player: &Player, load: u64, e: Event) -> bool {
    let p = &mut s.play;
    let current = load != 0 && load == p.mpv_load;
    match e {
        Event::FileLoaded { .. } => {
            crate::timing::mark("mpv: FileLoaded");
            if p.load.is_none() {
                // the early load, before the store's answer
                if let Some(e) = p.early.as_mut().filter(|e| e.load == load) {
                    e.loaded = true;
                }
                return false;
            }
            if current && p.awaiting == Some(load) {
                p.awaiting = None;
                p.info_until = Some(Instant::now() + INFO_FOR);
                p.info_rev += 1;
                p.docking = None;
                p.dock.reset();
                apply_prefs(s, player);
                return true;
            }
            false
        }
        Event::TracksChanged(_) => {
            if current && p.prefs_pending && p.awaiting.is_none() {
                apply_prefs(s, player);
            }
            true
        }
        Event::Progress { time, duration } => {
            if current && p.active && p.awaiting.is_none() && p.load.is_some() && p.failed.is_none() {
                let paused = p.snap.paused;
                // the file mpv says it plays: an adopted session opens its gate on it
                let path = p.snap.path.as_deref().map(str::to_string);
                let ending = p.ending(duration).map(|e| e.start);
                s.send(Req::PlayProgress { time, duration, paused, path, ending });
            }
            false
        }
        Event::Ended(EndReason::Eof) => {
            if current && p.active && p.awaiting.is_none() && p.load.is_some() && p.end.is_none() {
                on_eof(s);
                return true;
            }
            false
        }
        Event::Ended(EndReason::Error(m)) => {
            if p.active && p.load.is_none() {
                // the early load failed: the store's answer loads again (and reports it)
                if p.early.as_ref().is_some_and(|e| e.load == load) {
                    p.early = None;
                }
                return false;
            }
            if current && p.active && p.load.is_some() {
                p.failed = Some(if m.is_empty() { "mpv couldn't open the file".into() } else { m });
                p.awaiting = None;
                return true;
            }
            false
        }
        Event::PlaybackRestart => {
            crate::timing::mark("mpv: PlaybackRestart");
            false
        }
        Event::Error(m) => {
            if std::env::var_os("ANIMERUNE_DEBUG").is_some() {
                eprintln!("[player] {m}");
            }
            // mpv refused the load itself (not some later command): no file is coming, so the
            // spinner gives way to the error instead of waiting forever
            if current && p.active && p.load.is_some() && p.awaiting == Some(load) && m.starts_with("loadfile ") {
                p.failed = Some("mpv couldn't open the file".into());
                p.awaiting = None;
                return true;
            }
            false
        }
        _ => false,
    }
}

fn on_eof(s: &mut App) {
    let p = &mut s.play;
    let has_next = p.load.as_ref().is_some_and(|l| l.next.is_some());
    p.shown = true;
    if !has_next {
        // the worker saves the end and answers `PlayEnd`; show the end state at once
        let (t, d) = p.clock();
        p.end = Some(End::Last);
        s.send(Req::PlayEof { time: t, duration: d, to: None });
    } else if p.upnext_cancelled {
        p.end = Some(End::Finished);
    } else if p.upnext_seen {
        advance(s);
    } else {
        p.eof_auto_at = Some(Instant::now() + Duration::from_secs_f64(EOF_COUNTDOWN));
    }
}

/// The next episode, by end-of-file rules (final save first, duplicate EOFs swallowed): the one
/// the up-next card and the end state show.
pub fn advance(s: &mut App) {
    let (t, d) = s.play.clock();
    let to = s.play.load.as_ref().and_then(|l| l.next.as_ref()).map(|e| e.episode_id);
    s.play.awaiting = Some(0);
    s.play.eof_auto_at = None;
    s.play.end = None;
    s.send(Req::PlayEof { time: t, duration: d, to });
}

// ---------------------------------------------------------------------------------- actions --

fn player(s: &App) -> Option<Arc<Player>> {
    s.engine.player.clone()
}

/// Real pointer movement (not a layout change under a still pointer) shows the chrome.
/// Returns true when the view must change.
pub fn pointer_moved(s: &mut App, x: f32, y: f32) -> bool {
    let p = &mut s.play;
    if let Some((lx, ly)) = p.last_xy
        && (lx - x).abs() < 1.5
        && (ly - y).abs() < 1.5
    {
        return false;
    }
    p.last_xy = Some((x, y));
    p.last_move = Instant::now();
    if !p.shown {
        p.shown = true;
        p.chrome.aim(true, true);
        return true;
    }
    false
}

pub fn poke(s: &mut App) {
    s.play.last_move = Instant::now();
    s.play.shown = true;
    s.play.chrome.aim(true, true);
}

fn note(s: &mut App, msg: impl Into<String>) {
    s.play.note = Some((msg.into(), Instant::now()));
    s.play.note_rev += 1;
}

pub fn toggle_pause(s: &mut App) {
    if !s.play.ready() {
        return;
    }
    if let Some(p) = player(s) {
        if s.play.snap.eof && s.play.snap.paused {
            // at the end: play again from the start
            let _ = p.seek_abs(0);
            s.play.end = None;
        }
        let _ = p.toggle_pause();
    }
    poke(s);
}

pub fn seek_rel(s: &mut App, ms: i64) {
    if !s.play.ready() {
        return;
    }
    if let Some(p) = player(s) {
        let _ = p.seek_rel(ms);
        let d = s.play.snap.duration;
        if d > 0.0 {
            let target = ((s.play.time() + ms as f64 / 1000.0) / d).clamp(0.0, 1.0) as f32;
            s.play.pending_seek = Some((target, Instant::now()));
        }
        reopen_end(s, ms < 0);
    }
    // the bubble on that side counts the run up; another way starts a new one
    let now = Instant::now();
    s.play.burst = Some(match s.play.burst {
        Some(b) if (b.ms < 0) == (ms < 0) && now.duration_since(b.at) < BURST_FOR => Burst { ms: b.ms + ms, at: now, id: b.id },
        _ => {
            s.play.burst_n += 1;
            Burst { ms, at: now, id: s.play.burst_n }
        }
    });
    s.play.note = None;
    poke(s);
}

pub fn seek_to(s: &mut App, frac: f32) {
    if !s.play.ready() {
        return;
    }
    let d = s.play.snap.duration;
    if let Some(p) = player(s)
        && d > 0.0
    {
        let _ = p.seek_abs((frac.clamp(0.0, 1.0) as f64 * d * 1000.0) as i64);
        s.play.pending_seek = Some((frac, Instant::now()));
        reopen_end(s, (frac as f64) < 0.98);
    }
    poke(s);
}

/// Seeking back from the end state puts the episode back on screen, playing.
fn reopen_end(s: &mut App, back: bool) {
    if back && s.play.end == Some(End::Finished) {
        s.play.end = None;
        if let Some(p) = player(s) {
            let _ = p.set_pause(false);
        }
    }
    if back {
        s.play.eof_auto_at = None;
    }
}

pub fn set_volume(s: &mut App, v: f64) {
    let v = v.clamp(0.0, 100.0).round();
    s.play.volume = v;
    if let Some(p) = player(s) {
        let _ = p.set_volume(v);
        if s.play.snap.muted && v > 0.0 {
            let _ = p.set_mute(false);
        }
    }
    s.play.vol_save_at = Some(Instant::now() + Duration::from_millis(600));
    note(s, format!("Volume  {v:.0}%"));
    poke(s);
}

pub fn wheel(s: &mut App, dy: f32, precise: bool) {
    if precise {
        s.play.wheel_acc += dy;
        let steps = (s.play.wheel_acc / 40.0).trunc();
        if steps != 0.0 {
            s.play.wheel_acc -= steps * 40.0;
            let v = s.play.volume + steps as f64 * 5.0;
            set_volume(s, v);
        }
    } else if dy != 0.0 {
        let v = s.play.volume + dy.signum() as f64 * 5.0;
        set_volume(s, v);
    }
}

pub fn toggle_mute(s: &mut App) {
    if let Some(p) = player(s) {
        let _ = p.toggle_mute();
        note(s, if s.play.snap.muted { "Sound on" } else { "Muted" });
    }
    poke(s);
}

fn kind_name(kind: TrackKind) -> &'static str {
    if kind == TrackKind::Audio { "Audio" } else { "Subtitles" }
}

pub fn set_track(s: &mut App, kind: TrackKind, id: Option<i64>) {
    if let Some(p) = player(s) {
        let _ = p.set_track(kind, id);
        remember(s, kind, id);
    }
    s.play.menu = None;
    poke(s);
}

pub fn cycle_track(s: &mut App, kind: TrackKind) {
    if !s.play.ready() {
        return;
    }
    if let Some(p) = player(s) {
        match p.cycle_track(kind) {
            Ok(id) if s.play.snap.tracks_of(kind).next().is_some() => remember(s, kind, id),
            Ok(_) => note(s, format!("No {} tracks", kind_name(kind).to_lowercase())),
            Err(e) => note(s, e.to_string()),
        }
    }
    poke(s);
}

/// A track as a person names it: the language first ("Japanese"), then what else is known
/// (the release's title, channels, codec).
pub fn track_name(t: &anime_mpv::Track) -> (String, String) {
    let lang = t.lang.as_deref().and_then(|l| {
        Some(match l.to_ascii_lowercase().as_str() {
            "jpn" | "ja" | "jp" => "Japanese",
            "eng" | "en" => "English",
            "spa" | "es" => "Spanish",
            "fre" | "fra" | "fr" => "French",
            "ger" | "deu" | "de" => "German",
            "ita" | "it" => "Italian",
            "por" | "pt" => "Portuguese",
            "rus" | "ru" => "Russian",
            "chi" | "zho" | "zh" => "Chinese",
            "kor" | "ko" => "Korean",
            "ara" | "ar" => "Arabic",
            "und" | "" => return None,
            _ => return Some(l.to_string()),
        }.to_string())
    });
    let title = t.title.clone().filter(|x| !x.trim().is_empty());
    let mut rest: Vec<String> = Vec::new();
    let name = match (lang, title) {
        (Some(l), Some(ti)) => {
            rest.push(ti);
            l
        }
        (Some(l), None) => l,
        (None, Some(ti)) => ti,
        (None, None) => format!("Track {}", t.id),
    };
    if let Some(c) = t.channels.filter(|_| t.kind == TrackKind::Audio) {
        rest.push(match c {
            1 => "mono".into(),
            2 => "stereo".into(),
            6 => "5.1".into(),
            8 => "7.1".into(),
            n => format!("{n} ch"),
        });
    }
    if let Some(c) = &t.codec {
        rest.push(c.to_uppercase());
    }
    (name, rest.join("  ·  "))
}

fn remember(s: &mut App, kind: TrackKind, id: Option<i64>) {
    let t = id.and_then(|id| s.play.snap.tracks_of(kind).find(|t| t.id == id).cloned());
    let label = t.as_ref().map(|t| track_name(t).0).unwrap_or_else(|| "Off".into());
    let pref = Pref { off: t.is_none(), lang: t.as_ref().and_then(|t| t.lang.clone()), title: t.as_ref().and_then(|t| t.title.clone()) };
    s.play.prefs[if kind == TrackKind::Audio { 0 } else { 1 }] = Some(pref);
    note(s, format!("{}  ·  {label}", kind_name(kind)));
}

/// Carries the session's track choices to the next file: same language and name, else the
/// same language; subtitles off stays off.
fn apply_prefs(s: &mut App, player: &Player) {
    let snap = player.state();
    if snap.tracks.is_empty() {
        return;
    }
    for (i, kind) in [(0usize, TrackKind::Audio), (1, TrackKind::Sub)] {
        let Some(pref) = &s.play.prefs[i] else { continue };
        let current = if kind == TrackKind::Audio { snap.aid } else { snap.sid };
        if pref.off {
            if kind == TrackKind::Sub && current.is_some() {
                let _ = player.set_track(kind, None);
            }
            continue;
        }
        let pick = snap
            .tracks_of(kind)
            .find(|t| t.lang == pref.lang && t.title == pref.title)
            .or_else(|| snap.tracks_of(kind).find(|t| pref.lang.is_some() && t.lang == pref.lang));
        if let Some(t) = pick
            && current != Some(t.id)
        {
            let _ = player.set_track(kind, Some(t.id));
        }
    }
    s.play.prefs_pending = false;
}

pub fn toggle_fullscreen(s: &mut App, tx: &mut Tx) {
    tx.toggle_full_screen();
    s.play.fullscreen = !s.play.fullscreen;
    poke(s);
}

pub fn step(s: &mut App, delta: i64) {
    let Some(l) = &s.play.load else { return };
    let target = if delta < 0 { l.prev.clone() } else { l.next.clone() };
    match target {
        Some(e) => {
            let (t, d) = s.play.clock();
            s.play.awaiting = Some(0);
            s.play.eof_auto_at = None;
            s.play.end = None;
            s.send(Req::PlayStep { to: e.episode_id, time: t, duration: d });
            note(s, format!("{}  E{}", if delta < 0 { "‹  Previous" } else { "Next  ›" }, app::num(e.number)));
        }
        None => note(s, if delta < 0 { "This is the first episode" } else { "This is the last episode" }),
    }
    poke(s);
}

pub fn cancel_up_next(s: &mut App) {
    s.play.upnext_cancelled = true;
    if s.play.eof_auto_at.take().is_some() {
        s.play.end = Some(End::Finished);
    }
    poke(s);
}

/// "Play now" on the up-next card, or "Play next" on the end state.
pub fn play_next(s: &mut App) {
    if s.play.snap.eof || s.play.end.is_some() || s.play.eof_auto_at.is_some() {
        advance(s);
    } else {
        step(s, 1);
    }
}

pub fn watch_again(s: &mut App) {
    if let Some(p) = player(s) {
        let _ = p.seek_abs(0);
        let _ = p.set_pause(false);
    }
    s.play.end = None;
    s.play.upnext_cancelled = false;
    s.play.upnext_seen = false;
    poke(s);
}

pub fn set_render_px(s: &mut App, px: (u32, u32), scale: f32) {
    s.play.scale = scale.max(0.5);
    if px != s.play.px {
        s.play.px = px;
        if let Some(p) = &s.engine.player {
            p.set_render_size(RenderSize::Fit { width: px.0, height: px.1 });
        }
    }
}

/// The player's keys. True when taken.
pub fn on_key(s: &mut App, e: &rune::KeyEvent, tx: &mut Tx) -> bool {
    use rune::Key;
    let big = e.mods.shift;
    match &e.key {
        Key::Text(t) => match t.to_lowercase().as_str() {
            " " | "k" => toggle_pause(s),
            "m" => toggle_mute(s),
            "f" => toggle_fullscreen(s, tx),
            "a" => cycle_track(s, TrackKind::Audio),
            "s" => cycle_track(s, TrackKind::Sub),
            "n" => step(s, 1),
            "p" => step(s, -1),
            "j" => seek_rel(s, -10_000),
            "l" => seek_rel(s, 10_000),
            _ => return false,
        },
        Key::Left => seek_rel(s, if big { -30_000 } else { -5_000 }),
        Key::Right => seek_rel(s, if big { 30_000 } else { 5_000 }),
        Key::Up => {
            let v = s.play.volume + 5.0;
            set_volume(s, v);
        }
        Key::Down => {
            let v = s.play.volume - 5.0;
            set_volume(s, v);
        }
        Key::Escape => {
            if s.play.menu.is_some() {
                s.play.menu = None;
            } else if s.play.fullscreen {
                toggle_fullscreen(s, tx);
            } else {
                leave(s, tx);
            }
        }
        _ => return false,
    }
    true
}

/// A survey of openings and endings against real files (ignored by default).
/// `ENDING_SURVEY_IN` is a JSON list of `{episode_id, season, duration, chapters: [{time, title}]}`
/// from ffprobe. `ENDING_SURVEY_DIR` is the library's data folder, where AniSkip answers are
/// cached. `ENDING_SURVEY_OUT` receives one JSON line per file. Set `ENDING_SURVEY_OFFLINE` to skip
/// AniSkip, or `ENDING_SURVEY_NO_AUDIO` to skip reading listening marks.
#[cfg(test)]
mod survey {
    #[test]
    #[ignore]
    fn survey_endings() {
        let (Ok(input), Ok(dir), Ok(out)) =
            (std::env::var("ENDING_SURVEY_IN"), std::env::var("ENDING_SURVEY_DIR"), std::env::var("ENDING_SURVEY_OUT"))
        else {
            return;
        };
        let files: Vec<serde_json::Value> = serde_json::from_str(&std::fs::read_to_string(input).unwrap()).unwrap();
        let lib = anime_core::Library::open_with(&dir, anime_core::OpenOptions { background_workers: false }).unwrap();
        let offline = std::env::var_os("ENDING_SURVEY_OFFLINE").is_some();
        let no_audio = std::env::var_os("ENDING_SURVEY_NO_AUDIO").is_some();
        let mut lines = Vec::new();
        for f in &files {
            let id = f["episode_id"].as_i64().unwrap();
            let duration = f["duration"].as_f64().unwrap_or(0.0);
            let chapters: Vec<anime_mpv::Chapter> = f["chapters"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|c| anime_mpv::Chapter { time: c["time"].as_f64().unwrap_or(0.0), title: c["title"].as_str().map(str::to_string) })
                .collect();
            let chapter_op = super::intro_window(&chapters, duration);
            let from_chapters = super::ending(&chapters, duration, None);
            // listening's opening and ending, as the player takes them (before AniSkip's)
            let heard = if no_audio { (None, None) } else { lib.audio_marks(id) };
            let audio_op = heard.0.as_ref().filter(|w| anime_core::skip_times::opening_fits(w, duration)).map(|w| (w.start, w.end));
            let from_audio = if from_chapters.is_none() { super::ending(&chapters, duration, heard.1.as_ref()) } else { None };
            let needs_online = (chapter_op.is_none() && audio_op.is_none()) || (from_chapters.is_none() && from_audio.is_none());
            let online_checked = needs_online && duration >= 300.0 && !offline;
            let online = if online_checked {
                let o = lib.online_skip(id);
                // Season 0 never reaches AniSkip. Keep the delay for episodes that can go online.
                if f["season"].as_i64().is_none_or(|season| season >= 1) {
                    std::thread::sleep(std::time::Duration::from_millis(400));
                }
                o
            } else {
                None
            };
            let online_op = online.as_ref().and_then(|o| o.op.as_ref());
            let fitted_op = online_op.filter(|w| anime_core::skip_times::opening_fits(w, duration));
            let opening = chapter_op.or(audio_op).or_else(|| fitted_op.map(|w| (w.start, w.end)));
            let opening_source = match (chapter_op, fitted_op, online_op, online) {
                (Some(_), ..) => "chapters",
                _ if audio_op.is_some() => "listening",
                (_, Some(_), ..) => "aniskip",
                (_, _, Some(_), _) => "aniskip-unfit",
                (_, _, _, Some(_)) => "aniskip-no-op",
                _ => "none",
            };
            let found = from_chapters.or(from_audio).or_else(|| super::ending(&chapters, duration, online.as_ref().and_then(|o| o.ed.as_ref())));
            let source = match (from_chapters, from_audio, found) {
                (Some(_), ..) => "chapters",
                (None, Some(_), _) => "listening",
                (None, None, Some(_)) => "aniskip",
                _ if online.as_ref().is_some_and(|o| o.ed.is_some()) => "aniskip-unfit",
                _ if online.is_some() => "aniskip-no-ed",
                _ => "none",
            };
            lines.push(
                serde_json::json!({
                    "episode_id": id,
                    "opening_source": opening_source,
                    "opening_start": opening.map(|(start, _)| start),
                    "opening_end": opening.map(|(_, end)| end),
                    "aniskip_op": online_op.map(|w| (w.start, w.end, w.timed_on)),
                    "online_checked": online_checked,
                    "source": source,
                    "start": found.map(|e| e.start),
                    "end": found.map(|e| e.end),
                    "after": found.map(|e| format!("{:?}", e.after)),
                    "aniskip_ed": online.as_ref().and_then(|o| o.ed.as_ref()).map(|w| (w.start, w.end, w.timed_on)),
                })
                .to_string(),
            );
        }
        std::fs::write(out, lines.join("\n")).unwrap();
    }
}
