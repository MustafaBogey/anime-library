#!/usr/bin/env bash
# Installs AnimeRune for the current user on Linux, from the portable build (package.sh):
#
#   ~/.local/opt/AnimeRune/                     the app (not ~/.local/share/AnimeRune: that's the library)
#   ~/.local/bin/animerune                      the launcher (a link to the app)
#   ~/.local/share/applications/animerune.desktop   "Anime Library" in the app launcher
#   ~/.local/share/icons/hicolor/*/apps/animerune.png
#
# The window's Wayland app_id is "animerune" (main.rs), the .desktop file's name, so the
# compositor and the launcher match the window to this entry and its icon.
#
# Run from anywhere:  app/tools/install.sh [--no-build | --uninstall]
# Your library (~/.local/share/AnimeRune) is never touched, not even by --uninstall.
set -euo pipefail

app="$(cd "$(dirname "$0")/.." && pwd)"
dist="$(dirname "$app")/dist/AnimeRune"
data="${XDG_DATA_HOME:-$HOME/.local/share}"
opt="$HOME/.local/opt/AnimeRune"
link="$HOME/.local/bin/animerune"
desktop="$data/applications/animerune.desktop"
icons="$data/icons/hicolor"

refresh() {
    command -v update-desktop-database >/dev/null && update-desktop-database -q "$data/applications" || true
    command -v gtk-update-icon-cache >/dev/null && gtk-update-icon-cache -qtf "$icons" 2>/dev/null || true
}

if [[ "${1:-}" == "--uninstall" ]]; then
    rm -rf "$opt"
    rm -f "$link" "$desktop"
    rm -f "$icons"/*/apps/animerune.png
    refresh
    echo "uninstalled (your library in $data/AnimeRune is kept)"
    exit 0
fi

"$app/tools/package.sh" ${1:+"$1"}

# copy beside, then swap: a running copy keeps its old files until it quits
mkdir -p "$(dirname "$opt")"
rm -rf "$opt.new"
cp -r "$dist" "$opt.new"
rm -rf "$opt"
mv "$opt.new" "$opt"

mkdir -p "$(dirname "$link")"
ln -sfn "$opt/animerune" "$link"

for png in "$opt"/icons/hicolor/*/apps/animerune.png; do
    size="$(basename "$(dirname "$(dirname "$png")")")"
    mkdir -p "$icons/$size/apps"
    cp "$png" "$icons/$size/apps/animerune.png"
done

mkdir -p "$(dirname "$desktop")"
cat > "$desktop" <<EOF
[Desktop Entry]
Type=Application
Name=Anime Library
GenericName=Anime Player
Comment=Your anime library and player
Exec="$opt/animerune"
Icon=animerune
StartupWMClass=animerune
Terminal=false
Categories=AudioVideo;Video;Player;
Keywords=anime;video;player;library;AnimeRune;
EOF

refresh
echo "installed: $opt"
echo "launcher:  $link"
echo "entry:     $desktop"
