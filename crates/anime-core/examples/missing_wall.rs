//! Print the Missing wall of a library (as the app lists it: biggest gaps first, shows kept off
//! it marked), and for titles whose name contains `--show` fragments, each counted season's
//! missing and skipped (filler / recap) numbers and the tagged episodes.
//!
//! ```text
//! cargo run --example missing_wall -- <data dir> [--show "quillfeather|orrery"]
//! ```
//!
//! Opens the library without background workers (no scan, no fetching).

use anime_core::{Library, OpenOptions};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some(dir) = args.first().filter(|a| !a.starts_with("--")) else {
        eprintln!("usage: missing_wall <data dir> [--show fragments]");
        std::process::exit(2);
    };
    let show: Vec<String> = args
        .iter()
        .position(|a| a == "--show")
        .and_then(|i| args.get(i + 1))
        .map(|s| s.split('|').map(|f| f.trim().to_lowercase()).filter(|f| !f.is_empty()).collect())
        .unwrap_or_default();
    let lib = Library::open_with(dir, OpenOptions { background_workers: false }).expect("open library");
    let mut titles: Vec<_> = lib.get_library().expect("library").titles.into_iter().filter(|t| t.missing > 0).collect();
    titles.sort_by(|a, b| b.missing.cmp(&a.missing).then(a.name.cmp(&b.name)));
    println!("Missing wall ({} shows):", titles.iter().filter(|t| !t.missing_hidden).count());
    for t in &titles {
        println!("  {:>4}  {}{}", t.missing, t.name, if t.missing_hidden { "  (kept off the wall)" } else { "" });
    }
    for t in lib.get_library().expect("library").titles {
        let name = t.name.to_lowercase();
        if !show.iter().any(|f| name.contains(f)) {
            continue;
        }
        let d = lib.get_title(t.id).expect("title");
        println!("\n{} [{}]", d.name, d.id);
        let counts = d.season_mappings.iter().filter_map(|m| m.count.as_ref().map(|c| (format!("S{}", m.season), c)));
        for (label, c) in counts.chain(d.title_count.as_ref().map(|c| ("whole".to_string(), c))) {
            println!(
                "  {label}: MAL {:?}, {} of {:?}, missing {:?}, skipped {:?}, {} marked",
                c.mal_id, c.owned, c.official, c.missing_numbers, c.skipped_numbers, c.kinds.len()
            );
        }
        let tagged: Vec<String> = d
            .episodes
            .iter()
            .filter_map(|e| e.episode_type.as_ref().map(|k| format!("S{}E{} {k}", e.season, e.episode_number)))
            .collect();
        println!("  tagged ({}): {}", tagged.len(), tagged.join(", "));
    }
}
