//! Run `display_title` over exported episode rows, for before/after comparisons.
//!
//!     sqlite3 -separator $'\t' "file:<db>?mode=ro" \
//!       "SELECT e.id, e.file_path, t.name, e.season, e.episode_number,
//!               coalesce(e.episode_end,''), coalesce(e.kind,'')
//!        FROM episodes e JOIN titles t ON t.id = e.title_id ORDER BY e.id" > eps.tsv
//!     cargo run --example title_dump -- eps.tsv > titles.tsv
//!
//! Reads only the TSV; never opens a library.

use std::io::Write;

fn main() {
    let Some(path) = std::env::args().nth(1) else {
        eprintln!("usage: title_dump <eps.tsv>");
        std::process::exit(2);
    };
    let text = std::fs::read_to_string(&path).expect("read the TSV");
    let mut out = std::io::BufWriter::new(std::io::stdout().lock());
    for line in text.lines() {
        let f: Vec<&str> = line.split('\t').collect();
        if f.len() < 7 {
            continue;
        }
        let file = f[1].rsplit(['\\', '/']).next().unwrap_or(f[1]);
        let season: i64 = f[3].parse().unwrap_or(1);
        let number: f64 = f[4].parse().unwrap_or(0.0);
        let end: Option<f64> = f[5].parse().ok();
        let kind = Some(f[6]).filter(|k| !k.is_empty());
        let title = anime_core::display_title(file, f[2], season, number, end, kind);
        let _ = writeln!(out, "{}\t{}\t{}", f[0], file, title);
    }
}
