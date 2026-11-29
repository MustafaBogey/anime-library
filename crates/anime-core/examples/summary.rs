//! Print a summary of a library data dir.
//!
//!     cargo run --example summary -- <data_dir> [--no-workers] [--watch <secs>]
//!
//! `--watch` keeps the library open afterwards and prints its events.
//!
//! Point it at a COPY of real data: opening a library seeds defaults and,
//! with workers on, starts the watcher, thumbnail worker and art backfill
//! (and, when the last full scan is over 24 h old, a reconciliation scan),
//! which write to that data dir. A worker-running open takes the data dir's
//! lock, so it fails while the app itself is running on that dir.

use anime_core::{Library, OpenOptions};
use std::time::Instant;

fn main() {
    let mut args = std::env::args().skip(1);
    let Some(dir) = args.next() else {
        eprintln!("usage: summary <data_dir> [--no-workers] [--watch <secs>]");
        std::process::exit(2);
    };
    let rest: Vec<String> = args.collect();
    let workers = !rest.iter().any(|a| a == "--no-workers");
    let watch_secs: u64 = rest
        .iter()
        .position(|a| a == "--watch")
        .and_then(|i| rest.get(i + 1))
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);

    let t = Instant::now();
    let lib = match Library::open_with(
        &dir,
        OpenOptions {
            background_workers: workers,
        },
    ) {
        Ok(l) => l,
        Err(e) => {
            eprintln!("open {}: {}", dir, e);
            std::process::exit(1);
        }
    };
    println!("opened {} in {:?} (workers: {})", dir, t.elapsed(), workers);
    let events = lib.subscribe();

    let t = Instant::now();
    let view = lib.get_library().expect("library");
    let lib_ms = t.elapsed();
    let t = Instant::now();
    let cont = lib.get_continue().expect("continue");
    let cont_ms = t.elapsed();

    let episodes: i64 = view.titles.iter().map(|c| c.episodes_total).sum();
    let watched_eps: i64 = view.titles.iter().map(|c| c.episodes_watched).sum();
    let favorites: i64 = view.titles.iter().map(|c| c.favorite_count).sum();
    let watched_titles = view.titles.iter().filter(|c| c.watched).count();
    let with_art = view.titles.iter().filter(|c| c.art_path.is_some()).count();
    println!(
        "titles: {}  (watched {}, with poster {})",
        view.titles.len(),
        watched_titles,
        with_art
    );
    println!(
        "episodes present: {}  (watched {}, favorites {})",
        episodes, watched_eps, favorites
    );
    println!("continue items: {}", cont.len());
    println!(
        "timing: get_library {:?}, get_continue {:?}",
        lib_ms, cont_ms
    );

    println!("\nfirst library cards:");
    for c in view.titles.iter().take(5) {
        println!(
            "  #{:<4} {:<45} {:>3}/{:<3} eps  {:>3}%  poster={}",
            c.id,
            truncate(&c.name, 45),
            c.episodes_watched,
            c.episodes_total,
            c.progress_pct,
            if c.art_path.is_some() { "yes" } else { "no" }
        );
    }

    println!("\nfirst continue items:");
    for i in cont.iter().take(5) {
        println!(
            "  {:<40} S{:02}E{:<5} at {:<8} last played {}",
            truncate(&i.title_name, 40),
            i.season,
            anime_core::format_episode_number(i.episode_number),
            i.resume_label,
            i.last_played_at.as_deref().unwrap_or("-")
        );
    }

    if let Some(first) = view.titles.first() {
        let t = Instant::now();
        let d = lib.get_title(first.id).expect("title");
        println!(
            "\nget_title({}) -> {} episodes, {} season labels in {:?}",
            first.id,
            d.episodes.len(),
            d.season_labels.len(),
            t.elapsed()
        );
    }

    let s = lib.get_settings().expect("settings");
    println!(
        "\nsettings: roots={:?} threshold={}% resume={}s cadence={} react={} volume={}",
        s.library_roots,
        s.watched_threshold_pct,
        s.resume_trigger_sec,
        s.reconcile_cadence,
        s.watch_react,
        lib.volume()
    );
    println!(
        "unparsed files: {}, thumb failures: {}",
        s.unparsed.len(),
        s.thumb_failures.len()
    );
    let st = lib.get_status().expect("status");
    println!(
        "status: scanning={} thumb_queue(pending={}, failed={}) titles_missing_art={}",
        st.scan.running,
        st.thumb_queue.pending,
        st.thumb_queue.failed,
        st.thumb_queue.titles_missing_art
    );

    if watch_secs > 0 {
        println!("\nwatching events for {}s:", watch_secs);
        let deadline = Instant::now() + std::time::Duration::from_secs(watch_secs);
        let mut progress = 0usize;
        while let Some(left) = deadline.checked_duration_since(Instant::now()) {
            match events.recv_timeout(left) {
                Ok(anime_core::CoreEvent::ScanProgress { .. }) => progress += 1,
                Ok(ev) => println!("  {:?}", ev),
                Err(_) => break,
            }
        }
        let st = lib.scan_status();
        println!(
            "  ({} scan progress events; scanner running={} titles_found={} episodes_indexed={} current={:?})",
            progress, st.running, st.titles_found, st.episodes_indexed, st.current_path
        );
        let view = lib.get_library().expect("library");
        println!("titles after watch: {}", view.titles.len());
    }
}

fn truncate(s: &str, n: usize) -> String {
    if s.chars().count() <= n {
        s.to_string()
    } else {
        let mut t: String = s.chars().take(n - 1).collect();
        t.push('…');
        t
    }
}
