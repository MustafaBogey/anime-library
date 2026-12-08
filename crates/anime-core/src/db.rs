//! SQLite data layer — same schema contract as AnimeLibrary Legacy
//! (`database.py`), WAL mode, per-operation short-lived connections via
//! a shared pool-less model (rusqlite connections are cheap; workers
//! each own one). Settings are JSON-encoded like Legacy.
#![allow(dead_code)]

use rusqlite::{Connection, OpenFlags};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

pub const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS titles (
  id           INTEGER PRIMARY KEY,
  name         TEXT NOT NULL,
  folder_path  TEXT NOT NULL UNIQUE,
  path_key     TEXT NOT NULL UNIQUE,
  art_path     TEXT,
  created_at   TEXT NOT NULL DEFAULT (datetime('now')),
  updated_at   TEXT NOT NULL DEFAULT (datetime('now')),
  art_source   TEXT,
  art_choice   INTEGER NOT NULL DEFAULT 0,
  continue_hidden INTEGER NOT NULL DEFAULT 0,
  season_labels   TEXT,
  watched     INTEGER NOT NULL DEFAULT 0,
  banner_path   TEXT,
  banner_source TEXT
);

CREATE TABLE IF NOT EXISTS episodes (
  id               INTEGER PRIMARY KEY,
  title_id         INTEGER NOT NULL REFERENCES titles(id),
  season           INTEGER NOT NULL DEFAULT 1,
  episode_number   NUMERIC NOT NULL,
  episode_end      NUMERIC,
  file_path        TEXT NOT NULL,
  path_key         TEXT NOT NULL,
  file_size        INTEGER,
  file_mtime       TEXT,
  duration_ms      INTEGER,
  position_ms      INTEGER NOT NULL DEFAULT 0,
  watched          INTEGER NOT NULL DEFAULT 0,
  watched_at       TEXT,
  last_played_at   TEXT,
  missing          INTEGER NOT NULL DEFAULT 0,
  thumb_status     TEXT NOT NULL DEFAULT 'pending'
                   CHECK (thumb_status IN ('pending','claimed','done','failed')),
  parse_confidence TEXT NOT NULL DEFAULT 'high',
  kind             TEXT,
  favorite         INTEGER NOT NULL DEFAULT 0,
  UNIQUE (title_id, season, episode_number)
);

CREATE INDEX IF NOT EXISTS idx_episodes_path_key ON episodes(path_key);
CREATE INDEX IF NOT EXISTS idx_episodes_title    ON episodes(title_id, season, episode_number);
CREATE INDEX IF NOT EXISTS idx_episodes_continue ON episodes(last_played_at)
  WHERE watched = 0 AND position_ms > 0;

CREATE TABLE IF NOT EXISTS thumb_jobs (
  id          INTEGER PRIMARY KEY,
  target_type TEXT NOT NULL CHECK (target_type IN ('episode','title')),
  target_id   INTEGER NOT NULL,
  job_type    TEXT NOT NULL CHECK (job_type IN ('frame','cover')),
  status      TEXT NOT NULL DEFAULT 'pending'
              CHECK (status IN ('pending','claimed','done','failed')),
  attempts    INTEGER NOT NULL DEFAULT 0,
  error       TEXT,
  created_at  TEXT NOT NULL DEFAULT (datetime('now')),
  updated_at  TEXT NOT NULL DEFAULT (datetime('now'))
);
CREATE INDEX IF NOT EXISTS idx_thumb_jobs_status ON thumb_jobs(status);

CREATE TABLE IF NOT EXISTS settings (
  key   TEXT PRIMARY KEY,
  value TEXT NOT NULL
);
"#;

/// anime-core: what the online episode-title job stores (see `online_titles.rs`). Rows are
/// keyed by title and `(season, episode_number)` and carry the title's `path_key`, so a reused
/// title id never inherits another show's data. No foreign keys: the scanner's deletes never
/// depend on these tables.
pub const ONLINE_SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS online_episode_titles (
  title_id        INTEGER NOT NULL,
  title_path_key  TEXT NOT NULL,
  season          INTEGER NOT NULL,
  episode_number  INTEGER NOT NULL,
  title           TEXT NOT NULL,
  source          TEXT NOT NULL,
  source_ref      TEXT,
  fetched_at      TEXT NOT NULL,
  PRIMARY KEY (title_id, season, episode_number)
);

