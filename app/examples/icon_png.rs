//! Writes the eclipse mark as PNGs for Linux desktops (the `.desktop` entry's icon), from the
//! same pixels as the tray and the Windows .ico, so they can't drift apart.
//!
//! ```sh
//! cargo run --release --example icon_png -- <out-dir> [sizes...]   # default 16..512
//! ```
//! Writes `<out-dir>/<size>x<size>/apps/animerune.png`, the hicolor theme's layout.

include!("../src/icon_art.rs");

fn main() {
    let mut args = std::env::args().skip(1);
    let out = std::path::PathBuf::from(args.next().expect("usage: icon_png <out-dir> [sizes...]"));
    let mut sizes: Vec<u32> = args.map(|a| a.parse().expect("a size in pixels")).collect();
    if sizes.is_empty() {
        sizes = vec![16, 22, 24, 32, 48, 64, 128, 256, 512];
    }
    for size in sizes {
        let dir = out.join(format!("{size}x{size}")).join("apps");
        std::fs::create_dir_all(&dir).expect("create the icon folder");
        let path = dir.join("animerune.png");
        image::save_buffer(&path, &eclipse_icon(size), size, size, image::ExtendedColorType::Rgba8).expect("write the png");
        println!("{}", path.display());
    }
}
