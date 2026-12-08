//! Writes the eclipse mark as a macOS `.iconset` folder (the PNGs `iconutil` turns into an
//! `.icns`), from the same pixels as the tray and the Windows .ico.
//!
//! `cargo run --release --example iconset -- dist/AnimeRune.iconset`

include!("../src/icon_art.rs");

fn main() {
    let dir = std::path::PathBuf::from(std::env::args().nth(1).expect("usage: iconset <out.iconset>"));
    std::fs::create_dir_all(&dir).expect("create the iconset folder");
    // iconutil's names: each point size at 1x and 2x
    for pt in [16u32, 32, 128, 256, 512] {
        for (scale, suffix) in [(1, ""), (2, "@2x")] {
            let px = pt * scale;
            let img = image::RgbaImage::from_raw(px, px, eclipse_icon(px)).expect("icon pixels");
            img.save(dir.join(format!("icon_{pt}x{pt}{suffix}.png"))).expect("write png");
        }
    }
}
