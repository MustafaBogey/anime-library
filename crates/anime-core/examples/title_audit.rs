//! Dump every episode's displayed title as TSV, for before/after audits of the online
//! episode-title job:
//!
//! ```text
//! ANIMERUNE_DATA_DIR=<data dir> cargo run --example title_audit > titles.tsv
//! ```
//!
//! Columns: title id, title, season, number, kind, fallback (1 when the display is still the
//! `Episode N` fallback), display title, season mapping kind. Opens the library without
//! background workers (read-only use).

fn main() {
    let dir = std::env::var("ANIMERUNE_DATA_DIR").expect("set ANIMERUNE_DATA_DIR");
    let lib = anime_core::Library::open_with(&dir, anime_core::OpenOptions { background_workers: false }).expect("open");
    println!("title_id\ttitle\tseason\tnumber\tkind\tfallback\tdisplay\tmapping");
    for card in lib.get_library().expect("library").titles {
        let t = lib.get_title(card.id).expect("title");
        for e in &t.episodes {
            let fallback = e.display_title == anime_core::fallback_title(e.season, e.episode_number, e.episode_end, e.kind.as_deref());
            let mapping = t.season_mappings.iter().find(|m| m.season == e.season).map(|m| m.kind.as_str()).unwrap_or("-");
            println!(
                "{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}",
                t.id,
                t.name,
                e.season,
                anime_core::format_episode_number(e.episode_number),
                e.kind.as_deref().unwrap_or(""),
                fallback as u8,
                e.display_title.replace('\t', " "),
                mapping
            );
        }
    }
}
