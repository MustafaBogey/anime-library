//! Service-level tests for `anime_core::Library`: scan → views, watch-state
//! commands, settings, events, safety guards and migration. Everything runs
//! in throwaway temp dirs with fixture files (not real media).

use anime_core::{CoreEvent, Library, OpenOptions, SettingsPatch};
use std::path::{Path, PathBuf};
use std::sync::mpsc::Receiver;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub struct Fixture {
    pub root: PathBuf,
    pub media: PathBuf,
    pub lib: Library,
    pub rx: Receiver<CoreEvent>,
}

impl Fixture {
    pub fn new(tag: &str) -> Self {
        let root = std::env::temp_dir().join(format!(
            "anime_core_{}_{}_{}",
            tag,
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let media = root.join("media");
        std::fs::create_dir_all(&media).unwrap();
        let lib = Library::open_with(
            root.join("data"),
            OpenOptions {
                background_workers: false,
            },
        )
        .unwrap();
        let rx = lib.subscribe();
        Self {
            root,
            media,
            lib,
            rx,
        }
    }

    pub fn video(&self, rel: &str) -> PathBuf {
        let p = self.media.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(&p, b"fixture, not media").unwrap();
        p
    }

    pub fn wait_for(
        &self,
        timeout: Duration,
        pred: impl Fn(&CoreEvent) -> bool,
    ) -> Option<CoreEvent> {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if let Ok(ev) = self.rx.recv_timeout(Duration::from_millis(100)) {
                if pred(&ev) {
                    return Some(ev);
                }
            }
        }
        None
    }

    pub fn scan(&self) {
        self.lib
            .save_settings(&SettingsPatch {
                library_roots: Some(vec![self.media.to_string_lossy().into_owned()]),
                ..Default::default()
            })
            .unwrap();
        self.lib.rescan();
        self.wait_for(Duration::from_secs(60), |e| {
            matches!(e, CoreEvent::ScanFinished { full: true, .. })
        })
        .expect("scan finished");
    }

    pub fn drain(&self) -> Vec<CoreEvent> {
        self.rx.try_iter().collect()
    }

    pub fn exec(&self, sql: &str) {
        rusqlite::Connection::open(self.lib.db_path())
            .unwrap()
            .execute_batch(sql)
            .unwrap();
    }

    pub fn query_i64(&self, sql: &str) -> i64 {
        rusqlite::Connection::open(self.lib.db_path())
            .unwrap()
            .query_row(sql, [], |r| r.get(0))
            .unwrap()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn two_show_fixture() -> Fixture {
    let f = Fixture::new("lib");
    for n in 1..=3 {
        f.video(&format!(
            "Brindleworth Station/[Moxfern] Brindleworth Station - {:02} [1080p].mkv",
            n
        ));
    }
    for n in 1..=2 {
        f.video(&format!("Hoshikawa Lantern Club/Season 1/Hoshikawa Lantern Club - S01E{:02}.mkv", n));
        f.video(&format!("Hoshikawa Lantern Club/Season 2/Hoshikawa Lantern Club - S02E{:02}.mkv", n));
    }
    f.scan();
    f
}

fn title_id(f: &Fixture, name: &str) -> i64 {
    f.lib
        .get_library()
        .unwrap()
        .titles
        .iter()
        .find(|t| t.name == name)
        .unwrap_or_else(|| {
            panic!(
                "title {} not in {:?}",
                name,
                f.lib
                    .get_library()
                    .unwrap()
                    .titles
                    .iter()
                    .map(|t| &t.name)
                    .collect::<Vec<_>>()
            )
        })
        .id
}

#[test]
fn scan_builds_library_and_title_views() {
    let f = two_show_fixture();
    let view = f.lib.get_library().unwrap();
    let names: Vec<&str> = view.titles.iter().map(|t| t.name.as_str()).collect();
    assert_eq!(names, vec!["Brindleworth Station", "Hoshikawa Lantern Club"], "name-sorted cards");
    assert_eq!(view.scan.app_version, anime_core::APP_VERSION);
    assert!(!view.scan.running);
    let alpha = &view.titles[0];
    assert_eq!(
        (
            alpha.episodes_total,
            alpha.episodes_watched,
            alpha.progress_pct
        ),
        (3, 0, 0)
    );
    assert!(alpha
        .art_url
        .starts_with(&format!("http://althumb.localhost/title/{}?v=", alpha.id)));
    assert_eq!(alpha.art_path, None);

    let beta = f.lib.get_title(view.titles[1].id).unwrap();
    let order: Vec<(i64, f64)> = beta
        .episodes
        .iter()
        .map(|e| (e.season, e.episode_number))
        .collect();
    assert_eq!(
        order,
        vec![(1, 1.0), (1, 2.0), (2, 1.0), (2, 2.0)],
        "season, number ascending"
    );
    let e = &beta.episodes[0];
    assert_eq!(e.file_name, "Hoshikawa Lantern Club - S01E01.mkv");
    assert!(!e.watched && !e.missing && !e.favorite);
    assert_eq!(e.resume_label, None);

    let err = f.lib.get_title(999_999).unwrap_err();
    assert!(matches!(err, anime_core::Error::NotFound(_)));

    // the scan announced itself
    let status = f.lib.get_status().unwrap();
    assert!(!status.scan.running);
    assert!(!status.player.active);
}

#[test]
fn json_shapes_match_the_old_api() {
    let f = two_show_fixture();
    let id = title_id(&f, "Brindleworth Station");
    let card = serde_json::to_value(&f.lib.get_library().unwrap().titles[0]).unwrap();
    for key in [
        "id",
        "name",
        "art_url",
        "watched",
        "favorite_count",
        "episodes_total",
        "episodes_watched",
        "progress_pct",
        "last_played_at",
    ] {
        assert!(card.get(key).is_some(), "TitleCard.{} missing", key);
    }
    let detail = serde_json::to_value(f.lib.get_title(id).unwrap()).unwrap();
    for key in [
        "id",
        "name",
        "folder_path",
        "watched",
        "art_url",
        "episodes",
        "season_labels",
    ] {
        assert!(detail.get(key).is_some(), "TitleDetail.{} missing", key);
    }
    let ep = &detail["episodes"][0];
    assert!(
        ep["episode_number"].is_i64(),
        "whole episode numbers serialize as integers: {}",
        ep
    );
    assert!(ep["episode_end"].is_null());
    for key in [
        "id",
        "season",
        "episode_number",
        "episode_end",
        "file_name",
        "watched",
        "position_ms",
        "duration_ms",
        "progress_pct",
        "resume_label",
        "thumb_url",
        "missing",
        "kind",
        "favorite",
    ] {
        assert!(ep.get(key).is_some(), "Episode.{} missing", key);
    }
    let settings = serde_json::to_value(f.lib.get_settings().unwrap()).unwrap();
    for key in [
        "library_roots",
        "watched_threshold_pct",
        "resume_trigger_sec",
        "mpc_port",
        "http_port",
        "art_fetch_enabled",
        "intro_enabled",
        "sticky_continue",
        "reconcile_cadence",
        "watch_react",
        "unparsed",
        "thumb_failures",
    ] {
        assert!(settings.get(key).is_some(), "Settings.{} missing", key);
    }
    let status = serde_json::to_value(f.lib.get_status().unwrap()).unwrap();
    assert!(status["scan"]["walk_errors"].is_array());
    assert!(status["thumb_queue"]["titles_missing_art"].is_i64());
    assert!(status["player"]["active"].is_boolean());
}

#[test]
fn watched_favorite_and_bulk_commands() {
    let f = two_show_fixture();
    let alpha = title_id(&f, "Brindleworth Station");
    let eps: Vec<i64> = f
        .lib
        .get_title(alpha)
        .unwrap()
        .episodes
        .iter()
        .map(|e| e.id)
        .collect();
    f.drain();

    f.lib.set_episode_watched(eps[0], true).unwrap();
    f.lib.set_episode_watched(eps[1], true).unwrap();
    let t = f.lib.get_title(alpha).unwrap();
    assert!(
        t.episodes[0].watched && !t.watched,
        "title not watched until the last episode"
    );
    let card = f
        .lib
        .get_library()
        .unwrap()
        .titles
        .into_iter()
        .find(|c| c.id == alpha)
        .unwrap();
    assert_eq!((card.episodes_watched, card.progress_pct), (2, 66));
    f.lib.set_episode_watched(eps[2], true).unwrap();
    assert!(
        f.lib.get_title(alpha).unwrap().watched,
        "last episode rolls the title up"
    );
    let evs = f.drain();
    assert!(evs.contains(&CoreEvent::TitleChanged { title_id: alpha }));
    assert!(evs.contains(&CoreEvent::ContinueChanged));

    // a bulk change undone: every episode back as it was, watched times and positions too
    f.exec(&format!("UPDATE episodes SET position_ms = 61000 WHERE id = {}", eps[1]));
    let before = f.lib.watch_snapshot(alpha).unwrap();
    f.lib.set_title_watched_bulk(alpha, false, None).unwrap();
    assert!(f.lib.get_title(alpha).unwrap().episodes.iter().all(|e| !e.watched && e.position_ms == 0));
    f.lib.restore_watch(&before).unwrap();
    assert_eq!(f.lib.watch_snapshot(alpha).unwrap(), before);
    f.exec(&format!("UPDATE episodes SET position_ms = 0 WHERE id = {}", eps[1]));

    // unwatching an episode resets its position and takes the title off the Watched wall
    f.exec(&format!(
        "UPDATE episodes SET position_ms = 50000 WHERE id = {}",
        eps[0]
    ));
    f.lib.set_episode_watched(eps[0], false).unwrap();
    let t = f.lib.get_title(alpha).unwrap();
    assert!(!t.episodes[0].watched);
    assert_eq!(t.episodes[0].position_ms, 0);
    assert!(!t.watched, "an episode left to watch: the title isn't watched");

    // a deleted watched episode counts neither as watched nor in the total
    f.lib.set_episode_watched(eps[0], true).unwrap();
    f.exec(&format!("UPDATE episodes SET missing = 1 WHERE id = {}", eps[0]));
    let card = f.lib.get_library().unwrap().titles.into_iter().find(|c| c.id == alpha).unwrap();
    assert_eq!((card.episodes_watched, card.episodes_total), (2, 2));
    f.exec(&format!("UPDATE episodes SET missing = 0 WHERE id = {}", eps[0]));

    f.lib.set_episode_favorite(eps[1], true).unwrap();
    let card = f
        .lib
        .get_library()
        .unwrap()
        .titles
        .into_iter()
        .find(|c| c.id == alpha)
        .unwrap();
    assert_eq!(card.favorite_count, 1);
    assert!(f.lib.set_episode_favorite(987_654, true).is_err());

    // bulk by season
    let beta = title_id(&f, "Hoshikawa Lantern Club");
    f.lib.set_title_watched_bulk(beta, true, Some(2)).unwrap();
    let t = f.lib.get_title(beta).unwrap();
    assert!(t
        .episodes
        .iter()
        .filter(|e| e.season == 2)
        .all(|e| e.watched));
    assert!(t
        .episodes
        .iter()
        .filter(|e| e.season == 1)
        .all(|e| !e.watched));
    assert!(!t.watched);
    f.lib.set_title_watched_bulk(beta, true, None).unwrap();
    assert!(f.lib.get_title(beta).unwrap().watched);
    f.lib.set_title_watched_bulk(beta, false, None).unwrap();
    let t = f.lib.get_title(beta).unwrap();
    assert!(!t.watched && t.episodes.iter().all(|e| !e.watched));
    assert!(f.lib.set_title_watched_bulk(424_242, true, None).is_err());

    // the finale's memory: kept through a season's reset, cleared by the whole series'
    let celebrated = |f: &Fixture| f.lib.get_library().unwrap().titles.into_iter().find(|t| t.id == beta).unwrap().celebrated_at;
    assert_eq!(celebrated(&f), None);
    f.lib.set_celebrated(beta, 3).unwrap();
    assert_eq!(celebrated(&f), Some(3));
    f.lib.set_title_watched_bulk(beta, false, Some(2)).unwrap();
    assert_eq!(celebrated(&f), Some(3), "a season's reset keeps it");
    f.lib.set_title_watched_bulk(beta, false, None).unwrap();
    assert_eq!(celebrated(&f), None, "a whole-series reset is a fresh start");
    assert!(!f.lib.get_library().unwrap().titles.iter().any(|t| t.airing), "nothing airing without online data");

    f.lib.set_title_flag_watched(beta, true).unwrap();
    let t = f.lib.get_title(beta).unwrap();
    assert!(
        t.watched && t.episodes.iter().all(|e| !e.watched),
        "flag only"
    );
}

#[test]
fn continue_row_rules() {
    let f = two_show_fixture();
    let alpha = title_id(&f, "Brindleworth Station");
    let beta = title_id(&f, "Hoshikawa Lantern Club");
    let a: Vec<i64> = f
        .lib
        .get_title(alpha)
        .unwrap()
        .episodes
        .iter()
        .map(|e| e.id)
        .collect();
    let b: Vec<i64> = f
        .lib
        .get_title(beta)
        .unwrap()
        .episodes
        .iter()
        .map(|e| e.id)
        .collect();
    f.exec(&format!(
        "UPDATE episodes SET position_ms = 29999, last_played_at = '2026-01-01T10:00:00' WHERE id = {a0};
         UPDATE episodes SET position_ms = 65000, duration_ms = 1400000, last_played_at = '2026-01-02T10:00:00' WHERE id = {a1};
         UPDATE episodes SET position_ms = 3723000, last_played_at = '2026-01-03T10:00:00' WHERE id = {b0};
         UPDATE episodes SET position_ms = 40000, last_played_at = '2026-01-01T09:00:00' WHERE id = {b1};",
        a0 = a[0], a1 = a[1], b0 = b[0], b1 = b[1]
    ));
    let items = f.lib.get_continue().unwrap();
    let got: Vec<(i64, i64)> = items.iter().map(|i| (i.title_id, i.episode_id)).collect();
    assert_eq!(
        got,
        vec![(beta, b[0]), (alpha, a[1])],
        "one per title, newest first, >= 30 s"
    );
    assert_eq!(items[0].resume_label, "1:02:03");
    assert_eq!(items[1].resume_label, "1:05");
    assert_eq!(items[1].duration_ms, 1_400_000);

    // resume trigger is a setting
    f.lib
        .save_settings(&SettingsPatch {
            resume_trigger_sec: Some(70),
            ..Default::default()
        })
        .unwrap();
    let got: Vec<i64> = f
        .lib
        .get_continue()
        .unwrap()
        .iter()
        .map(|i| i.episode_id)
        .collect();
    assert_eq!(got, vec![b[0]]);
    f.lib
        .save_settings(&SettingsPatch {
            resume_trigger_sec: Some(30),
            ..Default::default()
        })
        .unwrap();

    // hidden titles drop out; missing episodes too
    f.lib.hide_continue(beta).unwrap();
    let got: Vec<i64> = f
        .lib
        .get_continue()
        .unwrap()
        .iter()
        .map(|i| i.title_id)
        .collect();
    assert_eq!(got, vec![alpha]);
    f.exec(&format!(
        "UPDATE episodes SET missing = 1 WHERE id = {}",
        a[1]
    ));
    assert!(f.lib.get_continue().unwrap().is_empty());

    // a resume label on the detail page too
    let t = f.lib.get_title(beta).unwrap();
    assert_eq!(t.episodes[0].resume_label.as_deref(), Some("1:02:03"));
}

#[test]
fn settings_defaults_validation_and_events() {
    let f = Fixture::new("settings");
    let s = f.lib.get_settings().unwrap();
    assert_eq!(s.watched_threshold_pct, 95);
    assert_eq!(s.resume_trigger_sec, 30);
    assert_eq!(s.reconcile_cadence, "24h");
    assert_eq!(s.watch_react, "quiet30m");
    assert_eq!(s.intro_enabled, "on");
    assert!(s.art_fetch_enabled && s.sticky_continue);
    assert!(s.library_roots.is_empty());

    f.drain();
    f.lib
        .save_settings(&SettingsPatch {
            watch_react: Some("instant".into()),
            sticky_continue: Some(false),
            ..Default::default()
        })
        .unwrap();
    let s = f.lib.get_settings().unwrap();
    assert_eq!(s.watch_react, "instant");
    assert!(!s.sticky_continue);
    assert_eq!(s.reconcile_cadence, "24h", "untouched fields kept");
    assert!(f.drain().contains(&CoreEvent::SettingsChanged));

    for bad in [
        serde_json::json!({"reconcile_cadence": "2h"}),
        serde_json::json!({"watch_react": "sometimes"}),
        serde_json::json!({"intro_enabled": "maybe"}),
        serde_json::json!({"library_roots": "D:\\Videos"}),
    ] {
        assert!(
            matches!(
                f.lib.save_settings_json(&bad),
                Err(anime_core::Error::Invalid(_))
            ),
            "{}",
            bad
        );
    }
    // computed surfaces are never persisted
    f.lib
        .save_settings_json(&serde_json::json!({"unparsed": [1], "http_port": 8123}))
        .unwrap();
    assert_eq!(f.lib.get_settings().unwrap().http_port, 8123);
    assert_eq!(
        f.query_i64("SELECT COUNT(*) FROM settings WHERE key = 'unparsed'"),
        0
    );
}

// the protected dirs are the Windows apps' (%LOCALAPPDATA%), plus an invented one registered
// the way protected_paths.txt's folders are
#[cfg(windows)]
#[test]
fn protected_dirs_are_refused_untouched() {
    let base = PathBuf::from(std::env::var("LOCALAPPDATA").unwrap());
    anime_core::add_protected_dir(r"C:\Workshop\LegacyApp");
    for dir in [
        base.join("AnimeLibrary"),
        base.join("AnimeLibraryNext"),
        PathBuf::from(r"C:\Workshop\LegacyApp"),
    ] {
        assert!(
            matches!(Library::open(&dir), Err(anime_core::Error::Protected(_))),
            "{}",
            dir.display()
        );
    }
    let f = Fixture::new("guard");
    let legacy = base.join("AnimeLibrary");
    assert!(matches!(
        f.lib.migration_probe(&legacy),
        Err(anime_core::Error::Protected(_))
    ));
    assert!(matches!(
        f.lib.migrate_legacy(&legacy, true),
        Err(anime_core::Error::Protected(_))
    ));
    let r = anime_core::migrate::migrate_from_legacy(
        &legacy,
        &f.root.join("x.db"),
        &f.root.join("t"),
        true,
    );
    assert!(!r.ok && r.error.unwrap().contains("protected"));
    let bad = serde_json::json!({"library_roots": [base.join("AnimeLibraryNext").join("thumbs").to_string_lossy()]});
    assert!(matches!(
        f.lib.save_settings_json(&bad),
        Err(anime_core::Error::Protected(_))
    ));
}

#[test]
fn explicit_migration_from_a_temp_legacy_dir() {
    let f = Fixture::new("migrate");
    let legacy = f.root.join("legacy");
    std::fs::create_dir_all(legacy.join("thumbs/title")).unwrap();
    {
        let conn = rusqlite::Connection::open(legacy.join("library.db")).unwrap();
        conn.execute_batch(anime_core::db::SCHEMA).unwrap();
        conn.execute_batch(
            "INSERT INTO titles(id, name, folder_path, path_key, art_path) VALUES(1,'Kestrelwick Hollow','D:\\Videos\\K','d:/videos/k','title/1.webp');
             INSERT INTO episodes(id, title_id, season, episode_number, file_path, path_key, position_ms, last_played_at)
               VALUES(1,1,1,1,'D:\\Videos\\K\\a.mkv','d:/videos/k/a.mkv', 65000, '2026-01-01T00:00:00');",
        )
        .unwrap();
        std::fs::write(legacy.join("thumbs/title/1.webp"), b"poster").unwrap();
    }
    let probe = f.lib.migration_probe(&legacy).unwrap();
    assert!(probe.legacy_db_exists && probe.legacy_thumbs_exists);
    f.drain();
    let report = f.lib.migrate_legacy(&legacy, false).unwrap();
    assert!(report.ok, "{:?}", report.error);
    assert_eq!(
        (report.titles, report.episodes, report.thumbs_copied),
        (1, 1, 1)
    );
    assert!(f.drain().contains(&CoreEvent::LibraryChanged));
    let view = f.lib.get_library().unwrap();
    assert_eq!(view.titles[0].name, "Kestrelwick Hollow");
    assert!(view.titles[0]
        .art_path
        .as_deref()
        .unwrap()
        .ends_with("1.webp"));
    assert!(
        !view.titles[0].art_url.ends_with("v=0"),
        "poster version from file mtime"
    );
    // the file is flagged missing=0 but does not exist here: Continue still lists it
    assert_eq!(f.lib.get_continue().unwrap().len(), 1);
    // refuses to clobber without force
    assert!(!f.lib.migrate_legacy(&legacy, false).unwrap().ok);

    // force starts from an empty thumbnail cache
    let stale = f.lib.thumbs_dir().join("episode").join("999.webp");
    std::fs::create_dir_all(stale.parent().unwrap()).unwrap();
    std::fs::write(&stale, b"stale").unwrap();
    let report = f.lib.migrate_legacy(&legacy, true).unwrap();
    assert!(report.ok, "{:?}", report.error);
    assert!(!stale.exists(), "force wiped thumbs/ first");
    assert!(f.lib.thumbs_dir().join("title").join("1.webp").exists());
    assert!(legacy.join("thumbs/title/1.webp").exists(), "legacy untouched");
}

fn temp_dir(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!(
        "anime_core_{}_{}_{}",
        tag,
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn workers() -> OpenOptions {
    OpenOptions {
        background_workers: true,
    }
}

fn no_workers() -> OpenOptions {
    OpenOptions {
        background_workers: false,
    }
}

#[test]
fn migration_is_refused_while_workers_run() {
    let root = temp_dir("mig_busy");
    let legacy = root.join("legacy");
    std::fs::create_dir_all(&legacy).unwrap();
    rusqlite::Connection::open(legacy.join("library.db"))
        .unwrap()
        .execute_batch(anime_core::db::SCHEMA)
        .unwrap();
    let data = root.join("data");
    let live = Library::open_with(&data, workers()).unwrap();
    assert!(matches!(
        live.migrate_legacy(&legacy, true),
        Err(anime_core::Error::Busy(_))
    ));
    // a worker-less handle on the same dir is refused too: the live
    // instance holds the lock
    let tool = Library::open_with(&data, no_workers()).unwrap();
    assert!(matches!(
        tool.migrate_legacy(&legacy, true),
        Err(anime_core::Error::Busy(_))
    ));
    drop(live);
    assert!(tool.migrate_legacy(&legacy, true).unwrap().ok);
    drop(tool);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn second_worker_instance_is_refused_and_shutdown_joins_quickly() {
    let root = temp_dir("lock");
    let a = Library::open_with(&root, workers()).unwrap();
    assert!(a.has_background_workers());
    match Library::open_with(&root, workers()) {
        Err(anime_core::Error::Busy(m)) => assert!(m.contains("animerune.lock"), "{}", m),
        Err(e) => panic!("expected Busy, got {:?}", e),
        Ok(_) => panic!("a second worker-running instance must be refused"),
    }
    // tools without workers may still open it
    let tool = Library::open_with(&root, no_workers()).unwrap();
    assert!(!tool.has_background_workers());
    drop(tool);

    std::thread::sleep(Duration::from_millis(300));
    let t = Instant::now();
    assert!(a.shutdown(), "every worker joined");
    assert!(
        t.elapsed() < Duration::from_secs(5),
        "shutdown interrupts the watcher's 30 s wait: {:?}",
        t.elapsed()
    );
    assert!(a.shutdown(), "idempotent");
    a.get_settings().unwrap(); // reads still work
    drop(a);
    // dropping the last handle released the lock
    let b = Library::open_with(&root, workers()).unwrap();
    let t = Instant::now();
    drop(b); // last handle: joins its workers
    assert!(t.elapsed() < Duration::from_secs(5), "{:?}", t.elapsed());
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn stored_roots_that_overlap_protected_dirs_are_never_scanned() {
    let f = Fixture::new("stored_guard");
    f.video("Ambergate Rounds/Ambergate Rounds - 01.mkv");
    f.video("Guarded/Sorrowmere Keep/Sorrowmere Keep - 01.mkv");
    anime_core::add_protected_dir(f.media.join("Guarded"));
    let roots = vec![f.media.to_string_lossy().into_owned()];
    // the media root CONTAINS a protected dir: refused on save
    assert!(matches!(
        f.lib.save_settings(&SettingsPatch {
            library_roots: Some(roots.clone()),
            ..Default::default()
        }),
        Err(anime_core::Error::Protected(_))
    ));
    // ... and when it is already stored (older build, hand edit), it is
    // reported at open and skipped by every scan
    f.exec(&format!(
        "INSERT OR REPLACE INTO settings(key, value) VALUES('library_roots', '{}')",
        serde_json::to_string(&roots).unwrap().replace('\'', "''")
    ));
    let again = Library::open_with(f.root.join("data"), no_workers()).unwrap();
    assert_eq!(again.rejected_library_roots(), roots.as_slice());
    let rx = again.subscribe();
    again.rescan();
    let deadline = Instant::now() + Duration::from_secs(30);
    while Instant::now() < deadline {
        if let Ok(CoreEvent::ScanFinished { full: true, .. }) = rx.recv_timeout(Duration::from_millis(100)) {
            break;
        }
    }
    assert!(again.get_library().unwrap().titles.is_empty(), "root skipped entirely");
    assert!(again
        .scan_status()
        .walk_errors
        .iter()
        .any(|e| e.contains("protected")));
    // the stored value itself is left alone
    assert_eq!(again.get_settings().unwrap().library_roots, roots);
}

// junctions (mklink /J) are Windows-only
#[cfg(windows)]
#[test]
fn junctions_inside_a_root_are_not_followed() {
    let f = Fixture::new("junction_root");
    f.video("Ambergate Rounds/Ambergate Rounds - 01.mkv");
    let outside = f.root.join("outside");
    std::fs::create_dir_all(outside.join("Taliskorn Yard")).unwrap();
    std::fs::write(outside.join("Taliskorn Yard").join("Taliskorn Yard - 01.mkv"), b"x").unwrap();
    anime_core::add_protected_dir(&outside);
    let ok = std::process::Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .arg(f.media.join("Link"))
        .arg(&outside)
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false);
    assert!(ok, "mklink /J failed");
    f.scan();
    let names: Vec<String> = f
        .lib
        .get_library()
        .unwrap()
        .titles
        .into_iter()
        .map(|t| t.name)
        .collect();
    assert_eq!(names, vec!["Ambergate Rounds".to_string()]);
}

#[test]
fn malformed_settings_are_preserved_and_thresholds_clamped() {
    let f = Fixture::new("malformed");
    f.exec(
        r#"INSERT OR REPLACE INTO settings(key, value) VALUES('library_roots', '"D:\\Videos"');
           INSERT OR REPLACE INTO settings(key, value) VALUES('sticky_continue', '"yes"');
           INSERT OR REPLACE INTO settings(key, value) VALUES('watched_threshold_pct', '10');
           INSERT OR REPLACE INTO settings(key, value) VALUES('resume_trigger_sec', '-5');"#,
    );
    let s = f.lib.get_settings().unwrap();
    assert!(s.library_roots.is_empty());
    assert!(s.malformed.contains(&"library_roots".to_string()));
    assert!(s.malformed.contains(&"sticky_continue".to_string()));
    assert_eq!(s.watched_threshold_pct, 50, "clamped up to 50");
    assert_eq!(s.resume_trigger_sec, 0, "clamped up to 0");

    // the UI echoes what it was shown and changes one thing
    f.lib
        .save_settings(&SettingsPatch {
            library_roots: Some(s.library_roots.clone()),
            sticky_continue: Some(s.sticky_continue),
            http_port: Some(8200),
            ..Default::default()
        })
        .unwrap();
    let raw = |k: &str| -> String {
        rusqlite::Connection::open(f.lib.db_path())
            .unwrap()
            .query_row("SELECT value FROM settings WHERE key = ?1", [k], |r| r.get(0))
            .unwrap()
    };
    assert_eq!(raw("library_roots"), r#""D:\\Videos""#, "real roots not wiped");
    assert_eq!(raw("sticky_continue"), r#""yes""#);
    assert_eq!(f.lib.get_settings().unwrap().http_port, 8200);

    // a genuinely different value replaces it
    f.lib
        .save_settings(&SettingsPatch {
            sticky_continue: Some(false),
            watched_threshold_pct: Some(250),
            resume_trigger_sec: Some(-1),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(raw("sticky_continue"), "false");
    assert_eq!(raw("watched_threshold_pct"), "100", "stored clamped");
    assert_eq!(raw("resume_trigger_sec"), "0");
    assert!(!f.lib.get_settings().unwrap().malformed.contains(&"sticky_continue".to_string()));
    // wrong types are refused rather than stored
    assert!(matches!(
        f.lib.save_settings_json(&serde_json::json!({"http_port": "8000"})),
        Err(anime_core::Error::Invalid(_))
    ));
}

#[test]
fn failed_thumbnail_jobs_are_requeued_when_the_file_is_back() {
    let f = two_show_fixture();
    let alpha = title_id(&f, "Brindleworth Station");
    let ep = f.lib.get_title(alpha).unwrap().episodes[0].id;
    f.exec(&format!(
        "UPDATE thumb_jobs SET status = 'failed', attempts = 3, error = 'file missing'
           WHERE target_type = 'episode' AND target_id = {ep};
         UPDATE thumb_jobs SET status = 'failed', attempts = 3, error = 'no episode file for cover'
           WHERE target_type = 'title' AND target_id = {alpha};
         INSERT INTO thumb_jobs(target_type, target_id, job_type, status, attempts, error)
           VALUES('episode', {ep}, 'frame', 'failed', 3, 'corrupt stream');"
    ));
    f.lib.rescan();
    f.wait_for(Duration::from_secs(60), |e| {
        matches!(e, CoreEvent::ScanFinished { full: true, .. })
    })
    .expect("rescan finished");
    let q = |sql: &str| f.query_i64(sql);
    assert_eq!(
        q(&format!(
            "SELECT COUNT(*) FROM thumb_jobs WHERE target_type = 'episode' AND target_id = {ep}
             AND status = 'pending' AND attempts = 0"
        )),
        1,
        "the missing-file failure is re-queued"
    );
    assert_eq!(
        q(&format!(
            "SELECT COUNT(*) FROM thumb_jobs WHERE target_type = 'title' AND target_id = {alpha} AND status = 'pending'"
        )),
        1
    );
    assert_eq!(
        q("SELECT COUNT(*) FROM thumb_jobs WHERE error = 'corrupt stream' AND status = 'failed'"),
        1,
        "other failures are left alone"
    );
}

#[test]
fn retrying_art_clears_misses_and_download_failures() {
    let f = two_show_fixture();
    f.exec("UPDATE titles SET art_source = 'dlfail' WHERE name = 'Brindleworth Station';
            UPDATE titles SET art_source = 'miss' WHERE name = 'Hoshikawa Lantern Club';");
    f.lib.art_backfill(false).unwrap();
    assert_eq!(f.query_i64("SELECT COUNT(*) FROM titles WHERE art_source IS NULL"), 0);
    f.lib.art_backfill(true).unwrap();
    assert_eq!(f.query_i64("SELECT COUNT(*) FROM titles WHERE art_source IS NULL"), 2);
}

#[test]
fn callbacks_and_workers_start_on_open() {
    let root = std::env::temp_dir().join(format!("anime_core_workers_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let lib = Library::open(&root).unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    let id = lib.on_event(move |e| {
        let _ = tx.send(e.clone());
    });
    // first boot queues a full scan (empty roots → finishes quickly);
    // the startup reconciliation may queue a second one
    let deadline = Instant::now() + Duration::from_secs(30);
    let mut finished = false;
    while Instant::now() < deadline && !finished {
        if let Ok(CoreEvent::ScanFinished { full: true, .. }) =
            rx.recv_timeout(Duration::from_millis(200))
        {
            finished = true;
        }
    }
    assert!(finished, "first-run scan finished");
    assert_eq!(
        lib.get_settings().unwrap().watch_react,
        "quiet30m",
        "defaults seeded"
    );
    let status = lib.get_status().unwrap();
    assert!(status.thumb_queue.worker_alive);
    lib.remove_listener(id);
    assert_eq!(lib.get_app_info().data_dir, root.to_string_lossy());
    drop(lib);
    std::thread::sleep(Duration::from_millis(300));
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn default_data_dir_env_override() {
    // Only this test touches the variable.
    let tmp = std::env::temp_dir().join("anime_core_env_dir");
    std::env::set_var("ANIMERUNE_DATA_DIR", &tmp);
    assert_eq!(anime_core::default_data_dir(), tmp);
    std::env::remove_var("ANIMERUNE_DATA_DIR");
    let d = anime_core::default_data_dir();
    assert!(d.ends_with("AnimeRune"), "{}", d.display());
    #[cfg(windows)]
    assert!(d.starts_with(Path::new(&std::env::var("LOCALAPPDATA").unwrap())));
    #[cfg(target_os = "macos")]
    assert!(d.starts_with(Path::new(&std::env::var("HOME").unwrap()).join("Library/Application Support")));
}

#[test]
fn listening_results_follow_the_file() {
    use anime_core::audio_marks::Found;
    let f = two_show_fixture();
    let alpha = title_id(&f, "Brindleworth Station");
    let beta = title_id(&f, "Hoshikawa Lantern Club");
    // every season of two or more episodes is due, the single-season show's and both of the two-season show's
    let mut work = f.lib.audio_work();
    work.sort();
    assert_eq!(work, {
        let mut w = vec![(alpha, 1), (beta, 1), (beta, 2)];
        w.sort();
        w
    });
    let eps = f.lib.audio_season(alpha, 1);
    assert_eq!(eps.len(), 3);
    assert!(eps.iter().all(|e| e.known.is_none() && e.due(3)));

    // E1: opening by listening, ending marked by chapters; E2, E3: nothing shared found
    f.lib.save_audio_marks(eps[0].id, Found::At(80.0, 170.0), Found::Chapters, 3);
    f.lib.save_audio_marks(eps[1].id, Found::Nothing, Found::Nothing, 3);
    f.lib.save_audio_marks(eps[2].id, Found::Nothing, Found::Nothing, 3);
    let (op, ed) = f.lib.audio_marks(eps[0].id);
    assert_eq!(op.map(|w| (w.start, w.end)), Some((80.0, 170.0)));
    assert_eq!(ed, None, "chapters mark it: nothing from listening");
    let place = f.lib.audio_place(eps[0].id).expect("placed");
    assert_eq!((place.title_id, place.season, place.due), (alpha, 1, false));
    assert!(place.checked_at.is_some());
    assert!(!f.lib.audio_work().contains(&(alpha, 1)), "done for this season's size");

    // a new episode arrives: the parts not found are listened for again, the found ones aren't
    f.exec(&format!(
        "INSERT INTO episodes (title_id, season, episode_number, file_path, path_key, missing)
         SELECT title_id, 1, 4, file_path || '.4', path_key || '.4', 0 FROM episodes WHERE id = {}",
        eps[0].id
    ));
    assert!(f.lib.audio_work().contains(&(alpha, 1)));
    let eps = f.lib.audio_season(alpha, 1);
    assert_eq!(eps.iter().filter(|e| e.due(4)).count(), 3, "E2, E3 and the new E4");

    // a replaced file (another size) is listened to again
    f.exec(&format!("UPDATE episodes SET file_size = 12345 WHERE id = {}", eps[0].id));
    assert_eq!(f.lib.audio_marks(eps[0].id), (None, None));
    let place = f.lib.audio_place(eps[0].id).expect("placed");
    assert_eq!((place.title_id, place.season, place.due, place.checked_at), (alpha, 1, true, None));
}

#[test]
fn specials_and_lone_episodes_are_listened_to_against_the_show() {
    let f = Fixture::new("lib");
    for n in 1..=3 {
        f.video(&format!("Velmora Tide/Season 1/Velmora Tide - S01E{n:02}.mkv"));
    }
    f.video("Velmora Tide/Season 2/Velmora Tide - S02E01.mkv");
    f.video("Velmora Tide/Season 2/Velmora Tide - S02E02.mkv");
    f.video("Velmora Tide/Specials/Velmora Tide - S00E01.mkv");
    f.video("Quillfeather Post/Season 1/Quillfeather Post - S01E01.mkv");
    f.video("Quillfeather Post/Season 2/Quillfeather Post - S02E01.mkv");
    f.video("Amagasa Nocturne/Amagasa Nocturne.mkv");
    f.scan();
    let (gamma, delta, film) = (title_id(&f, "Velmora Tide"), title_id(&f, "Quillfeather Post"), title_id(&f, "Amagasa Nocturne"));
    let work = f.lib.audio_work();
    for s in [(gamma, 0), (gamma, 1), (gamma, 2), (delta, 1), (delta, 2)] {
        assert!(work.contains(&s), "{s:?} due in {work:?}");
    }
    assert!(!work.iter().any(|(t, _)| *t == film), "a lone film has nothing to compare with");

    // the first episode of each other season, the nearest first
    let first = |t: i64, s: i64| f.lib.audio_season(t, s)[0].id;
    let refs: Vec<i64> = f.lib.audio_references(gamma, 0, 4).iter().map(|e| e.id).collect();
    assert_eq!(refs, vec![first(gamma, 1), first(gamma, 2)]);
    assert_eq!(f.lib.audio_references(gamma, 0, 1).len(), 1);
    let refs: Vec<i64> = f.lib.audio_references(delta, 1, 4).iter().map(|e| e.id).collect();
    assert_eq!(refs, vec![first(delta, 2)]);
}

#[test]
fn a_special_missed_before_its_reference_was_learned_is_listened_to_again_once() {
    use anime_core::audio_marks::Found;
    let f = Fixture::new("refs_later");
    f.video("Velmora Tide/Season 1/Velmora Tide - S01E01.mkv");
    f.video("Velmora Tide/Season 1/Velmora Tide - S01E02.mkv");
    f.video("Velmora Tide/Specials/Velmora Tide - S00E01.mkv");
    f.scan();
    let gamma = title_id(&f, "Velmora Tide");
    let special = f.lib.audio_season(gamma, 0)[0].id;
    // the specials went first: the reference knew no song yet, so nothing was found
    f.lib.save_audio_marks(special, Found::Nothing, Found::Nothing, 1);
    f.exec("UPDATE audio_marks SET checked_at = checked_at - 100");
    assert!(!f.lib.audio_work().contains(&(gamma, 0)), "a miss stays a miss while nothing changed");

    // the season is listened to: its first episode (the specials' reference) has its opening
    let s1 = f.lib.audio_season(gamma, 1);
    f.lib.save_audio_marks(s1[0].id, Found::At(80.0, 170.0), Found::Nothing, 2);
    f.lib.save_audio_marks(s1[1].id, Found::At(82.0, 172.0), Found::Nothing, 2);
    let work = f.lib.audio_work();
    assert!(work.contains(&(gamma, 0)), "the special is tried again now its reference knows a song: {work:?}");
    assert!(f.lib.audio_season(gamma, 0)[0].due(1));
    assert!(!work.contains(&(gamma, 1)), "a season of its own episodes doesn't wait on references");
    // playback asks by the same rule: the special has a result, but it is due again
    let place = f.lib.audio_place(special).expect("placed");
    assert!(place.due && place.checked_at.is_some(), "playback retries a special that became due: {place:?}");

    // tried again (and still not found): done until a reference learns something new
    f.exec(&format!(
        "UPDATE audio_marks SET checked_at = checked_at - 50, found_at = found_at - 50
         WHERE path_key <> (SELECT path_key FROM episodes WHERE id = {special})"
    ));
    f.lib.save_audio_marks(special, Found::Nothing, Found::Nothing, 1);
    assert!(!f.lib.audio_work().contains(&(gamma, 0)));
    assert!(!f.lib.audio_season(gamma, 0)[0].due(1));
    assert!(!f.lib.audio_place(special).expect("placed").due);

    // the season listened to again with nothing new found: the special stays done
    f.exec("UPDATE audio_marks SET checked_at = checked_at - 10, found_at = found_at - 10");
    f.lib.save_audio_marks(s1[0].id, Found::At(80.0, 170.0), Found::Nothing, 2);
    assert!(!f.lib.audio_work().contains(&(gamma, 0)), "a reference listened to again without a new song");
}

#[test]
fn an_empty_webp_never_hides_a_usable_jpg_still() {
    let f = two_show_fixture();
    let alpha = title_id(&f, "Brindleworth Station");
    let id = f.lib.audio_season(alpha, 1)[0].id;
    let dir = f.lib.thumbs_dir().join("episode");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join(format!("{id}.jpg")), b"\xFF\xD8\xFF\xE0jpeg").unwrap();
    std::fs::write(dir.join(format!("{id}.webp")), b"").unwrap();
    assert_eq!(f.lib.episode_thumb_path(id), Some(dir.join(format!("{id}.jpg"))));
    std::fs::remove_file(dir.join(format!("{id}.jpg"))).unwrap();
    assert_eq!(f.lib.episode_thumb_path(id), None, "an empty still alone is none");
}

#[test]
fn two_lone_seasons_dont_requeue_each_other_forever() {
    use anime_core::audio_marks::Found;
    let f = Fixture::new("pingpong");
    f.video("Tsukishiro Relay/Season 1/Tsukishiro Relay - S01E01.mkv");
    f.video("Tsukishiro Relay/Season 2/Tsukishiro Relay - S02E01.mkv");
    f.scan();
    let t = title_id(&f, "Tsukishiro Relay");
    let a = f.lib.audio_season(t, 1)[0].id;
    let b = f.lib.audio_season(t, 2)[0].id;
    // two films, each the other's reference: an ending found, no opening
    let ending = Found::At(5000.0, 5090.0);
    f.lib.save_audio_marks(a, Found::Nothing, ending, 1);
    // time passes (every saved time moves back together)
    let age = |s: i64| f.exec(&format!("UPDATE audio_marks SET checked_at = checked_at - {s}, found_at = found_at - {s}"));
    age(1000);
    f.lib.save_audio_marks(b, Found::Nothing, ending, 1);
    let mut rounds = 0;
    for _ in 0..6 {
        let work = f.lib.audio_work();
        if work.is_empty() {
            break;
        }
        rounds += 1;
        age(10);
        // the due season is listened to again, with the same result
        let (_, s) = work[0];
        f.lib.save_audio_marks(f.lib.audio_season(t, s)[0].id, Found::Nothing, ending, 1);
    }
    assert!(rounds <= 1, "lone seasons keep requeuing each other: {rounds} rounds");
}

#[test]
fn a_file_holding_two_episodes_shows_and_plays_once() {
    let f = Fixture::new("combined");
    f.video("Corvanth Diaries/Corvanth Diaries - S01E01-E02.mkv");
    f.video("Corvanth Diaries/Corvanth Diaries - S01E03.mkv");
    f.scan();
    let id = title_id(&f, "Corvanth Diaries");
    // the file keeps a row per episode it holds
    assert_eq!(f.query_i64("SELECT COUNT(*) FROM episodes"), 3);
    let t = f.lib.get_title(id).unwrap();
    let shown: Vec<(f64, Option<f64>)> = t.episodes.iter().map(|e| (e.episode_number, e.episode_end)).collect();
    assert_eq!(shown, vec![(1.0, Some(2.0)), (3.0, None)]);

    let tail = f.query_i64("SELECT id FROM episodes WHERE episode_number = 2");
    let head = t.episodes[0].id;
    {
        // the hidden second row (Continue, an old link) plays the file's own entry
        let s = f.lib.start_playback(tail).unwrap();
        assert_eq!(s.count(), 2);
        assert_eq!((s.index(), s.current().episode_id), (0, head));
    }
    // watched together, so the next one up is episode 3, not the same file again
    f.exec(&format!("UPDATE episodes SET position_ms = 90000 WHERE id = {tail}"));
    f.lib.set_episode_watched(head, true).unwrap();
    assert_eq!(f.query_i64(&format!("SELECT watched * 10 + (position_ms = 0) FROM episodes WHERE id = {tail}")), 11);
    f.lib.set_episode_watched(head, false).unwrap();
    assert_eq!(f.query_i64(&format!("SELECT watched FROM episodes WHERE id = {tail}")), 0);
}

#[test]
fn the_hidden_row_of_a_two_episode_file_plays_that_file_not_the_one_listed_before_it() {
    let f = Fixture::new("combined_half");
    f.video("Pellucid Orrery/Pellucid Orrery - S01E01-E02.mkv");
    f.video("Pellucid Orrery/Pellucid Orrery - S01E01.5.mkv");
    f.scan();
    let id = title_id(&f, "Pellucid Orrery");
    let half = f.query_i64("SELECT id FROM episodes WHERE episode_number = 1.5");
    let tail = f.query_i64("SELECT id FROM episodes WHERE episode_number = 2");
    let head = f.query_i64("SELECT id FROM episodes WHERE episode_number = 1");
    assert!(f.lib.get_title(id).unwrap().episodes.iter().any(|e| e.id == half));
    // the playlist is E01–E02's file, then E01.5's; E02's row sorts after E01.5
    let s = f.lib.start_playback(tail).unwrap();
    assert_eq!(s.count(), 2);
    assert_eq!(s.current().episode_id, head, "E02's own file, not E01.5");
    assert!(s.current().file_path.ends_with("S01E01-E02.mkv"));
}
