//! Builds the exe's icon from the eclipse mark (`src/icon_art.rs`, the same pixels the tray
//! shows), writes a multi-size .ico and embeds it with a version block, so Explorer, the
//! taskbar, Alt+Tab and the window's title bar all show the mark.

include!("src/icon_art.rs");

use std::io::Write;
use std::path::PathBuf;

const SIZES: &[u32] = &[16, 20, 24, 32, 40, 48, 64, 96, 128, 256];

/// One BMP (DIB) image of an .ico: header, bottom-up BGRA rows, an empty AND mask.
fn dib(size: u32) -> Vec<u8> {
    let rgba = eclipse_icon(size);
    let n = size as usize;
    let mut b = Vec::with_capacity(40 + n * n * 4 + n * n.div_ceil(32) * 4);
    let mut put = |v: &[u8]| b.extend_from_slice(v);
    put(&40u32.to_le_bytes());
    put(&(size as i32).to_le_bytes());
    put(&((size * 2) as i32).to_le_bytes()); // XOR + AND masks
    put(&1u16.to_le_bytes());
    put(&32u16.to_le_bytes());
    put(&0u32.to_le_bytes()); // BI_RGB
    put(&((n * n * 4) as u32).to_le_bytes());
    put(&[0u8; 16]);
    for y in (0..n).rev() {
        for x in 0..n {
            let o = (y * n + x) * 4;
            b.extend_from_slice(&[rgba[o + 2], rgba[o + 1], rgba[o], rgba[o + 3]]);
        }
    }
    let mask_row = n.div_ceil(32) * 4;
    b.extend(std::iter::repeat_n(0u8, mask_row * n));
    b
}

fn main() {
    println!("cargo:rerun-if-changed=src/icon_art.rs");
    println!("cargo:rerun-if-changed=build.rs");
    let out = PathBuf::from(std::env::var("OUT_DIR").unwrap());
    let images: Vec<Vec<u8>> = SIZES.iter().map(|&s| dib(s)).collect();
    let mut ico = Vec::new();
    ico.extend_from_slice(&[0, 0, 1, 0]);
    ico.extend_from_slice(&(SIZES.len() as u16).to_le_bytes());
    let mut offset = 6 + 16 * SIZES.len() as u32;
    for (s, img) in SIZES.iter().zip(&images) {
        let dim = if *s >= 256 { 0 } else { *s as u8 };
        ico.extend_from_slice(&[dim, dim, 0, 0]);
        ico.extend_from_slice(&1u16.to_le_bytes());
        ico.extend_from_slice(&32u16.to_le_bytes());
        ico.extend_from_slice(&(img.len() as u32).to_le_bytes());
        ico.extend_from_slice(&offset.to_le_bytes());
        offset += img.len() as u32;
    }
    for img in &images {
        ico.extend_from_slice(img);
    }
    let ico_path = out.join("animerune.ico");
    std::fs::write(&ico_path, &ico).expect("write icon");

    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let version = env!("CARGO_PKG_VERSION");
    let mut parts: Vec<u16> = version.split('.').filter_map(|p| p.parse().ok()).collect();
    parts.resize(4, 0);
    let commas = parts.iter().map(|p| p.to_string()).collect::<Vec<_>>().join(",");
    let rc = format!(
        r#"1 ICON "{ico}"
1 VERSIONINFO
FILEVERSION {commas}
PRODUCTVERSION {commas}
FILEOS 0x40004
FILETYPE 0x1
BEGIN
  BLOCK "StringFileInfo"
  BEGIN
    BLOCK "040904b0"
    BEGIN
      VALUE "CompanyName", "AnimeRune"
      VALUE "FileDescription", "Anime Library"
      VALUE "FileVersion", "{version}"
      VALUE "InternalName", "AnimeRune"
      VALUE "OriginalFilename", "AnimeRune.exe"
      VALUE "ProductName", "Anime Library"
      VALUE "ProductVersion", "{version}"
    END
  END
  BLOCK "VarFileInfo"
  BEGIN
    VALUE "Translation", 0x409, 1200
  END
END
"#,
        ico = ico_path.display().to_string().replace('\\', "/"),
    );
    let rc_path = out.join("animerune.rc");
    std::fs::File::create(&rc_path).and_then(|mut f| f.write_all(rc.as_bytes())).expect("write rc");
    embed_resource::compile(&rc_path, embed_resource::NONE).manifest_optional().expect("embed the icon resource");
}
