//! **Violet Eclipse**, AnimeRune's 7-second launch intro, rendered live by Rune.
//!
//! A native port of the approved fframes film: the same
//! timings, geometry, palette, typography and score, drawn every frame from Rune's GPU
//! primitives instead of playing a video file. The film's 1920×1080 design is scaled
//! uniformly to fit whatever box it's given and centred on black.
//!
//! ```ignore
//! struct App { intro: anime_intro::Intro, /* … */ }
//!
//! fn view(s: &App, _: &mut rune::Cx<App>) -> rune::El {
//!     if !s.intro.is_finished() { return s.intro.view(); }
//!     // … the library …
//! }
//! fn poll(s: &mut App, clock: f64, tx: &mut rune::Tx) -> bool {
//!     s.intro.tick(clock, tx) // true while the intro needs frames
//! }
//! // AppSpec { fonts: anime_intro::FONTS (plus the app's own), setup: start the intro, … }
//! ```
//!
//! Register [`FONTS`] in the app's `AppSpec::fonts`, call [`Intro::start`] once (from `setup`,
//! or whenever the intro should begin), forward every `poll` to [`Intro::tick`], and show
//! [`Intro::view`] until [`Intro::is_finished`].

mod draw;
mod film;

use std::cell::OnceCell;
use std::path::PathBuf;

use rune::{El, Player, PlayerState, Tx, Waker};

pub use draw::Fit;
pub use film::DURATION;

/// Zen Dots (the wordmark).
pub const ZEN_DOTS: &[u8] = include_bytes!("../assets/ZenDots-Regular.ttf");
/// Zen Kaku Gothic New Bold (the katakana line).
pub const ZEN_KAKU_GOTHIC_NEW_BOLD: &[u8] = include_bytes!("../assets/ZenKakuGothicNew-Bold.ttf");
/// Montserrat Regular (the tagline).
pub const MONTSERRAT: &[u8] = include_bytes!("../assets/Montserrat-Regular.ttf");
/// Every face the intro draws with. Add them to the app's `AppSpec::fonts`.
pub const FONTS: &[&[u8]] = &[ZEN_DOTS, ZEN_KAKU_GOTHIC_NEW_BOLD, MONTSERRAT];

/// The bundled score: `assets/eclipse-score.wav` beside the running exe, else this crate's
/// `assets/` copy (found from `CARGO_MANIFEST_DIR` at run time under `cargo run`, or from the
/// build path in debug builds only, so a release exe carries no build path). An app that ships
/// the score elsewhere passes its own copy to [`Intro::with_score`].
pub fn bundled_score() -> Option<PathBuf> {
    const FILE: &str = "eclipse-score.wav";
    let mut candidates = Vec::new();
    if let Some(dir) = std::env::current_exe().ok().and_then(|e| e.parent().map(|d| d.to_path_buf())) {
        candidates.push(dir.join("assets").join(FILE));
    }
    if let Some(dir) = std::env::var_os("CARGO_MANIFEST_DIR") {
        candidates.push(PathBuf::from(dir).join("assets").join(FILE));
    }
    #[cfg(debug_assertions)]
    candidates.push(PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/assets/eclipse-score.wav")));
    candidates.into_iter().find(|p| p.is_file())
}

/// How long [`Intro::skip`] takes to fade picture and sound to black.
pub const SKIP_FADE: f64 = 0.45;

/// The longest the picture waits at t = 0 for the score to start, so they begin together.
const AUDIO_WAIT: f64 = 0.40;

#[derive(Clone, Copy, Debug, PartialEq)]
enum Phase {
    /// Not started: the view is plain black.
    Idle,
    /// `start` was called; the next `tick` anchors the clock and starts the score.
    Pending,
    /// Playing. `t = clock - anchor`. Until `synced`, the anchor follows the clock (holding the
    /// picture at t = 0) while the score loads.
    Running { anchor: f64, started: f64, synced: bool },
    Finished,
}

/// The intro's state. Cheap to keep around; drop it once finished to release the score.
pub struct Intro {
    phase: Phase,
    t: f64,
    skip_at: Option<f64>,
    muted: bool,
    score: Option<PathBuf>,
    player: Option<Player>,
    waker: Option<Waker>,
    dust: Vec<film::Mote>,
    metrics: OnceCell<draw::Metrics>,
}

impl Default for Intro {
    fn default() -> Self {
        Self::new()
    }
}

impl std::fmt::Debug for Intro {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Intro").field("phase", &self.phase).field("t", &self.t).field("muted", &self.muted).finish()
    }
}

