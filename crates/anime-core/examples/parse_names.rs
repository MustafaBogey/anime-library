//! Print what the file-name parser makes of each line on stdin (audits).
use std::io::BufRead;
fn main() {
    for line in std::io::stdin().lock().lines().map_while(Result::ok) {
        let name = line.trim();
        if name.is_empty() {
            continue;
        }
        let r = anime_core::parser::parse_filename(name);
        let s = anime_core::parser::specials_slot(name);
        println!("{:?} | sp {:?} | {name}", r.map(|r| (r.season, r.episode_number, r.episode_end, r.confidence)), s);
    }
}
