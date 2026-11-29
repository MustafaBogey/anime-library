//! A Rune window playing files through `anime_mpv::Player`, with a status line.
//!
//! `cargo run --release --example play -- "E:\Anime\...\episode.mkv" ["second.mkv" ...]`
//!
//! Keys: space pause · ←/→ seek 5 s (shift: 30 s) · ↑/↓ volume · m mute · a audio track ·
//! s subtitle track (includes off) · f fullscreen · n next file · x stop · r render size mode ·
//! [ / ] chapter · Esc leaves fullscreen.
//!
//! `--auto` runs a scripted check (tracks, seeks, stop, next file) and quits; `--quit-after N`
//! quits after N seconds; `--still S` opens the first file paused at S seconds through
//! `Player::preload` (one drawn frame, for comparing render paths); `--from S` plays the first
//! file from S seconds (Rune keeps `--start` for itself); `--fullscreen` starts so. Every
//! second a line goes to stderr: the render path, frame rate against the container rate, drops,
//! CPU and the longest `poll` since the last line.

#[path = "common/winproc.rs"]
mod winproc;

use anime_mpv::{EndReason, Event, Player, RenderSize, Snapshot, TrackKind};
use rune::tok::{TextStyle, motion};
use rune::{AppSpec, Color, Cursor, Cx, El, Key, KeyEvent, NativeSurface, SurfaceFit, Tx, Waker, col, el, oklch, oklcha, row, text};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

#[derive(Clone, Copy, PartialEq)]
enum SizeMode {
    Native,
    Fit,
    Upscale,
}

struct Play {
    surface: NativeSurface,
    player: Arc<Player>,
    files: Vec<String>,
    index: usize,
    s: Arc<Snapshot>,
    /// The video element's size in physical pixels.
    px: (u32, u32),
    mode: SizeMode,
    last_move: Instant,
    shown: bool,
    note: Option<(String, Instant)>,
    meter: Meter,
    auto: Option<Auto>,
    quit_at: Option<Instant>,
    still: Option<f64>,
    start: f64,
    /// `--still`: the controls hide while paused too, so the frame shows whole.
    bare: bool,
    fullscreen: bool,
}

struct Meter {
    mark: Instant,
    frames: u64,
    drops: i64,
    cpu: winproc::CpuMeter,
    poll_max: Duration,
    fps: f64,
    cpu_pct: f64,
    /// CPU seconds and wall time since the first stat line with frames, for a long average.
    since: Option<(Instant, f64)>,
}

struct Auto {
    start: Instant,
    step: usize,
}

fn violet() -> Color {
    oklch(0.66, 0.21, 302.0)
}

fn dll() -> PathBuf {
    anime_mpv::find_dll().unwrap_or_else(|| concat!(env!("CARGO_MANIFEST_DIR"), "/../../bin/libmpv-2.dll").into())
}

fn state() -> Play {
    let mut files = Vec::new();
    let (mut auto, mut quit_after, mut mode) = (false, None, SizeMode::Fit);
    let (mut still, mut fullscreen, mut start) = (None, false, 0.0);
    let mut args = rune::extra_args().iter();
    while let Some(a) = args.next() {
        match a.as_str() {
            "--auto" => auto = true,
            "--quit-after" => quit_after = args.next().and_then(|n| n.parse::<f64>().ok()),
            "--still" => still = args.next().and_then(|n| n.parse::<f64>().ok()),
            "--fullscreen" => fullscreen = true,
            "--from" => start = args.next().and_then(|n| n.parse::<f64>().ok()).unwrap_or(0.0),
            "--mode" => {
                mode = match args.next().map(String::as_str) {
                    Some("native") => SizeMode::Native,
                    Some("upscale") => SizeMode::Upscale,
                    _ => SizeMode::Fit,
                }
            }
            _ => files.push(a.clone()),
        }
    }
    let player = Player::new(dll()).unwrap_or_else(|e| panic!("mpv: {e}"));
    let now = Instant::now();
    Play {
        surface: NativeSurface::new(),
        s: player.state(),
        player,
        files,
        index: 0,
        px: (0, 0),
        mode,
        last_move: now,
        shown: true,
        note: None,
        meter: Meter { mark: now, frames: 0, drops: 0, cpu: winproc::CpuMeter::new(), poll_max: Duration::ZERO, fps: 0.0, cpu_pct: 0.0, since: None },
        auto: auto.then_some(Auto { start: now, step: 0 }),
        quit_at: quit_after.map(|s| now + Duration::from_secs_f64(s)),
        bare: still.is_some(),
        still,
        start,
        fullscreen,
    }
}

