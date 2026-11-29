//! The play-start timeline, for measuring (off unless `ANIMERUNE_TIMING` is set): each mark is the
//! time since the last Play press, appended to `%TEMP%\animerune-timing.log`. Marks come from the
//! UI thread (`playback.rs`) and the store worker (`data.rs`), so the clock is a shared static.

use std::io::Write;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

static T0: Mutex<Option<Instant>> = Mutex::new(None);

fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("ANIMERUNE_TIMING").is_some())
}

fn write(line: &str) {
    let path = std::env::temp_dir().join("animerune-timing.log");
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
        let _ = writeln!(f, "{line}");
    }
}

/// A Play press: the timeline restarts here.
pub fn begin(what: &str) {
    if !on() {
        return;
    }
    *T0.lock().unwrap() = Some(Instant::now());
    write(&format!("---- {what}"));
}

/// One step, in ms since the press.
pub fn mark(what: &str) {
    if !on() {
        return;
    }
    if let Some(t0) = *T0.lock().unwrap() {
        write(&format!("{:8.1} ms  {what}", t0.elapsed().as_secs_f64() * 1000.0));
    }
}

/// A line outside any press's timeline (a preload starting or stopping).
pub fn note(what: &str) {
    if on() {
        write(&format!("     ··· {what}"));
    }
}

/// While playing, at most every 10 s: the render path, frame rate and drop counts, to compare
/// render paths over a long play.
pub fn playback(player: &anime_mpv::Player) {
    if !on() {
        return;
    }
    static LAST: Mutex<Option<(Instant, u64)>> = Mutex::new(None);
    let st = player.stats();
    let mut last = LAST.lock().unwrap();
    let now = Instant::now();
    match *last {
        Some((t, frames)) if now.duration_since(t).as_secs_f64() >= 10.0 => {
            let s = player.state();
            let fps = st.frames.saturating_sub(frames) as f64 / now.duration_since(t).as_secs_f64();
            write(&format!(
                "     ··· stats {} {}x{} fps {fps:.2} (source {:.3}) drops vo {} decoder {} · render {:.1} ms copy {:.2} ms · t {:.0}s",
                if st.gpu { "gpu" } else { "sw" },
                st.render_size.0,
                st.render_size.1,
                s.fps,
                s.vo_drops,
                s.decoder_drops,
                st.render_ms_avg,
                st.copy_ms_avg,
                s.time
            ));
            *last = Some((now, st.frames));
        }
        Some(_) => {}
        None => *last = Some((now, st.frames)),
    }
}

static ARMED: Mutex<Option<String>> = Mutex::new(None);
static ANY_ARMED: AtomicBool = AtomicBool::new(false);

/// The next presented frame is the one that shows `what` (the first video frame on screen):
/// [`presented`] marks it.
pub fn arm_present(what: &str) {
    if on() {
        *ARMED.lock().unwrap() = Some(what.to_string());
        ANY_ARMED.store(true, Ordering::Release);
    }
}

/// From the window's frame hook: a frame was presented.
pub fn presented() {
    if !ANY_ARMED.swap(false, Ordering::AcqRel) {
        return;
    }
    if let Some(what) = ARMED.lock().unwrap().take() {
        mark(&format!("frame: presented, {what}"));
    }
}

/// Once, a few seconds after launch: Rune's launch marks (window made, first frame painted on
/// the CPU or waiting for the GPU, GPU device, first presented frame), in ms from the first.
pub fn launch_marks_once() {
    use std::sync::atomic::{AtomicBool, Ordering};
    static DONE: AtomicBool = AtomicBool::new(false);
    static FIRST_POLL: OnceLock<Instant> = OnceLock::new();
    if !on() || DONE.load(Ordering::Relaxed) {
        return;
    }
    if FIRST_POLL.get_or_init(Instant::now).elapsed().as_secs_f64() < 4.0 {
        return;
    }
    DONE.store(true, Ordering::Relaxed);
    let marks = rune::marks::marks();
    let Some(t0) = marks.first().map(|m| m.1) else { return };
    write("---- launch (rune marks)");
    for (name, at) in marks {
        write(&format!("{:8.1} ms  {name}", (at - t0).as_secs_f64() * 1000.0));
    }
}
