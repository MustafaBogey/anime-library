//! Headless verification: no window, frames go to a NativeSurface nobody draws.
//!
//! `cargo run --release --example soak -- <file A> <file B> [cycles]`
//!
//! Checks resume-on-load, frame rate against the container rate, track listing and switching,
//! absolute and relative seeks, EOF detection, load → stop → load cycles (memory per cycle) and
//! the cost of `Player::state()` on the calling thread.

#[path = "common/winproc.rs"]
mod winproc;

use anime_mpv::{EndReason, Event, Player, RenderSize, Snapshot, TrackKind};
use std::sync::Arc;
use std::time::{Duration, Instant};

fn wait(p: &Player, what: &str, secs: f64, pred: impl Fn(&Snapshot) -> bool) -> Arc<Snapshot> {
    let t0 = Instant::now();
    loop {
        let s = p.state();
        if pred(&s) {
            println!("  ok   {what} ({:.0} ms)", t0.elapsed().as_secs_f64() * 1000.0);
            return s;
        }
        if t0.elapsed().as_secs_f64() > secs {
            println!("  FAIL {what}: timed out; state t={:.2} loading={} idle={} aid={:?} sid={:?}", s.time, s.loading, s.idle, s.aid, s.sid);
            return s;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn measure(p: &Player, secs: f64) {
    let s0 = p.state();
    let f0 = p.stats().frames;
    let mut cpu = winproc::CpuMeter::new();
    let t0 = Instant::now();
    std::thread::sleep(Duration::from_secs_f64(secs));
    let dt = t0.elapsed().as_secs_f64();
    let (s1, st) = (p.state(), p.stats());
    let fps = (st.frames - f0) as f64 / dt;
    println!(
        "  fps {fps:.2} (container {:.3}) · vo drops {} decoder drops {} · render {:.2} ms wall, copy {:.2} ms, at {}x{} · cpu {:.1}% of one core · clock advanced {:.2}s in {dt:.2}s",
        s1.fps,
        s1.vo_drops - s0.vo_drops,
        s1.decoder_drops - s0.decoder_drops,
        st.render_ms_avg,
        st.copy_ms_avg,
        st.render_size.0,
        st.render_size.1,
        cpu.sample(),
        s1.time - s0.time,
    );
}

fn print_tracks(s: &Snapshot) {
    for t in s.tracks.iter() {
        println!("    {:?} #{} {}{}", t.kind, t.id, t.label(), if t.selected { "  [selected]" } else { "" });
    }
    println!("    aid={:?} sid={:?} video={:?} chapters={}", s.aid, s.sid, s.video_size, s.chapters.len());
}

fn exercise_tracks(p: &Player) {
    let s = p.state();
    let subs: Vec<i64> = s.tracks_of(TrackKind::Sub).map(|t| t.id).collect();
    let auds: Vec<i64> = s.tracks_of(TrackKind::Audio).map(|t| t.id).collect();
    p.set_track(TrackKind::Sub, None).unwrap();
    wait(p, "subtitles off", 2.0, |s| s.sid.is_none());
    for id in &subs {
        p.set_track(TrackKind::Sub, Some(*id)).unwrap();
        wait(p, &format!("subtitle #{id}"), 2.0, |s| s.sid == Some(*id));
    }
    for id in auds.iter().rev() {
        p.set_track(TrackKind::Audio, Some(*id)).unwrap();
        wait(p, &format!("audio #{id}"), 2.0, |s| s.aid == Some(*id));
    }
    let next = p.cycle_track(TrackKind::Audio).unwrap();
    wait(p, &format!("cycle audio → {next:?}"), 2.0, |s| s.aid == next);
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let (a, b) = (args.first().expect("file A").clone(), args.get(1).expect("file B").clone());
    let cycles: usize = args.get(2).and_then(|c| c.parse().ok()).unwrap_or(10);
    let dll = anime_mpv::find_dll()
        .unwrap_or_else(|| concat!(env!("CARGO_MANIFEST_DIR"), "/../../bin/libmpv-2.dll").into());
    let t0 = Instant::now();
    let p = Player::new(&dll).expect("mpv");
    println!("player up in {:?}", t0.elapsed());
    let surface = rune::NativeSurface::new();
    p.attach(surface.clone());
    let log = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    {
        let log = log.clone();
        p.set_event_callback(move |e| {
            let line = match e {
                Event::Progress { .. } => return,
                Event::TracksChanged(t) => format!("TracksChanged({} tracks)", t.len()),
                e => format!("{e:?}"),
            };
            log.lock().unwrap().push(line);
        });
    }

    println!("\n[1] load A at 60 s");
    p.load(&a, 60_000).unwrap();
    let s = wait(&p, "playing at resume point", 10.0, |s| !s.loading && s.time > 0.0 && !s.tracks.is_empty());
    println!("  started at t={:.2}s, duration {:.1}s", s.time, s.duration);
    wait(&p, "first frame pushed", 5.0, |_| p.stats().frames > 0);
    print_tracks(&p.state());
    measure(&p, 10.0);

    println!("\n[2] tracks");
    exercise_tracks(&p);

    println!("\n[3] seeks");
    p.seek_abs(300_000).unwrap();
    wait(&p, "seek_abs 300 s", 5.0, |s| !s.seeking && (s.time - 300.0).abs() < 1.0);
    p.seek_rel(-10_000).unwrap();
    wait(&p, "seek_rel -10 s", 5.0, |s| !s.seeking && (s.time - 290.0).abs() < 1.5);
    p.set_pause(true).unwrap();
    wait(&p, "paused", 2.0, |s| s.paused);
    let f = p.stats().frames;
    p.seek_rel(30_000).unwrap();
    wait(&p, "paused seek redraws a frame", 5.0, |_| p.stats().frames > f);
    p.set_pause(false).unwrap();
    wait(&p, "resumed", 2.0, |s| !s.paused);

    println!("\n[4] volume / mute");
    p.set_volume(42.0).unwrap();
    wait(&p, "volume 42", 2.0, |s| (s.volume - 42.0).abs() < 0.01);
    p.set_mute(true).unwrap();
    wait(&p, "muted", 2.0, |s| s.muted);
    p.set_mute(false).unwrap();
    wait(&p, "unmuted", 2.0, |s| !s.muted);

    println!("\n[5] render size: Fit 1280x720 then FitUpscale 2560x1440");
    p.set_render_size(RenderSize::Fit { width: 1280, height: 800 });
    std::thread::sleep(Duration::from_millis(500));
    measure(&p, 6.0);
    p.set_render_size(RenderSize::FitUpscale { width: 2560, height: 1440 });
    std::thread::sleep(Duration::from_millis(500));
    measure(&p, 6.0);
    p.set_render_size(RenderSize::Native);

    println!("\n[6] EOF");
    let dur = p.state().duration;
    p.seek_abs(((dur - 3.0) * 1000.0) as i64).unwrap();
    let s = wait(&p, "Ended(Eof) with keep-open", 10.0, |s| s.ended == Some(EndReason::Eof));
    println!("  eof={} paused={} t={:.2}/{:.2}", s.eof, s.paused, s.time, s.duration);

    println!("\n[7] stop, then load B");
    p.stop().unwrap();
    wait(&p, "idle after stop", 3.0, |s| s.idle && s.path.is_none());
    p.load(&b, 0).unwrap();
    wait(&p, "B playing", 10.0, |s| !s.loading && s.time > 0.2 && !s.tracks.is_empty());
    print_tracks(&p.state());
    measure(&p, 8.0);
    exercise_tracks(&p);

    println!("\n[8] {cycles} load → stop cycles (A, B alternating, replace-while-playing every third)");
    let (mut first, mut last) = (None, None);
    for i in 0..cycles {
        let f = if i % 2 == 0 { &a } else { &b };
        p.load(f, 30_000 + i as i64 * 7_000).unwrap();
        let s = wait(&p, &format!("cycle {i} playing"), 10.0, |s| !s.loading && s.time > 1.0);
        if s.loading {
            break;
        }
        std::thread::sleep(Duration::from_millis(700));
        if i % 3 != 2 {
            p.stop().unwrap();
            wait(&p, "  idle", 3.0, |s| s.idle);
        }
        let (ws, private) = winproc::memory_mib();
        println!("    memory after cycle {i}: working set {ws:.0} MiB, private {private:.0} MiB");
        // Compare stopped cycles only: a replace-while-playing one still holds decoder buffers.
        if i % 3 != 2 {
            match first {
                None => first = Some((i, private)),
                Some(_) => last = Some((i, private)),
            }
        }
    }

    if let (Some((i0, m0)), Some((i1, m1))) = (first, last) {
        println!("  private bytes after stop, cycle {i0} → {i1}: {m0:.0} → {m1:.0} MiB ({:+.0})", m1 - m0);
    }

    println!("\n[9] state() cost on the calling thread while playing");
    p.load(&a, 120_000).unwrap();
    wait(&p, "playing", 10.0, |s| !s.loading && s.time > 0.0);
    let (mut worst, mut total, n) = (Duration::ZERO, Duration::ZERO, 200_000);
    for _ in 0..n {
        let t = Instant::now();
        let s = p.state();
        std::hint::black_box(&s);
        let d = t.elapsed();
        worst = worst.max(d);
        total += d;
    }
    println!("  {n} calls: avg {:?}, worst {:?}", total / n, worst);

    println!("\n[10] shutdown while playing");
    let t = Instant::now();
    let last = p.shutdown();
    println!("  shutdown {:?}, last t={:.2}s path={:?}", t.elapsed(), last.time, last.path);
    drop(p);
    println!("  surface cleared: {}", surface.latest().is_none());
    let events = log.lock().unwrap();
    println!("\nevents ({}):", events.len());
    for e in events.iter() {
        println!("  {e}");
    }
}
