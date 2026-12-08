#!/usr/bin/env bash
# Runs `examples/play --auto` on the given files, capturing the window at each "snap" line.
# Usage: tools/auto-run.sh <file A> <file B>   (from crates/anime-mpv, after a release build)
set -u
cd "$(dirname "$0")/.."
mkdir -p shots
log=shots/auto.log
: > "$log"
export ANIMERUNE_MPV="${ANIMERUNE_MPV:-$(cd ../../bin && pwd -W)/libmpv-2.dll}"
./target/release/examples/play.exe --auto "$@" 2> "$log" &
pid=$!
seen=0
while kill -0 $pid 2>/dev/null; do
  n=$(grep -c '^snap ' "$log")
  while [ "$seen" -lt "$n" ]; do
    seen=$((seen + 1))
    name=$(grep '^snap ' "$log" | sed -n "${seen}p" | awk '{print $2}')
    powershell -NoProfile -ExecutionPolicy Bypass -File tools/snap-window.ps1 -Out "$(pwd -W)/shots/$name.png" >> "$log" 2>&1
  done
  sleep 0.3
done
wait $pid
echo "exit $?" >> "$log"