fn setup(s: &mut Play, waker: Waker) {
    s.surface.set_waker(waker.clone());
    s.player.set_waker(waker);
    s.player.attach(s.surface.clone());
    s.player.set_event_callback(|e| match e {
        Event::Progress { .. } | Event::TracksChanged(_) => {}
        e => eprintln!("event {e:?}"),
    });
    apply_size(s);
    if let Some(f) = s.files.first().cloned() {
        load(s, 0, &f);
    }
}

fn load(s: &mut Play, index: usize, file: &str) {
    s.index = index;
    let r = match s.still.take() {
        Some(at) => s.player.preload(file, (at * 1000.0) as i64),
        None => s.player.load(file, (std::mem::take(&mut s.start) * 1000.0) as i64),
    };
    if let Err(e) = r {
        eprintln!("load: {e}");
    }
}

fn apply_size(s: &Play) {
    let (width, height) = s.px;
    s.player.set_render_size(match s.mode {
        SizeMode::Native => RenderSize::Native,
        SizeMode::Fit => RenderSize::Fit { width, height },
        SizeMode::Upscale => RenderSize::FitUpscale { width, height },
    });
}

fn note(s: &mut Play, msg: impl Into<String>) {
    let msg = msg.into();
    eprintln!("note {msg}");
    s.note = Some((msg, Instant::now()));
    poke(s);
}

fn track_note(s: &Play, kind: TrackKind, id: Option<i64>) -> String {
    let name = if kind == TrackKind::Audio { "Audio" } else { "Subtitles" };
    match id.and_then(|id| s.s.tracks_of(kind).find(|t| t.id == id)) {
        Some(t) => format!("{name}: {}", t.label()),
        None => format!("{name}: off"),
    }
}

fn cycle(s: &mut Play, kind: TrackKind) {
    match s.player.cycle_track(kind) {
        Ok(id) => {
            let msg = track_note(s, kind, id);
            note(s, msg);
        }
        Err(e) => note(s, e.to_string()),
    }
}

fn next_file(s: &mut Play) {
    if s.files.is_empty() {
        return;
    }
    let i = (s.index + 1) % s.files.len();
    let f = s.files[i].clone();
    load(s, i, &f);
    note(s, format!("Loading {}", stem(&f)));
}