impl Intro {
    /// An intro with the bundled score ([`bundled_score`]), silent when it can't be found.
    pub fn new() -> Self {
        Self::with_score(bundled_score())
    }

    /// An intro that plays `score` (a wav, or anything `rune::Player::audio` opens), or no
    /// sound with `None`. The file starts opening now, so it's ready by [`Self::start`].
    pub fn with_score(score: Option<PathBuf>) -> Self {
        let mut intro = Intro {
            phase: Phase::Idle,
            t: 0.0,
            skip_at: None,
            muted: false,
            score,
            player: None,
            waker: None,
            dust: film::motes(),
            metrics: OnceCell::new(),
        };
        intro.open_score();
        intro
    }

    /// Plays without sound (builder form of [`Self::set_muted`]).
    pub fn muted(mut self, muted: bool) -> Self {
        self.set_muted(muted);
        self
    }

    /// Mute or unmute the score. Muting mid-intro silences it at once; the picture carries on.
    pub fn set_muted(&mut self, muted: bool) {
        self.muted = muted;
        if let Some(p) = &self.player {
            p.set_muted(muted);
        }
    }

    pub fn is_muted(&self) -> bool {
        self.muted
    }

    fn open_score(&mut self) {
        // Headless tooling runs (`--snap`, `--frames`) have no sound; keep them deterministic.
        if self.player.is_some() || rune::tooling::headless_run().is_some() {
            return;
        }
        if let Some(path) = &self.score
            && path.exists()
        {
            let p = Player::audio(path.clone());
            if let Some(w) = &self.waker {
                p.set_waker(w.clone());
            }
            self.player = Some(p);
        }
    }

    /// Starts the intro: the clock anchors and the score starts on the next [`Self::tick`].
    /// `waker` (the app's `setup` waker) lets the score's state changes wake the loop.
    /// Starting again restarts from the beginning.
    pub fn start(&mut self, waker: Option<Waker>) {
        if let Some(w) = waker {
            if let Some(p) = &self.player {
                p.set_waker(w.clone());
            }
            self.waker = Some(w);
        }
        if let Some(p) = &self.player {
            p.pause();
            p.seek(0.0);
            p.set_volume(1.0);
        }
        self.t = 0.0;
        self.skip_at = None;
        self.phase = Phase::Pending;
    }

    /// Restarts from the beginning (as `start` with the waker it already has).
    pub fn restart(&mut self) {
        self.open_score();
        self.start(None);
    }

    /// Ends the intro gracefully: picture and score fade to black over [`SKIP_FADE`] seconds.
    pub fn skip(&mut self) {
        match self.phase {
            Phase::Running { .. } if self.skip_at.is_none() => self.skip_at = Some(self.t),
            Phase::Idle | Phase::Pending => self.finish(),
            _ => {}
        }
    }

    fn finish(&mut self) {
        if let Some(p) = &self.player {
            p.pause();
        }
        self.phase = Phase::Finished;
    }

    /// True once the film has played out (or a skip has faded out).
    pub fn is_finished(&self) -> bool {
        self.phase == Phase::Finished
    }

    /// True between `start` and the end.
    pub fn is_running(&self) -> bool {
        matches!(self.phase, Phase::Pending | Phase::Running { .. })
    }

    /// The film time on screen, in seconds.
    pub fn time(&self) -> f64 {
        self.t
    }

