#!/usr/bin/env bash
# Builds AnimeRune in release and assembles the portable folder (Linux; package.ps1 is Windows'):
#
#   dist/AnimeRune/
#     animerune                 the app
#     assets/eclipse-score.wav  the intro's score
#     icons/hicolor/...         the eclipse mark as PNGs, for the .desktop entry (install.sh)
#     README.txt                how to run it, and what it needs from the system
#
# Run from anywhere:  app/tools/package.sh [--no-build]
# Fonts are compiled into the binary. libmpv and ffmpeg come from the system's packages, so
# they aren't bundled: the engine finds libmpv.so.2 in the usual library folders, ffmpeg on PATH.
set -euo pipefail

app="$(cd "$(dirname "$0")/.." && pwd)"
root="$(dirname "$app")"
dist="$root/dist/AnimeRune"
# A build for others: the compiler's own paths (your home folder, this checkout) are rewritten so
# the binary doesn't carry them, as package.ps1 does. Its own target folder keeps these flags from
# rebuilding the everyday build, and its own CARGO_HOME keeps the home folder out of paths that
# dependencies bake in with env!(). 0x1F separates the flags, so a path with a space stays whole.
export CARGO_TARGET_DIR="$app/target/package"
export CARGO_HOME="$app/target/package/cargo-home"
unset RUSTFLAGS
us=$(printf '\037')
# and no symbol table: its names (build folders among them) escape the remap
# the cargo home sits inside the checkout; the last matching remap wins, so it comes last
export CARGO_ENCODED_RUSTFLAGS="--remap-path-prefix=$HOME=~${us}--remap-path-prefix=$root=anime-library${us}--remap-path-prefix=$CARGO_HOME=cargo${us}-Cstrip=symbols"
# the remap does not reach env!("CARGO_MANIFEST_DIR") strings: our crates use theirs only in
# debug builds, and link-time optimisation drops the dependencies' unused ones
export CARGO_PROFILE_RELEASE_LTO=thin

if [[ "${1:-}" != "--no-build" ]]; then
    (cd "$app" && cargo build --release)
fi
# the icon writer shares the release build's dependencies, so this is a quick link
(cd "$app" && cargo build --release --example icon_png)

bin="$CARGO_TARGET_DIR/release/animerune"
icons="$CARGO_TARGET_DIR/release/examples/icon_png"
score="$app/assets/eclipse-score.wav"
for f in "$bin" "$icons" "$score"; do
    [[ -f "$f" ]] || { echo "missing: $f" >&2; exit 1; }
done

rm -rf "$dist"
mkdir -p "$dist/assets"
cp "$bin" "$dist/animerune"
cp "$score" "$dist/assets/eclipse-score.wav"
"$icons" "$dist/icons/hicolor" >/dev/null

cat > "$dist/README.txt" <<'EOF'
Anime Library (AnimeRune) for Linux
===================================

Run ./animerune. No install needed; tools/install.sh in the source adds it to your launcher.

What's here
- animerune                 the app
- assets/eclipse-score.wav  the launch intro's score (keep it next to the app)
- icons/                    the app's icon, for a .desktop entry

It needs, from your distribution:
- mpv (for libmpv.so.2, the video engine). Arch: pacman -S mpv; Debian/Ubuntu: apt install libmpv2
- ffmpeg (ffmpeg and ffprobe make the episode pictures). Without it the library still works.

Your library lives in ~/.local/share/AnimeRune ($XDG_DATA_HOME/AnimeRune); set
ANIMERUNE_DATA_DIR to use another folder.

Only one copy runs at a time: launching it again brings the open window forward. Closing the
window quits (your place in the episode is saved first); the tray icon has Open Library / Quit.
EOF

(cd "$dist" && find . -type f -not -path './icons/*' -printf '%-28P %8s bytes\n' | sort)
echo "dist ready: $dist"
