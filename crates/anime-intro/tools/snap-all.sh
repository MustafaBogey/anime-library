#!/bin/sh
# Renders the comparison moments headless with Rune (1920x1080 at 1x) and extracts the same
# frames from the approved film. Run from the crate root after building the preview:
#   cargo build --release --example preview && sh tools/snap-all.sh release
set -e
PROFILE=${1:-debug}
[ $# -gt 0 ] && shift
EXE=target/$PROFILE/examples/preview.exe
[ -x "$EXE" ] || EXE=target/$PROFILE/examples/preview
FILM=${FILM:-../../../Video/animelibrary-eclipse/animelibrary-eclipse.mp4}
FFMPEG=${FFMPEG:-ffmpeg}
command -v "$FFMPEG" >/dev/null 2>&1 || FFMPEG=ffmpeg
mkdir -p docs/frames/film docs/frames/rune
for t in 0.47 1.40 2.33 2.53 2.80 3.72 4.18 4.85 5.60 6.52 6.98; do
  n=$(python -I -c "print(round($t*60))")
  at=$(python -I -c "print($n/60)")
  if [ ! -f docs/frames/film/t$t.png ]; then
    "$FFMPEG" -loglevel error -y -i "$FILM" -vf "select=eq(n\,$n)" -fps_mode passthrough -frames:v 1 docs/frames/film/t$t.png
  fi
  "$EXE" --snap docs/frames/rune/t$t.png --at "$at" --size 1920x1080 --scale 1 >/dev/null 2>&1
done
python -I tools/board.py "$@"
