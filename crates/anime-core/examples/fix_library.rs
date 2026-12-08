//! Fix a library by hand, without the app: a full rescan, AniList pins, then the episode-title
//! job for the titles named first.
//!
//! ```text
//! cargo run --release --example fix_library -- <data dir> [--rescan] [--pin <title id>=<anilist id>]…
//!     [--folder-season <title id>=<folder>=<season>]… [--online "Brindleworth|Amagasa"] [--max 20] [--real]
//! ```
//!
//! It writes to the data dir it runs on. It refuses `%LOCALAPPDATA%\AnimeRune` (the real
//! library) unless `--real` is given; close the app first, and back the library up.

use anime_core::{Library, OpenOptions};
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::time::{Duration, Instant};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some(dir) = args.first().filter(|a| !a.starts_with("--")).cloned() else {
        eprintln!("usage: fix_library <data dir> [--rescan] [--pin <title>=<anilist>]… [--online <fragments>] [--max N] [--real]");
        std::process::exit(2);
    };
    let dir = std::path::PathBuf::from(dir);
    let flag = |k: &str| args.iter().any(|a| a == k);
    let arg = |k: &str| args.iter().position(|a| a == k).and_then(|i| args.get(i + 1)).cloned();
    let norm = |p: &std::path::Path| std::fs::canonicalize(p).map(|c| c.to_string_lossy().to_lowercase()).unwrap_or_default();
    if let Ok(local) = std::env::var("LOCALAPPDATA") {
        let real = std::path::Path::new(&local).join("AnimeRune");
        if real.exists() && norm(&real) == norm(&dir) && !flag("--real") {
            eprintln!("refusing the real library at {} (pass --real)", dir.display());
            std::process::exit(2);
        }
    }
    let pins: Vec<(i64, i64)> = args
        .windows(2)
        .filter(|w| w[0] == "--pin")
        .filter_map(|w| w[1].split_once('=').and_then(|(t, a)| Some((t.parse().ok()?, a.parse().ok()?))))
        .collect();

    // the app's own lock: never beside a running app (two scanners on one library)
    let lock = std::fs::OpenOptions::new().read(true).write(true).create(true).truncate(false).open(dir.join("animerune.lock")).expect("lock file");
    if lock.try_lock().is_err() {
        eprintln!("AnimeRune is running on {}: close it first", dir.display());
        std::process::exit(2);
    }
    let lib = Library::open_with(&dir, OpenOptions { background_workers: false }).expect("open library");
    let t0 = Instant::now();
    if flag("--rescan") {
        lib.rescan();
        // the scan starts on the scanner's thread: wait for it to start, then to finish
        let start = Instant::now();
        while !lib.is_scanning() && start.elapsed() < Duration::from_secs(10) {
            std::thread::sleep(Duration::from_millis(50));
        }
        while lib.is_scanning() {
            std::thread::sleep(Duration::from_millis(500));
        }
        let st = lib.scan_status();
        println!("[{:>5}s] rescan done: {} titles, {} episodes, error {:?}", t0.elapsed().as_secs(), st.titles_found, st.episodes_indexed, st.last_error);
    }
    // folder seasons ('Fix this show'): each rescans its title
    let folder_seasons: Vec<(i64, String, i64)> = args
        .windows(2)
        .filter(|w| w[0] == "--folder-season")
        .filter_map(|w| {
            let mut it = w[1].splitn(3, '=');
            Some((it.next()?.parse().ok()?, it.next()?.to_string(), it.next()?.parse().ok()?))
        })
        .collect();
    for (title, folder, season) in &folder_seasons {
        if let Err(e) = lib.set_folder_season(*title, folder, Some(*season)) {
            eprintln!("folder season {title}={folder}={season}: {e}");
            std::process::exit(1);
        }
        println!("[{:>5}s] title {title}: “{folder}” is season {season}", t0.elapsed().as_secs());
    }
    if !folder_seasons.is_empty() {
        let start = Instant::now();
        while !lib.is_scanning() && start.elapsed() < Duration::from_secs(5) {
            std::thread::sleep(Duration::from_millis(50));
        }
        while lib.is_scanning() {
            std::thread::sleep(Duration::from_millis(200));
        }
    }
    for (title, anilist) in &pins {
        match lib.pin_match(*title, *anilist) {
            Ok(m) => println!("[{:>5}s] pinned title {title} to AniList {anilist} “{}”", t0.elapsed().as_secs(), m.title),
            Err(e) => {
                eprintln!("pin {title}={anilist}: {e}");
                std::process::exit(1);
            }
        }
    }
    let Some(frags) = arg("--online") else { return };
    drop(lib);
    let max: usize = arg("--max").and_then(|m| m.parse().ok()).unwrap_or(usize::MAX);
    let conn = rusqlite::Connection::open_with_flags(dir.join("library.db"), rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).expect("open library.db");
    let mut stmt = conn.prepare("SELECT id, name FROM titles ORDER BY id").unwrap();
    let titles: Vec<(i64, String)> = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?))).unwrap().flatten().collect();
    let mut first: Vec<i64> = pins.iter().map(|(t, _)| *t).collect();
    for f in frags.split('|').map(|f| f.trim().to_lowercase()).filter(|f| !f.is_empty()) {
        for (id, name) in &titles {
            if name.to_lowercase().contains(&f) && !first.contains(id) {
                first.push(*id);
            }
        }
    }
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
