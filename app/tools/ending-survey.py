"""Ending survey: how Skip ending fares across a whole library.

Step 1 (this script) reads the chapters of the first and middle episode of every season with
ffprobe, read-only, into a JSON file. Step 2 runs them through the app's own ending code
(`survey_endings` in app/src/playback.rs, ignored by default); AniSkip is asked about files
without a chapter ending and its answers are cached in the library:

    python tools/ending-survey.py <data dir> chapters.json [path to ffprobe]
    ENDING_SURVEY_IN=chapters.json ENDING_SURVEY_DIR=<data dir> ENDING_SURVEY_OUT=decisions.jsonl \
        cargo test --bin animerune survey_endings -- --ignored

Close the app first (the test opens the library). Each line of decisions.jsonl gives where the
ending came from (chapters, aniskip, or why not), its start and end, and what follows it
(Nothing: Play now; Preview or Scene: Skip ending).
"""
import json, os, sqlite3, subprocess, sys
from concurrent.futures import ThreadPoolExecutor

if len(sys.argv) < 3:
    sys.exit(__doc__)
data_dir, out_path = sys.argv[1], sys.argv[2]
ffprobe = sys.argv[3] if len(sys.argv) > 3 else "ffprobe"
db = os.path.join(data_dir, "library.db")
conn = sqlite3.connect(f"file:{db}?mode=ro", uri=True)
rows = conn.execute(
    """SELECT t.id, t.name, e.id, e.season, e.episode_number, e.file_path FROM titles t
       JOIN episodes e ON e.title_id = t.id
       WHERE e.season >= 1 AND (e.kind IS NULL OR e.kind = 'episode') AND e.missing = 0
       ORDER BY t.id, e.season, e.episode_number"""
).fetchall()
seasons = {}
for r in rows:
    seasons.setdefault((r[0], r[3]), []).append(r)
picks = []
for eps in seasons.values():
    picks += {r[2]: r for r in (eps[0], eps[len(eps) // 2])}.values()


def probe(pick):
    title_id, show, episode_id, season, number, path = pick
    try:
        run = subprocess.run(
            [ffprobe, "-v", "error", "-show_chapters", "-show_entries", "format=duration", "-of", "json", path],
            capture_output=True, timeout=60,
        )
        info = json.loads(run.stdout.decode("utf-8", "replace") or "{}")
    except Exception:
        info = {}
    chapters = [{"time": float(c["start_time"]), "title": c.get("tags", {}).get("title")} for c in info.get("chapters", [])]
    return {"show": show, "title_id": title_id, "episode_id": episode_id, "season": season, "number": number,
            "file": os.path.basename(path), "duration": float(info.get("format", {}).get("duration", 0) or 0),
            "chapters": chapters}


with ThreadPoolExecutor(8) as pool:
    out = list(pool.map(probe, picks))
with open(out_path, "w", encoding="utf-8") as f:
    json.dump(out, f, ensure_ascii=False)
print(f"{len(seasons)} seasons, {len(out)} files, {sum(1 for o in out if o['chapters'])} with chapters")
