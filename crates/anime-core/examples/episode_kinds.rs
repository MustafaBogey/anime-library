//! Read MyAnimeList's filler / recap markers for a library without the app: the background
//! job's pass (`episode_kinds.rs`), driven directly.
//!
//! ```text
//! cargo run --example episode_kinds -- <data dir> [--max 600]
//! ```
//!
//! Writes only the marker tables (`online_episode_kinds`, `online_kinds_state`); it never
//! rematches, renames or requeues a title (no episode-title sweep runs). Don't run it while the
//! app has the same data dir open: both would fetch.

use std::sync::atomic::AtomicBool;
use std::sync::Arc;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some(dir) = args.first().filter(|a| !a.starts_with("--")) else {
        eprintln!("usage: episode_kinds <data dir> [--max N]");
        std::process::exit(2);
    };
    let max: usize = args
        .iter()
        .position(|a| a == "--max")
        .and_then(|i| args.get(i + 1))
        .and_then(|m| m.parse().ok())
        .unwrap_or(usize::MAX);
    let t0 = std::time::Instant::now();
    let run = anime_core::episode_kinds::run_pass(std::path::Path::new(dir), max, Arc::new(AtomicBool::new(false)), |line| {
        println!("[{:>5}s] {line}", t0.elapsed().as_secs());
    });
    match run {
        Ok(r) => println!("done: {}", serde_json::to_string(&r).unwrap()),
        Err(e) => {
            eprintln!("error: {e}");
            std::process::exit(1);
        }
    }
}