fn poll(s: &mut Play, _: f64, tx: &mut Tx) -> bool {
    let t0 = Instant::now();
    let mut changed = false;
    let snap = s.player.state();
    if snap.rev != s.s.rev {
        let shown_time = |x: &Snapshot| (x.time * 4.0) as i64;
        changed = shown_time(&snap) != shown_time(&s.s)
            || snap.paused != s.s.paused
            || snap.volume != s.s.volume
            || snap.muted != s.s.muted
            || snap.aid != s.s.aid
            || snap.sid != s.s.sid
            || snap.duration != s.s.duration
            || snap.loading != s.s.loading
            || snap.idle != s.s.idle
            || snap.ended != s.s.ended;
        s.s = snap;
    }
    for e in s.player.poll_events() {
        match e {
            Event::Ended(EndReason::Eof) => note(s, "End of file"),
            Event::Ended(EndReason::Error(m)) => note(s, format!("Can't play: {m}")),
            Event::Error(m) => note(s, m),
            _ => {}
        }
        changed = true;
    }
    let shown = ((s.s.paused || s.s.idle) && !s.bare) || s.last_move.elapsed() < Duration::from_secs(2);
    if shown != s.shown {
        s.shown = shown;
        changed = true;
    }
    if s.note.as_ref().is_some_and(|(_, at)| at.elapsed() > Duration::from_secs(3)) {
        s.note = None;
        changed = true;
    }
    if let Some(at) = s.quit_at
        && Instant::now() >= at
    {
        s.player.shutdown();
        tx.quit();
    }
    if s.auto.is_some() {
        changed |= auto_step(s, tx);
    }
    if std::mem::take(&mut s.fullscreen) {
        tx.toggle_full_screen();
    }
    // Once a second: measurements.
    let m = &mut s.meter;
    let dt = m.mark.elapsed().as_secs_f64();
    m.poll_max = m.poll_max.max(t0.elapsed());
    if dt >= 1.0 {
        let st = s.player.stats();
        m.fps = (st.frames - m.frames) as f64 / dt;
        m.cpu_pct = m.cpu.sample();
        let drops = s.s.vo_drops + s.s.decoder_drops;
        let (draws, _) = s.surface.counts();
        let (ws, private) = winproc::memory_mib();
        if m.since.is_none() && m.fps > 20.0 {
            m.since = Some((Instant::now(), winproc::cpu_seconds()));
        }
        let avg = m.since.map_or(0.0, |(t, c)| (winproc::cpu_seconds() - c) / t.elapsed().as_secs_f64().max(1e-3) * 100.0);
        eprintln!(
            "stat {} fps {:.2} (source {:.3}) drops +{} total {} · render {}x{} wall {:.1} ms copy {:.2} ms · cpu {:.1}% (avg {avg:.1}%) · poll max {:.2} ms · draws {} · ws {:.0} MiB private {:.0} MiB · t {:.1}/{:.1}",
            if st.gpu { "gpu" } else { "sw" },
            m.fps,
            s.s.fps,
            drops - m.drops,
            drops,
            st.render_size.0,
            st.render_size.1,
            st.render_ms_avg,
            st.copy_ms_avg,
            m.cpu_pct,
            m.poll_max.as_secs_f64() * 1000.0,
            draws,
            ws,
            private,
            s.s.time,
            s.s.duration
        );
        (m.mark, m.frames, m.drops, m.poll_max) = (Instant::now(), st.frames, drops, Duration::ZERO);
        changed = true;
    }
    tx.wake_after(Duration::from_millis(250));
    changed
}

/// A scripted check: each step runs once its time has come.
fn auto_step(s: &mut Play, tx: &mut Tx) -> bool {
    let Some(a) = &s.auto else { return false };
    let t = a.start.elapsed().as_secs_f64();
    const STEPS: &[f64] = &[6.0, 9.0, 12.0, 15.0, 18.0, 21.0, 24.0, 27.0, 30.0, 34.0, 38.0, 44.0, 47.0, 50.0];
    let step = a.step;
    if step >= STEPS.len() || t < STEPS[step] {
        return false;
    }
    s.auto.as_mut().unwrap().step += 1;
    eprintln!("auto step {step} at {t:.1}s");
    let p = s.player.clone();
    match step {
        0 => {
            poke(s);
            snap(s, "a-playing");
        }
        1 => {
            let first = s.s.tracks_of(TrackKind::Sub).last().map(|t| t.id);
            let _ = p.set_track(TrackKind::Sub, first);
            let msg = track_note(s, TrackKind::Sub, first);
            note(s, msg);
        }
        2 => cycle(s, TrackKind::Audio),
        3 => {
            let _ = p.seek_abs(600_000);
            note(s, "Seek to 10:00");
        }
        4 => {
            poke(s);
            snap(s, "b-after-seek");
        }
        5 => {
            let _ = p.set_track(TrackKind::Sub, None);
            note(s, "Subtitles: off");
        }
        6 => snap(s, "c-subs-off"),
        7 => {
            let _ = p.stop();
            note(s, "Stopped");
        }
        8 => next_file(s),
        9 => {
            let first = s.s.tracks_of(TrackKind::Sub).next().map(|t| t.id);
            let _ = p.set_track(TrackKind::Sub, first);
            poke(s);
            snap(s, "d-second-file");
        }
        10 => cycle(s, TrackKind::Audio),
        11 => {
            s.mode = SizeMode::Upscale;
            apply_size(s);
            note(s, "Render: fit + upscale");
        }
        12 => snap(s, "e-upscale"),
        _ => {
            s.player.shutdown();
            tx.quit();
        }
    }
    true
}