CREATE TABLE IF NOT EXISTS online_season_map (
  title_id          INTEGER NOT NULL,
  title_path_key    TEXT NOT NULL,
  season            INTEGER NOT NULL,
  kind              TEXT NOT NULL CHECK (kind IN ('sequel','absolute','specials','refused')),
  reason            TEXT,
  anilist_id        INTEGER,
  mal_id            INTEGER,
  episodes_official INTEGER,
  airing            INTEGER NOT NULL DEFAULT 0,
  next_episode      INTEGER,
  number_offset     INTEGER,
  parts             TEXT,
  titles_source     TEXT,
  titles_note       TEXT,
  fetched_at        TEXT NOT NULL,
  PRIMARY KEY (title_id, season)
);

CREATE TABLE IF NOT EXISTS online_title_state (
  title_id        INTEGER PRIMARY KEY,
  title_path_key  TEXT NOT NULL,
  episodes_sig    TEXT NOT NULL,
  outcome         TEXT NOT NULL,
  titles_filled   INTEGER NOT NULL DEFAULT 0,
  decisions       TEXT,
  checked_at      TEXT NOT NULL,
  retry_at        INTEGER
);

-- anime-core: AniSkip opening and ending times per MAL entry and episode (`skip_times.rs`);
-- misses too. `ed_asked` is 0 on rows cached before endings were asked for (asked again).
CREATE TABLE IF NOT EXISTS online_skip (
  mal_id          INTEGER NOT NULL,
  episode         INTEGER NOT NULL,
  found           INTEGER NOT NULL,
  op_start        REAL,
  op_end          REAL,
  episode_length  REAL,
  fetched_at      INTEGER NOT NULL,
  ed_start        REAL,
  ed_end          REAL,
  ed_length       REAL,
  ed_asked        INTEGER NOT NULL DEFAULT 0,
  PRIMARY KEY(mal_id, episode)
);

-- anime-core: openings and endings found by listening (`audio_marks.rs`), per file: a state per
-- part (0 its chapters mark it, 1 found at start–end, 2 not found) and the season's size then (a
-- part not found is listened for again once the season grows). `found_at`: when the result last
-- found a song it hadn't before (column added on open for older files).
CREATE TABLE IF NOT EXISTS audio_marks (
  path_key     TEXT PRIMARY KEY,
  file_size    INTEGER NOT NULL,
  file_mtime   TEXT NOT NULL,
  op_state     INTEGER NOT NULL,
  op_start     REAL,
  op_end       REAL,
  ed_state     INTEGER NOT NULL,
  ed_start     REAL,
  ed_end       REAL,
  season_size  INTEGER NOT NULL,
  checked_at   INTEGER NOT NULL,
  found_at     INTEGER
);

-- anime-core: what AniList says about an entry (`about.rs`): kept for every entry the job
-- fetches, keyed by AniList id alone (titles point at them through `online_title_state` and
-- `online_season_map`, which carry the path-key guard). `description` is AniList's own text;
-- it is cleaned when read.
CREATE TABLE IF NOT EXISTS online_about (
  anilist_id   INTEGER PRIMARY KEY,
  description  TEXT,
  genres       TEXT,
  score        INTEGER,
  year         INTEGER,
  studio       TEXT,
  fetched_at   TEXT NOT NULL
);

-- anime-core: the episodes MyAnimeList marks as filler or recap (`episode_kinds.rs`), keyed by
-- MAL id and the entry's own episode number (titles reach them through their count mapping,
-- which carries the path-key guard). Only marked episodes have a row.
CREATE TABLE IF NOT EXISTS online_episode_kinds (
  mal_id   INTEGER NOT NULL,
  episode  INTEGER NOT NULL,
  kind     TEXT NOT NULL CHECK (kind IN ('filler','recap')),
  PRIMARY KEY (mal_id, episode)
);

-- anime-core: when each MAL entry's markers were last read: `listed` episodes on its pages
-- (0: none listed, asked again later), `marked` of them filler or recap, `airing` then
-- (an airing entry is read again as its names are).
CREATE TABLE IF NOT EXISTS online_kinds_state (
  mal_id      INTEGER PRIMARY KEY,
  listed      INTEGER NOT NULL,
  marked      INTEGER NOT NULL,
  airing      INTEGER NOT NULL,
  fetched_at  INTEGER NOT NULL
);
"#;

pub fn open_conn(path: &Path) -> Result<Connection, String> {
    let conn = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_WRITE
            | OpenFlags::SQLITE_OPEN_CREATE
            | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(|e| e.to_string())?;
    conn.busy_timeout(Duration::from_secs(5))
        .map_err(|e| e.to_string())?;
    conn.pragma_update(None, "journal_mode", "WAL")
        .map_err(|e| e.to_string())?;
    conn.pragma_update(None, "synchronous", "NORMAL")
        .map_err(|e| e.to_string())?;
    conn.pragma_update(None, "foreign_keys", "ON")
        .map_err(|e| e.to_string())?;
    Ok(conn)
}

