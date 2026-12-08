//! Non-destructive migration from AnimeLibrary Legacy: SQLite backup
//! API copy of the legacy database + thumbs cache copy, with integrity
//! and row-count validation. The legacy files are never modified.
//!
//! anime-core: there is NO default legacy location and migration never runs
//! automatically. Callers must pass an explicit source directory, and the
//! user's live app data dirs (see [`crate::is_protected_path`]) are refused
//! before anything is opened.
#![allow(dead_code)]

use crate::db::Db;
use rusqlite::backup::Backup;
use serde_json::json;
use std::path::Path;

#[derive(Debug, Clone, serde::Serialize)]
pub struct MigrationReport {
    pub ok: bool,
    pub error: Option<String>,
    pub titles: i64,
    pub episodes: i64,
    pub settings: i64,
    pub quick_check: String,
    pub thumbs_copied: i64,
    pub thumbs_skipped: i64,
    pub legacy_dir: String,
}

/// Snapshot the legacy DB into the new data dir (WAL-consistent via the
/// backup API), then copy the thumbs cache. Idempotent: refuses to run
/// when the new DB already has titles unless `force`.
pub fn migrate_from_legacy(
    legacy_dir: &Path,
    new_db_path: &Path,
    new_thumbs_dir: &Path,
    force: bool,
) -> MigrationReport {
    let legacy_db = legacy_dir.join("library.db");
    let legacy_thumbs = legacy_dir.join("thumbs");
    let mut report = MigrationReport {
        ok: false,
        error: None,
        titles: 0,
        episodes: 0,
        settings: 0,
        quick_check: String::new(),
        thumbs_copied: 0,
        thumbs_skipped: 0,
        legacy_dir: legacy_dir.to_string_lossy().into_owned(),
    };
    if crate::overlaps_protected_path(legacy_dir)
        || crate::is_protected_path(&legacy_db)
        || crate::is_protected_path(&legacy_thumbs)
        || crate::is_protected_path(new_db_path)
        || crate::is_protected_path(new_thumbs_dir)
    {
        report.error = Some("refusing to touch a protected app data directory".into());
        return report;
    }
    if !legacy_db.exists() {
        report.error = Some(format!("legacy database not found: {}", legacy_db.display()));
        return report;
    }
    // refuse to clobber existing data unless forced
    if new_db_path.exists() && !force {
        if let Ok(conn) = crate::db::open_ro(new_db_path) {
            let n: i64 = conn
                .query_row("SELECT COUNT(*) FROM titles", [], |r| r.get(0))
                .unwrap_or(0);
            if n > 0 {
                report.error = Some("target database already contains titles (use force to re-migrate)".into());
                return report;
            }
        }
    }
    // WAL-consistent snapshot: open legacy read-only, backup into target
    let src = match crate::db::open_ro(&legacy_db) {
        Ok(c) => c,
        Err(e) => {
            report.error = Some(format!("open legacy: {}", e));
            return report;
        }
    };
    if let Some(parent) = new_db_path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    // remove stale target so the restore is a true copy
    for ext in ["", "-wal", "-shm"] {
        let _ = std::fs::remove_file(new_db_path.with_file_name(format!(
            "library.db{}",
            ext
        )));
    }
    let mut dst = match crate::db::open_conn(new_db_path) {
        Ok(c) => c,
        Err(e) => {
            report.error = Some(format!("open target: {}", e));
            return report;
        }
    };
    let backup = Backup::new(&src, &mut dst);
    if let Err(e) = backup {
        report.error = Some(format!("backup init: {}", e));
        return report;
    }
    if let Err(e) = backup.unwrap().run_to_completion(64, std::time::Duration::from_millis(10), None)
    {
        report.error = Some(format!("backup run: {}", e));
        return report;
    }
    drop(dst);
    // validate + count
    let db = match Db::new(new_db_path.to_path_buf()) {
        Ok(d) => d,
        Err(e) => {
            report.error = Some(format!("reopen: {}", e));
            return report;
        }
    };
    let conn = match db.conn() {
        Ok(c) => c,
        Err(e) => {
            report.error = Some(format!("conn: {}", e));
            return report;
        }
    };
    let check: String = conn
        .query_row("PRAGMA quick_check", [], |r| r.get(0))
        .unwrap_or_else(|_| "failed".into());
    report.quick_check = check.clone();
    if check != "ok" {
        report.error = Some(format!("quick_check: {}", check));
        return report;
    }
    report.titles = conn
        .query_row("SELECT COUNT(*) FROM titles", [], |r| r.get(0))
        .unwrap_or(0);
    report.episodes = conn
        .query_row("SELECT COUNT(*) FROM episodes", [], |r| r.get(0))
        .unwrap_or(0);
    report.settings = conn
        .query_row("SELECT COUNT(*) FROM settings", [], |r| r.get(0))
        .unwrap_or(0);
    // thumbnails cache copy (art paths in the DB are relative to thumbs/)
    if legacy_thumbs.is_dir() {
        let (copied, skipped) = copy_tree(&legacy_thumbs, new_thumbs_dir);
        report.thumbs_copied = copied;
        report.thumbs_skipped = skipped;
    }
    // stamp provenance
    let _ = db.set_setting_json(
        "migrated_from",
        &json!({
            "dir": legacy_dir.to_string_lossy(),
            "at": crate::db::now_iso(),
            "titles": report.titles,
            "episodes": report.episodes,
        }),
    );
    report.ok = true;
    report
}