/// Asks the outside world to capture the window (the measuring script watches for this line).
fn snap(s: &Play, name: &str) {
    eprintln!("snap {name} t={:.1} aid={:?} sid={:?} render={:?}", s.s.time, s.s.aid, s.s.sid, s.player.stats().render_size);
}

fn poke(s: &mut Play) {
    s.last_move = Instant::now();
    s.shown = true;
}

fn toggle(s: &mut Play) {
    let _ = s.player.toggle_pause();
    poke(s);
}

fn on_key(s: &mut Play, event: &KeyEvent, tx: &mut Tx) -> bool {
    let p = s.player.clone();
    let big = event.mods.shift;
    match &event.key {
        Key::Text(t) => match t.to_lowercase().as_str() {
            " " => toggle(s),
            "a" => cycle(s, TrackKind::Audio),
            "s" => cycle(s, TrackKind::Sub),
            "f" => tx.toggle_full_screen(),
            "m" => {
                let _ = p.toggle_mute();
                let m = if s.s.muted { "Unmuted" } else { "Muted" };
                note(s, m);
            }
            "n" => next_file(s),
            "x" => {
                let _ = p.stop();
                note(s, "Stopped");
            }
            "r" => {
                s.mode = match s.mode {
                    SizeMode::Native => SizeMode::Fit,
                    SizeMode::Fit => SizeMode::Upscale,
                    SizeMode::Upscale => SizeMode::Native,
                };
                apply_size(s);
                let m = match s.mode {
                    SizeMode::Native => "Render: native",
                    SizeMode::Fit => "Render: fit (≤ native)",
                    SizeMode::Upscale => "Render: fit + upscale",
                };
                note(s, m);
            }
            "[" => {
                let _ = p.add_chapter(-1);
            }
            "]" => {
                let _ = p.add_chapter(1);
            }
            _ => return false,
        },
        Key::Left => {
            let _ = p.seek_rel(if big { -30_000 } else { -5_000 });
        }
        Key::Right => {
            let _ = p.seek_rel(if big { 30_000 } else { 5_000 });
        }
        Key::Up => {
            let _ = p.add_volume(5.0);
            let v = (s.s.volume + 5.0).min(130.0);
            note(s, format!("Volume {v:.0}"));
        }
        Key::Down => {
            let _ = p.add_volume(-5.0);
            let v = (s.s.volume - 5.0).max(0.0);
            note(s, format!("Volume {v:.0}"));
        }
        Key::Escape => tx.toggle_full_screen(),
        _ => return false,
    }
    poke(s);
    true
}

fn clock(t: f64) -> String {
    let t = t.max(0.0) as u64;
    format!("{}:{:02}:{:02}", t / 3600, t / 60 % 60, t % 60)
}

