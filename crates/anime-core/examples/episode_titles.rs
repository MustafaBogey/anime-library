//! Run the online episode-title job over a library without the app: for audits.
//!
//! ```text
//! ANIMERUNE_DATA_DIR=<test data dir> cargo run --example episode_titles -- [--first "Velmora|Tsukishiro"] [--max 300]
//! ```
//!
//! `--first` takes title-name fragments (case-insensitive, `|`-separated) to look at before the
//! rest of the queue. Requires `ANIMERUNE_DATA_DIR` and refuses `%LOCALAPPDATA%\AnimeRune` (the
//! real library): it writes to the database it runs on.

use std::sync::atomic::AtomicBool;
use std::sync::Arc;

fn main() {
    let Ok(dir) = std::env::var("ANIMERUNE_DATA_DIR") else {
        eprintln!("set ANIMERUNE_DATA_DIR to the data folder to run on");
        std::process::exit(2);
    };
    let dir = std::path::PathBuf::from(dir);
    let norm = |p: &std::path::Path| std::fs::canonicalize(p).map(|c| c.to_string_lossy().to_lowercase()).unwrap_or_default();
    if let Ok(local) = std::env::var("LOCALAPPDATA") {
        let real = std::path::Path::new(&local).join("AnimeRune");
        if real.exists() && norm(&real) == norm(&dir) {
            eprintln!("refusing the real library at {}", dir.display());
            std::process::exit(2);
        }
    }
    let args: Vec<String> = std::env::args().skip(1).collect();
    let arg = |k: &str| args.iter().position(|a| a == k).and_then(|i| args.get(i + 1)).cloned();
    let max: usize = arg("--max").and_then(|m| m.parse().ok()).unwrap_or(usize::MAX);
    let mut first = Vec::new();
    if let Some(frags) = arg("--first") {
        let conn = rusqlite::Connection::open_with_flags(dir.join("library.db"), rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).expect("open library.db");
        let mut stmt = conn.prepare("SELECT id, name FROM titles ORDER BY id").unwrap();
        let titles: Vec<(i64, String)> = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?))).unwrap().flatten().collect();
        for f in frags.split('|').map(|f| f.trim().to_lowercase()).filter(|f| !f.is_empty()) {
            for (id, name) in &titles {
                if name.to_lowercase().contains(&f) && !first.contains(id) {
                    println!("first: {name} [{id}]");
                    first.push(*id);
                }
            }
        }
    }
    let t0 = std::time::Instant::now();
    let run = anime_core::online_titles::run_queue(&dir, &first, max, Arc::new(AtomicBool::new(false)), |line| {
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