fn copy_tree(src: &Path, dst: &Path) -> (i64, i64) {
    let mut copied = 0i64;
    let mut skipped = 0i64;
    let mut stack = vec![src.to_path_buf()];
    while let Some(dir) = stack.pop() {
        if crate::is_protected_path(&dir) {
            skipped += 1;
            continue;
        }
        let rel = dir.strip_prefix(src).unwrap_or(Path::new(""));
        let target_dir = dst.join(rel);
        if std::fs::create_dir_all(&target_dir).is_err() {
            skipped += 1;
            continue;
        }
        if let Ok(rd) = std::fs::read_dir(&dir) {
            for ent in rd.flatten() {
                match ent.file_type() {
                    Ok(ft) if ft.is_dir() => stack.push(ent.path()),
                    Ok(ft) if ft.is_file() => {
                        let name = ent.file_name();
                        let target = target_dir.join(&name);
                        if target.exists() {
                            skipped += 1;
                            continue;
                        }
                        if std::fs::copy(ent.path(), &target).is_ok() {
                            copied += 1;
                        } else {
                            skipped += 1;
                        }
                    }
                    _ => {}
                }
            }
        }
    }
    (copied, skipped)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn migration_roundtrip() {
        let tmp = std::env::temp_dir().join(format!("al_mig_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        let legacy = tmp.join("legacy");
        let target_dir = tmp.join("target");
        std::fs::create_dir_all(legacy.join("thumbs/title")).unwrap();
        // build a legacy-shaped DB
        let ldb = legacy.join("library.db");
        let conn = rusqlite::Connection::open(&ldb).unwrap();
        conn.execute_batch(crate::db::SCHEMA).unwrap();
        conn.execute(
            "INSERT INTO titles(id, name, folder_path, path_key, watched) VALUES(1,'Quillfeather Post','D:\\Videos\\Q','d:/videos/q',1)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO episodes(id, title_id, season, episode_number, file_path, path_key, position_ms, watched)
             VALUES(1,1,1,1,'D:\\Videos\\Q\\a.mkv','d:/videos/q/a.mkv', 65000, 0)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO settings(key, value) VALUES('library_roots','[\"D:\\\\Videos\"]')",
            [],
        )
        .unwrap();
        std::fs::write(legacy.join("thumbs/title/1.webp"), b"poster").unwrap();
        drop(conn);

        let report = migrate_from_legacy(&legacy, &target_dir.join("library.db"), &target_dir.join("thumbs"), false);
        assert!(report.ok, "{:?}", report.error);
        assert_eq!(report.titles, 1);
        assert_eq!(report.episodes, 1);
        assert_eq!(report.thumbs_copied, 1);
        assert!(target_dir.join("thumbs/title/1.webp").exists());
        // legacy untouched
        assert!(ldb.exists());
        // repeat without force → refuses (titles exist)
        let rep2 = migrate_from_legacy(&legacy, &target_dir.join("library.db"), &target_dir.join("thumbs"), false);
        assert!(!rep2.ok);
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
