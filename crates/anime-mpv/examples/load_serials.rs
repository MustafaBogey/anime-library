//! Headless check that events carry their own load's serial, against the real libmpv.
//!
//! `cargo run --example load_serials -- <a video file>`
//!
//! Loads the file, loads it again at once, then loads a missing file, and prints every tagged
//! event. Expect: the second load's `FileLoaded` tagged with the second serial (never the first),
//! and the missing file's `Ended(Error)` tagged with its own serial.

use anime_mpv::{EndReason, Event, Player};
use std::time::{Duration, Instant};

fn main() {
    let file = std::env::args().nth(1).expect("usage: load_serials <video file>");
    let dll = anime_mpv::find_dll()
        .or_else(|| {
            let dev = std::path::PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/../../bin/libmpv-2.dll"));
            dev.is_file().then_some(dev)
        })
        .expect("libmpv-2.dll");
    let p = Player::new(&dll).expect("player");
    p.set_volume(0.0).unwrap();
    /// Events with the load serial they belong to.
    type Seen = [(u64, Event)];
    fn drain(p: &Player, seen: &mut Vec<(u64, Event)>, secs: f64, until: &dyn Fn(&Seen) -> bool) {
        let t0 = Instant::now();
        while t0.elapsed().as_secs_f64() < secs {
            for (n, e) in p.poll_tagged_events() {
                if !matches!(e, Event::Progress { .. } | Event::TracksChanged(_)) {
                    println!("  load {n}: {e:?}");
                }
                seen.push((n, e));
            }
            if until(seen) {
                return;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }
    let mut seen: Vec<(u64, Event)> = Vec::new();
    let a = p.load(&file, 30_000).unwrap();
    let b = p.load(&file, 60_000).unwrap();
    println!("loads {a} and {b} issued");
    drain(&p, &mut seen, 10.0, &|s| s.iter().any(|(n, e)| *n == b && matches!(e, Event::PlaybackRestart)));
    let loaded: Vec<u64> = seen.iter().filter(|(_, e)| matches!(e, Event::FileLoaded { .. })).map(|(n, _)| *n).collect();
    println!("FileLoaded tags: {loaded:?}");
    let ok1 = !loaded.is_empty() && loaded.iter().all(|&n| n == b);
    seen.clear();
    let c = p.load(r"Z:\no\such\file.mkv", 0).unwrap();
    drain(&p, &mut seen, 10.0, &|s| s.iter().any(|(_, e)| matches!(e, Event::Ended(EndReason::Error(_)))));
    let err: Vec<u64> = seen.iter().filter(|(_, e)| matches!(e, Event::Ended(EndReason::Error(_)))).map(|(n, _)| *n).collect();
    println!("Ended(Error) tags: {err:?} (load {c})");
    let ok2 = err == vec![c];
    p.shutdown();
    println!("{}", if ok1 && ok2 { "PASS" } else { "FAIL" });
    std::process::exit(if ok1 && ok2 { 0 } else { 1 });
}