    /// The score's player state and position, when it has one (for diagnostics).
    pub fn audio(&self) -> Option<(PlayerState, f64)> {
        self.player.as_ref().map(|p| (p.state(), p.time()))
    }

    /// Advance to the runtime's `clock` (the `poll` argument). Returns true while the intro's
    /// picture changed (the app's `poll` can return it), asks Rune for the next frame while it
    /// plays (`wake_after(0)`), and lands this frame's changes at once.
    pub fn tick(&mut self, clock: f64, tx: &mut Tx) -> bool {
        let headless = rune::tooling::headless_run().is_some();
        match self.phase {
            Phase::Idle | Phase::Finished => return false,
            Phase::Pending => {
                let play = !self.muted && self.player.is_some() && !headless;
                if let Some(p) = &self.player
                    && play
                {
                    p.play();
                }
                // headless runs share the virtual clock with the film, so `--snap --at 5.6`
                // shows the film at 5.6 s
                let anchor = if headless { 0.0 } else { clock };
                self.phase = Phase::Running { anchor, started: clock, synced: !play };
            }
            Phase::Running { anchor, started, synced: false } => {
                let mut next = (anchor, false);
                match self.player.as_ref().map(|p| p.state()) {
                    Some(PlayerState::Playing) => {
                        let at = self.player.as_ref().map_or(0.0, |p| p.time());
                        if at > 0.0 {
                            next = (clock - at, true);
                        } else {
                            next.0 = clock;
                        }
                    }
                    Some(PlayerState::Failed(_)) | Some(PlayerState::Ended) | None => next.1 = true,
                    _ => next.0 = clock,
                }
                if !next.1 && clock - started > AUDIO_WAIT {
                    // the score is late: let the picture go and let the sound catch up
                    next = (started + AUDIO_WAIT, true);
                }
                self.phase = Phase::Running { anchor: next.0, started, synced: next.1 };
            }
            Phase::Running { .. } => {}
        }
        let Phase::Running { anchor, .. } = self.phase else { return false };
        self.t = (clock - anchor).max(0.0);
        if let Some(s) = self.skip_at {
            let fade = 1.0 - ((self.t - s) / SKIP_FADE).clamp(0.0, 1.0);
            if let Some(p) = &self.player {
                p.set_volume((fade * fade) as f32);
            }
            if fade <= 0.0 {
                self.finish();
            }
        } else if self.t >= film::DURATION as f64 {
            self.finish();
        }
        tx.instant();
        // ask for the next frame: the window keeps drawing at the display's pace while the
        // intro plays, and rests once it ends
        if self.phase != Phase::Finished {
            tx.wake_after(std::time::Duration::ZERO);
        }
        true
    }

    fn skip_fade(&self) -> f32 {
        match self.skip_at {
            Some(s) => {
                let x = ((self.t - s) / SKIP_FADE).clamp(0.0, 1.0) as f32;
                // ease out of the picture: quick at first, gentle into black
                1.0 - x * (2.0 - x)
            }
            None => 1.0,
        }
    }

    /// The intro at its current moment, filling its parent (a full-window element): the film
    /// scaled to fit and centred on black. Before `start` and after the end it is plain black.
    pub fn view(&self) -> El {
        let fit = rune::memo::layout_size("anime-intro").map(|[w, h]| Fit::new(w, h));
        let content = match (fit, self.phase) {
            (Some(fit), Phase::Running { .. }) => {
                let metrics = self.metrics.get_or_init(draw::Metrics::measure);
                Some(draw::frame(self.t as f32, fit, metrics, &self.dust))
            }
            _ => None,
        };
        draw::root(fit, content, self.skip_fade())
    }

    /// The film at an arbitrary time `t` filling a `w × h` box, for stills and tests.
    pub fn view_at(&self, t: f32, w: f32, h: f32) -> El {
        let fit = Fit::new(w, h);
        let metrics = self.metrics.get_or_init(draw::Metrics::measure);
        draw::root(Some(fit), Some(draw::frame(t, fit, metrics, &self.dust)), 1.0)
    }
}