pub fn open_ro(path: &Path) -> Result<Connection, String> {
    let conn = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(|e| e.to_string())?;
    conn.busy_timeout(Duration::from_secs(5))
        .map_err(|e| e.to_string())?;
    Ok(conn)
}

/// DB handle: cheap per-thread connections over a shared path.
#[derive(Clone)]
pub struct Db {
    pub path: PathBuf,
}

impl Db {
    pub fn new(path: PathBuf) -> Result<Self, String> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        let db = Self { path };
        db.conn()?.execute_batch(SCHEMA).map_err(|e| e.to_string())?;
        db.migrate()?;
        Ok(db)
    }

    pub fn conn(&self) -> Result<Connection, String> {
        open_conn(&self.path)
    }

    fn migrate(&self) -> Result<(), String> {
        let conn = self.conn()?;
        let cols = |table: &str| -> Result<Vec<String>, String> {
            let mut stmt = conn
                .prepare(&format!("PRAGMA table_info({})", table))
                .map_err(|e| e.to_string())?;
            let rows = stmt
                .query_map([], |r| r.get::<_, String>(1))
                .map_err(|e| e.to_string())?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row.map_err(|e| e.to_string())?);
            }
            Ok(out)
        };
        let t = cols("titles")?;
        let add = |name: &str, ddl: &str| -> Result<(), String> {
            if !t.contains(&name.to_string()) {
                conn.execute(ddl, []).map_err(|e| e.to_string())?;
            }
            Ok(())
        };
        add(
            "art_source",
            "ALTER TABLE titles ADD COLUMN art_source TEXT",
        )?;
        add(
            "art_choice",
            "ALTER TABLE titles ADD COLUMN art_choice INTEGER NOT NULL DEFAULT 0",
        )?;
        add(
            "continue_hidden",
            "ALTER TABLE titles ADD COLUMN continue_hidden INTEGER NOT NULL DEFAULT 0",
        )?;
        add(
            "season_labels",
            "ALTER TABLE titles ADD COLUMN season_labels TEXT",
        )?;
        add(
            "watched",
            "ALTER TABLE titles ADD COLUMN watched INTEGER NOT NULL DEFAULT 0",
        )?;
        // anime-core: AniList banner art (wide key art), see `backfill.rs`
        add("banner_path", "ALTER TABLE titles ADD COLUMN banner_path TEXT")?;
        add("banner_source", "ALTER TABLE titles ADD COLUMN banner_source TEXT")?;
        // anime-core: the AniList entry matching chose over the name's plain hit (its art follows)
        add("anilist_auto", "ALTER TABLE titles ADD COLUMN anilist_auto INTEGER")?;
        // anime-core: the AniList entry the user pinned ("Fix this show"); when set it is the
        // title's match, whatever the name searches to or where the poster came from
        add("anilist_pin", "ALTER TABLE titles ADD COLUMN anilist_pin INTEGER")?;
        // anime-core: the series-complete finale played for it, at this many episodes
        // (`set_celebrated`); a whole-series reset clears it
        add("celebrated_at", "ALTER TABLE titles ADD COLUMN celebrated_at INTEGER")?;
        // anime-core: kept off the Missing wall (`set_missing_hidden`): its gaps are meant (a cut
        // that skips filler) or false (a remaster counted against the original's total)
        add("missing_hidden", "ALTER TABLE titles ADD COLUMN missing_hidden INTEGER NOT NULL DEFAULT 0")?;
        // anime-core: the season the user set for a folder inside a title ("Fix this show"):
        // `folder` is the lower-case path relative to the title folder, '/'-separated; season 0
        // is specials. Keyed by the title's path key, so a re-created title keeps it.
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS folder_seasons (
               title_path_key TEXT NOT NULL,
               folder         TEXT NOT NULL,
               season         INTEGER NOT NULL CHECK (season >= 0),
               PRIMARY KEY (title_path_key, folder)
             );",
        )
        .map_err(|e| e.to_string())?;
        let e = cols("episodes")?;
        if !e.contains(&"kind".to_string()) {
            conn.execute("ALTER TABLE episodes ADD COLUMN kind TEXT", [])
                .map_err(|er| er.to_string())?;
        }
        if !e.contains(&"favorite".to_string()) {
            conn.execute(
                "ALTER TABLE episodes ADD COLUMN favorite INTEGER NOT NULL DEFAULT 0",
                [],
            )
            .map_err(|er| er.to_string())?;
        }
        // anime-core: online episode titles and season mappings (`online_titles.rs`). New
        // tables only, created if missing: nothing existing is altered.
        conn.execute_batch(ONLINE_SCHEMA).map_err(|e| e.to_string())?;
        // anime-core: AniSkip ending times beside the opening's (`skip_times.rs`)
        crate::skip_times::ensure_ending_columns(&conn);
        // anime-core: the episode tracker's count mapping, nullable columns added when missing
        // (older rows read as "not counted yet")
        for (table, wanted) in [
            (
                "online_season_map",
                &[
                    ("count_kind", "TEXT"),
                    ("count_reason", "TEXT"),
                    ("count_anilist_id", "INTEGER"),
                    ("count_mal_id", "INTEGER"),
                    ("count_official", "INTEGER"),
                    ("count_aired", "INTEGER"),
                    ("count_airing", "INTEGER"),
                    ("count_offset", "INTEGER"),
                    ("count_parts", "TEXT"),
                ][..],
            ),
            (
                "online_title_state",
                &[
                    ("counts_version", "INTEGER"),
                    ("count_kind", "TEXT"),
                    ("count_reason", "TEXT"),
                    ("count_anilist_id", "INTEGER"),
                    ("count_mal_id", "INTEGER"),
                    ("count_official", "INTEGER"),
                    ("count_aired", "INTEGER"),
                    ("count_airing", "INTEGER"),
                    ("season_shift", "TEXT"),
                    ("about_anilist_id", "INTEGER"),
                ][..],
            ),
            // listening: when a result last found a song it hadn't (see `audio_marks.rs`); older
            // rows read their `checked_at`
            ("audio_marks", &[("found_at", "INTEGER")][..]),
        ] {
            let have = cols(table)?;
            for (name, ty) in wanted {
                if !have.iter().any(|c| c == name) {
                    conn.execute(&format!("ALTER TABLE {table} ADD COLUMN {name} {ty}"), []).map_err(|e| e.to_string())?;
                }
            }
        }
        Ok(())
    }

    // -- settings (JSON-encoded values like Legacy) ---------------------

    pub fn get_setting_raw(&self, key: &str) -> Option<String> {
        let conn = self.conn().ok()?;
        conn.query_row("SELECT value FROM settings WHERE key = ?1", [key], |r| {
            r.get::<_, String>(0)
        })
        .ok()
    }

    pub fn get_setting_json(&self, key: &str) -> Option<serde_json::Value> {
        let raw = self.get_setting_raw(key)?;
        serde_json::from_str(&raw).ok()
    }

    pub fn set_setting_json(&self, key: &str, value: &serde_json::Value) -> Result<(), String> {
        let conn = self.conn()?;
        conn.execute(
            "INSERT INTO settings(key, value) VALUES(?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            [key, &value.to_string()],
        )
        .map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn get_setting_bool(&self, key: &str, default: bool) -> bool {
        match self.get_setting_json(key) {
            Some(serde_json::Value::Bool(b)) => b,
            _ => default,
        }
    }

    pub fn get_setting_i64(&self, key: &str, default: i64) -> i64 {
        match self.get_setting_json(key) {
            Some(v) => v.as_i64().unwrap_or(default),
            None => default,
        }
    }

    pub fn get_setting_str(&self, key: &str, default: &str) -> String {
        match self.get_setting_json(key) {
            Some(serde_json::Value::String(s)) => s,
            _ => default.to_string(),
        }
    }

    pub fn get_library_roots(&self) -> Vec<String> {
        match self.get_setting_json("library_roots") {
            Some(serde_json::Value::Array(arr)) => arr
                .iter()
                .filter_map(|v| v.as_str().map(|s| s.to_string()))
                .collect(),
            _ => Vec::new(),
        }
    }
}

/// JSON number helper: whole f64 → integer JSON (13.0 → 13), fractional
/// stays fractional (13.5 → 13.5). Keeps the UI's numbering identical
/// to Legacy's Python/JS rendering.
pub fn num_json(n: f64) -> serde_json::Value {
    if n.fract() == 0.0 && n.abs() < 9.0e15 {
        serde_json::Value::from(n as i64)
    } else {
        serde_json::Number::from_f64(n)
            .map(serde_json::Value::Number)
            .unwrap_or(serde_json::Value::Null)
    }
}

pub fn now_iso() -> String {
    chrono::Local::now()
        .format("%Y-%m-%dT%H:%M:%S")
        .to_string()
}

pub type SharedDb = Arc<Db>;
