//! Plays the Violet Eclipse intro in a window: Space restarts, Esc skips (a quick fade),
//! M toggles the score.
//!
//! ```sh
//! cargo run --release --example preview                       # the window, with sound
//! cargo run --release --example preview -- --snap s.png --at 5.6 --size 1920x1080
//! cargo run --release --example preview -- --native --trace run.jsonl --frames 420
//! ```
//!
//! Headless runs (`--snap`, `--frames`) use Rune's virtual clock, which is the film's clock.
//! `ANIME_INTRO_MUTE=1` plays without sound. `ANIME_INTRO_LOG=1` prints the score's state
//! changes, its drift from the picture, and the frame intervals of each play-through.
//! `ANIME_INTRO_SIZE=1920x1080` sets the window's size in points, and `ANIME_INTRO_QUIT=1`
//! quits when the intro ends (for scripted runs).

use std::time::Instant;

use anime_intro::Intro;
use rune::{AppSpec, Cx, El, Key, KeyEvent, Tx, Waker};

struct State {
    intro: Intro,
    log: Option<Log>,
}

/// Opt-in diagnostics: wall-clock gaps between frames, and the score against the picture.
#[derive(Default)]
struct Log {
    last: Option<Instant>,
    gaps: Vec<f64>,
    audio: String,
    drift: Vec<f64>,
}

impl Log {
    fn frame(&mut self, intro: &Intro) {
        let now = Instant::now();
        if let Some(l) = self.last.replace(now) {
            self.gaps.push(now.duration_since(l).as_secs_f64() * 1000.0);
        }
        if let Some((state, at)) = intro.audio() {
            let s = format!("{state:?}");
            if s != self.audio {
                eprintln!("[intro] t={:.3}s score {s} at {at:.3}s", intro.time());
                self.audio = s;
            }
            if matches!(state, rune::PlayerState::Playing) && intro.time() > 0.2 && intro.time() < 6.8 {
                self.drift.push((at - intro.time()) * 1000.0);
            }
        }
    }
    fn report(&mut self) {
        if self.gaps.is_empty() {
            return;
        }
        let mut g = std::mem::take(&mut self.gaps);
        g.sort_by(|a, b| a.partial_cmp(b).unwrap());
        let pct = |p: f64| g[((g.len() - 1) as f64 * p).round() as usize];
        let long = g.iter().filter(|&&v| v > 16.67 * 1.5).count();
        eprintln!(
            "[intro] {} frames, interval ms p50 {:.2} p95 {:.2} p99 {:.2} max {:.2}, {} over 25 ms",
            g.len() + 1, pct(0.5), pct(0.95), pct(0.99), g[g.len() - 1], long
        );
        if !self.drift.is_empty() {
            let d = std::mem::take(&mut self.drift);
            let mean = d.iter().sum::<f64>() / d.len() as f64;
            let worst = d.iter().fold(0.0_f64, |m, v| m.max(v.abs()));
            eprintln!("[intro] score minus picture: mean {mean:+.1} ms, worst {worst:.1} ms ({} samples)", d.len());
        }
        self.last = None;
    }
}

fn init() -> State {
    let mut intro = Intro::new();
    if std::env::var_os("ANIME_INTRO_MUTE").is_some() {
        intro.set_muted(true);
    }
    intro.start(None);
    State { intro, log: std::env::var_os("ANIME_INTRO_LOG").map(|_| Log::default()) }
}

fn setup(s: &mut State, waker: Waker) {
    s.intro.start(Some(waker));
}

fn view(s: &State, _: &mut Cx<State>) -> El {
    s.intro.view()
}

fn poll(s: &mut State, clock: f64, tx: &mut Tx) -> bool {
    let running = s.intro.tick(clock, tx);
    if let Some(log) = &mut s.log {
        if running {
            log.frame(&s.intro);
        }
        if s.intro.is_finished() {
            log.report();
        }
    }
    if s.intro.is_finished() && std::env::var_os("ANIME_INTRO_QUIT").is_some() {
        tx.quit();
    }
    running
}

fn on_key(s: &mut State, ev: &KeyEvent, _: &mut Tx) -> bool {
    match &ev.key {
        Key::Text(t) if t == " " => s.intro.restart(),
        Key::Escape => s.intro.skip(),
        Key::Text(t) if t.eq_ignore_ascii_case("m") => {
            let m = !s.intro.is_muted();
            s.intro.set_muted(m);
        }
        _ => return false,
    }
    true
}

fn main() {
    let size = std::env::var("ANIME_INTRO_SIZE")
        .ok()
        .and_then(|v| v.split_once('x').and_then(|(w, h)| Some((w.parse().ok()?, h.parse().ok()?))))
        .unwrap_or((1280.0, 720.0));
    let app = rune::App::new(AppSpec {
        fonts: anime_intro::FONTS,
        setup: Some(setup),
        poll: Some(poll),
        on_key: Some(on_key),
        min_size: Some((320.0, 180.0)),
        ..AppSpec::new("Violet Eclipse · AnimeRune intro", size, init, view)
    });
    app.run();
}