fn stem(p: &str) -> String {
    Path::new(p).file_stem().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

fn status(s: &Play) -> String {
    let st = &s.s;
    if st.idle {
        return "stopped · n: next file".into();
    }
    let lang = |kind: TrackKind| {
        st.current(kind).map(|t| t.lang.clone().or(t.title.clone()).unwrap_or_else(|| format!("#{}", t.id))).unwrap_or_else(|| "off".into())
    };
    let chapter = match (st.chapter, st.chapters.len()) {
        (Some(c), n) if n > 0 => format!(" · ch {}/{n}", c + 1),
        _ => String::new(),
    };
    format!(
        "{} / {}  ·  audio {}  ·  subs {}  ·  vol {:.0}{}{chapter}  ·  {:.1} fps",
        clock(st.time),
        clock(st.duration),
        lang(TrackKind::Audio),
        lang(TrackKind::Sub),
        st.volume,
        if st.muted { " (muted)" } else { "" },
        s.meter.fps,
    )
}

fn bar(s: &Play) -> El {
    let v = violet();
    let st = &s.s;
    let frac = if st.duration > 0.0 { (st.time / st.duration).clamp(0.0, 1.0) as f32 } else { 0.0 };
    let name = st.media_title.as_deref().map(str::to_string).or(st.path.as_deref().map(stem)).unwrap_or_else(|| "AnimeRune".into());
    let play = el()
        .key("play")
        .size(44.0, 44.0)
        .radius(22.0)
        .center()
        .fill(v)
        .shadow(0.0, 18.0, v.alpha(0.55))
        .press_scale(0.92)
        .motion(motion::SNAPPY)
        .on_press(toggle)
        .child(text(if st.paused || st.idle { "▶" } else { "❚❚" }).font(TextStyle::new(15.0, 700.0)).color(Color::WHITE));
    let track = el()
        .key("track")
        .w_full()
        .h(4.0)
        .radius(2.0)
        .fill(Color::WHITE.alpha(0.16))
        .child(el().key("fill").w_frac(frac).h(4.0).radius(2.0).fill(v).shadow(0.0, 10.0, v.alpha(0.8)));
    let info = col()
        .grow(1.0)
        .gap(9.0)
        .child(
            row()
                .w_full()
                .justify_between()
                .gap(16.0)
                .child(text(name).font(TextStyle::new(14.0, 600.0)).color(Color::WHITE).truncate())
                .child(text(status(s)).font(TextStyle::new(12.5, 500.0).mono()).color(Color::WHITE.alpha(0.7))),
        )
        .child(track);
    row()
        .key("bar")
        .pin(Some(28.0), None, Some(28.0), Some(if s.shown { 28.0 } else { -120.0 }))
        .h(80.0)
        .px(18.0)
        .gap(18.0)
        .items_center()
        .radius(24.0)
        .backdrop_blur(22.0)
        .fill(oklcha(0.16, 0.06, 300.0, 0.42))
        .border(1.0, v.alpha(0.38))
        .shadow(14.0, 48.0, Color::BLACK.alpha(0.55))
        .opacity(if s.shown { 1.0 } else { 0.0 })
        .motion(motion::CALM)
        .child(play)
        .child(info)
}

fn toast(s: &Play) -> Option<El> {
    let (msg, _) = s.note.as_ref()?;
    Some(
        el().key("toast")
            .pin(None, Some(28.0), Some(28.0), None)
            .px(16.0)
            .py(10.0)
            .radius(14.0)
            .backdrop_blur(18.0)
            .fill(oklcha(0.16, 0.06, 300.0, 0.5))
            .border(1.0, violet().alpha(0.38))
            .child(text(msg.clone()).font(TextStyle::new(13.0, 600.0)).color(Color::WHITE)),
    )
}

fn view(s: &Play, cx: &mut Cx<Play>) -> El {
    let scale = cx.env().scale;
    let video = el()
        .key("video")
        .w_full()
        .h_full()
        .native_surface(&s.surface, SurfaceFit::Fit)
        .on_press(toggle)
        .on_layout(move |s: &mut Play, r| {
            let px = ((r[2] * scale).round() as u32, (r[3] * scale).round() as u32);
            if px != s.px {
                s.px = px;
                apply_size(s);
            }
        });
    let mut root = el()
        .key("root")
        .w_full()
        .h_full()
        .fill(Color::BLACK)
        .cursor(if s.shown { Cursor::Default } else { Cursor::Hidden })
        .on_pointer_move(|s: &mut Play, _| poke(s))
        .child(video)
        .child(bar(s));
    if let Some(t) = toast(s) {
        root = root.child(t);
    }
    root
}

fn on_close(s: &mut Play, _: &mut Tx) {
    // Pause → render thread joined → render context freed → events joined → destroy.
    let last = s.player.shutdown();
    eprintln!("closed at t={:.1}s", last.time);
}

fn main() {
    let spec = AppSpec { setup: Some(setup), poll: Some(poll), on_key: Some(on_key), ..AppSpec::new("AnimeRune · anime-mpv", (1280.0, 760.0), state, view) };
    rune::App::new(spec).on_close(on_close).run();
}
