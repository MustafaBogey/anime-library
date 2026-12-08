#!/bin/sh
# Builds AnimeRune in release and assembles the macOS app bundle:
#
#   dist/AnimeRune.app/Contents/
#     Info.plist                         "Anime Library", app.animerune.desktop, the Cargo version
#     MacOS/AnimeRune                    the app
#     Resources/AnimeRune.icns           the eclipse mark (src/icon_art.rs, via iconutil)
#     Resources/assets/eclipse-score.wav the intro's score
#
# Run from anywhere:  sh app/tools/package-macos.sh [--no-build] [--install]
# --install copies the bundle to /Applications (or ~/Applications when that isn't writable) as
# "Anime Library.app": Finder, Spotlight and Launchpad name an app by its file name.
#
# libmpv is NOT bundled: the engine finds Homebrew's (brew install mpv) in /opt/homebrew/lib or
# /usr/local/lib. ffmpeg/ffprobe (thumbnails) come from PATH or Homebrew's bin. The bundle is
# ad-hoc signed: fine on the Mac that built it, not for handing to others.
set -eu

app=$(cd "$(dirname "$0")/.." && pwd)    # .../AnimeRune/app
root=$(dirname "$app")                   # .../AnimeRune
dist="$root/dist"
bundle="$dist/AnimeRune.app"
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
build=1
install=0
for a in "$@"; do
    case $a in
        --no-build) build=0 ;;
        --install) install=1 ;;
        *) echo "unknown option: $a" >&2; exit 2 ;;
    esac
done

cd "$app"
if [ $build = 1 ]; then
    cargo build --release
fi
exe="$CARGO_TARGET_DIR/release/animerune"
score="$app/assets/eclipse-score.wav"
for f in "$exe" "$score"; do
    [ -f "$f" ] || { echo "missing: $f" >&2; exit 1; }
done
version=$(sed -n 's/^version = "\(.*\)"/\1/p' "$app/Cargo.toml" | head -n 1)

if pgrep -f "$bundle/Contents/MacOS/AnimeRune" >/dev/null; then
    echo "AnimeRune is running from $bundle; quit it (Cmd+Q) first" >&2
    exit 1
fi

# the icon: the same pixels as the tray and the Windows .ico, one PNG per iconutil size
iconset="$dist/AnimeRune.iconset"
rm -rf "$iconset" "$bundle"
cargo run --release --quiet --example iconset -- "$iconset"
mkdir -p "$bundle/Contents/MacOS" "$bundle/Contents/Resources/assets"
iconutil -c icns "$iconset" -o "$bundle/Contents/Resources/AnimeRune.icns"
rm -rf "$iconset"

cp "$exe" "$bundle/Contents/MacOS/AnimeRune"
cp "$score" "$bundle/Contents/Resources/assets/eclipse-score.wav"

# Rune names the app menu (About, Hide, Quit) from CFBundleDisplayName
cat > "$bundle/Contents/Info.plist" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleName</key>
    <string>Anime Library</string>
    <key>CFBundleDisplayName</key>
    <string>Anime Library</string>
    <key>CFBundleIdentifier</key>
    <string>app.animerune.desktop</string>
    <key>CFBundleExecutable</key>
    <string>AnimeRune</string>
    <key>CFBundleIconFile</key>
    <string>AnimeRune</string>
    <key>CFBundlePackageType</key>
    <string>APPL</string>
    <key>CFBundleVersion</key>
    <string>$version</string>
    <key>CFBundleShortVersionString</key>
    <string>$version</string>
    <key>CFBundleInfoDictionaryVersion</key>
    <string>6.0</string>
    <key>LSApplicationCategoryType</key>
    <string>public.app-category.entertainment</string>
    <key>LSMinimumSystemVersion</key>
    <string>13.0</string>
    <key>NSHighResolutionCapable</key>
    <true/>
    <key>NSSupportsAutomaticGraphicsSwitching</key>
    <true/>
</dict>
</plist>
EOF
plutil -lint "$bundle/Contents/Info.plist" >/dev/null

codesign --force --deep -s - "$bundle"
codesign --verify --strict "$bundle"

du -sh "$bundle"
echo "bundle ready: $bundle"

if [ $install = 1 ]; then
    dest="$HOME/Applications"
    if [ -w /Applications ]; then
        dest=/Applications
    fi
    target="$dest/Anime Library.app"
    mkdir -p "$dest"
    if pgrep -f "$target/Contents/MacOS/AnimeRune" >/dev/null; then
        echo "Anime Library is running from $dest; quit it (Cmd+Q) first" >&2
        exit 1
    fi
    rm -rf "$target"
    ditto "$bundle" "$target"
    # Spotlight and Launchpad pick it up from here
    /System/Library/Frameworks/CoreServices.framework/Frameworks/LaunchServices.framework/Support/lsregister -f "$target"
    echo "installed: $target"
fi
