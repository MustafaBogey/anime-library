//! Library-side playback contract, ported from the old headless libmpv test
//! (the Tauri-based Anime Library's `src-tauri/tests/playback.rs`) minus mpv itself: playlist building,
//! resume trigger, 1 Hz integer-ms progress, 95 % completion and title
//! roll-up, EOF auto-advance with final save, prev/next bounds, persisted
//! volume, and close-time saves that keep personal metadata.

use anime_core::{CoreEvent, Library, OpenOptions, ProgressOutcome};
use std::path::PathBuf;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

struct Fx {
    root: PathBuf,
    lib: Library,
    files: Vec<PathBuf>,
}

impl Drop for Fx {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

/// Title 1 "Sundrop Ferryhouse" with episodes 1..=4 (ids 1..=4, 8 s each); ep 3's
/// file does not exist on disk; ep 5 is flagged missing.
fn fixture() -> Fx {
    let root = std::env::temp_dir().join(format!(
        "anime_core_play_{}_{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(root.join("media")).unwrap();
    let data = root.join("data");
    let lib = Library::open_with(
        &data,
        OpenOptions {
            background_workers: false,
        },
    )
    .unwrap();
    let files: Vec<PathBuf> = (1..=5)
        .map(|n| root.join("media").join(format!("e{:02}.mkv", n)))
        .collect();
    for (i, f) in files.iter().enumerate() {
        if i != 2 {
            std::fs::write(f, b"fixture").unwrap();
        }
    }
    let conn = rusqlite::Connection::open(lib.db_path()).unwrap();
    conn.execute(
        "INSERT INTO titles(id, name, folder_path, path_key, continue_hidden) VALUES(1,'Sundrop Ferryhouse','d:/videos/sf','d:/videos/sf',1)",
        [],
    )
    .unwrap();
    for (i, f) in files.iter().enumerate() {
        let n = i as i64 + 1;
        conn.execute(
            "INSERT INTO episodes(id, title_id, season, episode_number, file_path, path_key, duration_ms, missing)
             VALUES(?1,1,1,?1,?2,?3,8000,?4)",
            rusqlite::params![n, f.to_string_lossy(), format!("pp/{}", n), (n == 5) as i64],
        )
        .unwrap();
    }
    Fx { root, lib, files }
}

fn row(lib: &Library, id: i64) -> (i64, i64, Option<String>, i64) {
    rusqlite::Connection::open(lib.db_path())
        .unwrap()
        .query_row(
            "SELECT position_ms, watched, last_played_at, favorite FROM episodes WHERE id = ?1",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .unwrap()
}

fn title_watched(lib: &Library) -> bool {
    rusqlite::Connection::open(lib.db_path())
        .unwrap()
        .query_row("SELECT watched FROM titles WHERE id = 1", [], |r| {
            r.get::<_, i64>(0)
        })
        .unwrap()
        != 0
}

#[test]
fn playlist_skips_missing_and_absent_files_and_readmits_continue() {
    let fx = fixture();
    let s = fx.lib.start_playback(2).unwrap();
    let ids: Vec<i64> = s.entries().iter().map(|e| e.episode_id).collect();
    assert_eq!(
        ids,
        vec![1, 2, 4],
        "ASC order, absent file (3) and missing row (5) filtered"
    );
    assert_eq!(s.index(), 1);
    assert_eq!(s.title_name(), "Sundrop Ferryhouse");
    assert_eq!(s.current().file_name, "e02.mkv");
    assert!(s.has_prev() && s.has_next());
    assert!(fx.lib.is_playing());
    assert!(fx.lib.get_status().unwrap().player.active);
    let hidden: i64 = rusqlite::Connection::open(fx.lib.db_path())
        .unwrap()
        .query_row("SELECT continue_hidden FROM titles WHERE id = 1", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(hidden, 0, "deliberate play re-admits the title");
    drop(s);
    assert!(!fx.lib.is_playing());

    assert!(matches!(
        fx.lib.start_playback(3),
        Err(anime_core::Error::FileMissing(_))
    ));
    assert!(matches!(
        fx.lib.start_playback(5),
        Err(anime_core::Error::FileMissing(_))
    ));
    assert!(matches!(
        fx.lib.start_playback(77),
        Err(anime_core::Error::NotFound(_))
    ));
    let _ = &fx.files;
}

#[test]
fn resume_uses_the_trigger_threshold() {
    let fx = fixture();
    let conn = rusqlite::Connection::open(fx.lib.db_path()).unwrap();
    conn.execute("UPDATE episodes SET position_ms = 29999 WHERE id = 1", [])
        .unwrap();
    conn.execute("UPDATE episodes SET position_ms = 30000 WHERE id = 2", [])
        .unwrap();
    assert_eq!(
        fx.lib.resume_position_ms(1).unwrap(),
        0,
        "below 30 s starts from 0"
    );
    assert_eq!(fx.lib.resume_position_ms(2).unwrap(), 30000);

    let mut s = fx.lib.start_playback(1).unwrap();
    assert_eq!(
        s.start_position_ms(),
        29999,
        "raw stored position is reported"
    );
    assert_eq!(s.current_load().unwrap().resume_seconds, None);
    let next = s.step(1, 0.0, 0.0).unwrap().unwrap();
    assert_eq!(next.entry.episode_id, 2);
    assert_eq!(next.resume_seconds, Some(30.0));

    // the trigger is a setting, read when the session starts
    drop(s);
    fx.lib
        .save_settings(&anime_core::SettingsPatch {
            resume_trigger_sec: Some(10),
            ..Default::default()
        })
        .unwrap();
    let s = fx.lib.start_playback(1).unwrap();
    assert_eq!(s.resume_trigger_ms(), 10_000);
    assert_eq!(s.current_load().unwrap().resume_seconds, Some(29.999));
}

#[test]
fn one_hz_integer_ms_progress_and_threshold_completion() {
    let fx = fixture();
    let rx = fx.lib.subscribe();
    let mut s = fx.lib.start_playback(1).unwrap();
    let t0 = Instant::now();

    // first tick writes immediately, as integer ms with a timestamp
    assert_eq!(
        s.tick_at(t0, 1.2345, 8.0, false).unwrap(),
        Some(ProgressOutcome::Saved { position_ms: 1234 })
    );
    let (pos, watched, last, _) = row(&fx.lib, 1);
    assert_eq!((pos, watched), (1234, 0));
    assert!(last.is_some(), "last_played_at stamped");
    // within the same second: no write
    assert_eq!(
        s.tick_at(t0 + Duration::from_millis(900), 2.1, 8.0, false)
            .unwrap(),
        None
    );
    assert_eq!(row(&fx.lib, 1).0, 1234);
    // paused: never writes
    assert_eq!(
        s.tick_at(t0 + Duration::from_secs(5), 2.5, 8.0, true)
            .unwrap(),
        None
    );
    // one second later: writes
    assert_eq!(
        s.tick_at(t0 + Duration::from_millis(1000), 2.2, 8.0, false)
            .unwrap(),
        Some(ProgressOutcome::Saved { position_ms: 2200 })
    );
    // position 0 never overwrites progress
    assert_eq!(
        s.tick_at(t0 + Duration::from_secs(3), 0.0, 8.0, false)
            .unwrap(),
        None
    );
    assert_eq!(row(&fx.lib, 1).0, 2200);
    // a short's last 15 % is its credits: 8 s finishes at 6.8 s (before 95 %'s 7.6 s)
    assert_eq!(
        s.tick_at(t0 + Duration::from_secs(4), 6.79, 8.0, false)
            .unwrap(),
        Some(ProgressOutcome::Saved { position_ms: 6790 })
    );
    assert_eq!(
        s.tick_at(t0 + Duration::from_secs(5), 6.8, 8.0, false)
            .unwrap(),
        Some(ProgressOutcome::Completed {
            title_completed: false
        })
    );
    let (pos, watched, _, _) = row(&fx.lib, 1);
    assert_eq!((pos, watched), (0, 1), "completion resets the position");

    let evs: Vec<CoreEvent> = rx.try_iter().collect();
    assert!(evs.contains(&CoreEvent::PlaybackProgress {
        episode_id: 1,
        title_id: 1,
        position_ms: 1234
    }));
    assert!(evs.contains(&CoreEvent::EpisodeCompleted {
        episode_id: 1,
        title_id: 1,
        title_completed: false
    }));

    // past the threshold again: no second completion event (transition only)
    assert_eq!(
        s.tick_at(t0 + Duration::from_secs(6), 7.8, 8.0, false)
            .unwrap(),
        Some(ProgressOutcome::Completed {
            title_completed: false
        })
    );
    drop(s);
    let completions = rx
        .try_iter()
        .filter(|e| matches!(e, CoreEvent::EpisodeCompleted { .. }))
        .count();
    assert_eq!(completions, 0, "EpisodeCompleted fires once per transition");
    assert_eq!(row(&fx.lib, 1).1, 1);

    // unknown duration never completes
    let mut s2 = fx.lib.start_playback(2).unwrap();
    assert_eq!(
        s2.tick_at(t0, 100.0, 0.0, false).unwrap(),
        Some(ProgressOutcome::Saved {
            position_ms: 100_000
        })
    );
}

#[test]
fn files_in_protected_dirs_are_never_played() {
    let fx = fixture();
    anime_core::add_protected_dir(fx.root.join("media"));
    assert!(matches!(
        fx.lib.start_playback(1),
        Err(anime_core::Error::Protected(_))
    ));
    assert!(!fx.lib.is_playing(), "the refused start released the slot");
}

#[test]
fn only_one_session_at_a_time() {
    let fx = fixture();
    let s = fx.lib.start_playback(1).unwrap();
    match fx.lib.start_playback(2) {
        Err(anime_core::Error::Busy(m)) => assert_eq!(m, "already-running"),
        other => panic!("expected Busy, got {:?}", other.map(|s| s.index())),
    }
    assert!(fx.lib.is_playing());
    drop(s);
    assert!(!fx.lib.is_playing());
    // a failed start does not leak the slot
    assert!(fx.lib.start_playback(77).is_err());
    assert!(!fx.lib.is_playing());
    fx.lib.start_playback(2).unwrap();
}

#[test]
fn a_failed_load_changes_nothing_and_final_save_is_best_effort() {
    let fx = fixture();
    let conn = rusqlite::Connection::open(fx.lib.db_path()).unwrap();
    let mut s = fx.lib.start_playback(1).unwrap();
    let t0 = Instant::now();
    s.tick_at(t0, 2.0, 8.0, false).unwrap();

    // the resume lookup fails: index, timers and gate stay as they were
    conn.execute_batch("ALTER TABLE episodes RENAME TO episodes_gone")
        .unwrap();
    assert!(s.load(1).is_err());
    assert!(s.step(1, 3.0, 8.0).is_err());
    conn.execute_batch("ALTER TABLE episodes_gone RENAME TO episodes")
        .unwrap();
    assert_eq!(s.index(), 0);
    assert!(!s.awaiting_position());
    assert_eq!(
        s.tick_at(t0 + Duration::from_millis(500), 2.5, 8.0, false)
            .unwrap(),
        None,
        "the 1 Hz write timer was not reset by the failed load"
    );

    // the final save fails: the switch still happens, the error is kept
    conn.execute_batch(
        "CREATE TRIGGER no_progress BEFORE UPDATE OF position_ms ON episodes
         BEGIN SELECT RAISE(ABORT, 'disk says no'); END;",
    )
    .unwrap();
    let next = s.step(1, 4.0, 8.0).unwrap().expect("switched anyway");
    assert_eq!(next.entry.episode_id, 2);
    assert_eq!(s.index(), 1);
    assert!(s.last_save_error().is_some());
    conn.execute_batch("DROP TRIGGER no_progress").unwrap();
}

#[test]
fn stale_position_and_duration_never_land_on_the_new_episode() {
    let fx = fixture();
    let conn = rusqlite::Connection::open(fx.lib.db_path()).unwrap();
    conn.execute("UPDATE episodes SET position_ms = 60000, duration_ms = NULL WHERE id = 2", [])
        .unwrap();
    let mut s = fx.lib.start_playback(1).unwrap();
    let t0 = Instant::now();
    s.tick_at(t0, 7.0, 8.0, false).unwrap();
    let next = s.advance_on_eof_at(t0, 7.0, 8.0).unwrap().unwrap();
    assert_eq!((next.entry.episode_id, next.resume_seconds), (2, Some(60.0)));
    assert!(s.awaiting_position());

    // the player still holds ep 1's values: all ignored
    let t1 = t0 + Duration::from_secs(10);
    assert_eq!(s.tick_at(t1, 7.0, 8.0, false).unwrap(), None);
    assert_eq!(s.final_save(7.0, 8.0).unwrap(), None);
    s.record_duration(8.0).unwrap();
    s.on_position_at(t1, 7.0 + 120.0); // far past the resume point: stale
    assert!(s.awaiting_position());
    assert_eq!(row(&fx.lib, 2).0, 60000, "resume point untouched");
    let dur: Option<i64> = conn
        .query_row("SELECT duration_ms FROM episodes WHERE id = 2", [], |r| r.get(0))
        .unwrap();
    assert_eq!(dur, None, "the old file's duration was not recorded");

    // the new file reports in: the gate opens
    s.on_position_at(t1, 60.2);
    assert!(!s.awaiting_position());
    // progress saves, but no completion before a fresh duration
    assert_eq!(
        s.tick_at(t1 + Duration::from_secs(1), 1400.0, 1440.0, false)
            .unwrap(),
        Some(ProgressOutcome::Saved {
            position_ms: 1_400_000
        })
    );
    assert_eq!(row(&fx.lib, 2).1, 0);
    s.record_duration(1440.0).unwrap();
    assert_eq!(
        s.tick_at(t1 + Duration::from_secs(2), 1400.0, 1440.0, false)
            .unwrap(),
        Some(ProgressOutcome::Completed {
            title_completed: false
        })
    );
    let dur: i64 = conn
        .query_row("SELECT duration_ms FROM episodes WHERE id = 2", [], |r| r.get(0))
        .unwrap();
    assert_eq!(dur, 1_440_000);
}

/// The app starts mpv on the press, before the session exists. When the session's answer is
/// late, mpv has already played past `resume + FRESH_POSITION_SLACK`; the adopted load must still
/// open the gate, or the whole episode goes unsaved.
#[test]
fn an_adopted_early_load_opens_the_gate_past_the_slack() {
    let fx = fixture();
    let conn = rusqlite::Connection::open(fx.lib.db_path()).unwrap();
    conn.execute("UPDATE episodes SET position_ms = 60000 WHERE id = 1", []).unwrap();
    let path = fx.files[0].to_string_lossy().into_owned();
    let mut s = fx.lib.start_playback(1).unwrap();
    let t0 = Instant::now();
    let loaded = s.load(s.index()).unwrap();
    assert_eq!(loaded.resume_seconds, Some(60.0));
    let late = 60.0 + 6.0; // past resume + 5 s

    // not adopted: a position that far on looks stale and is ignored
    s.on_position_in_at(t0, &path, late);
    assert!(s.awaiting_position());

    // another file's path can't be adopted, nor open an adopted gate
    assert!(!s.adopt("x:/elsewhere/other.mkv"));
    assert!(s.adopt(&path.replace('\\', "/").to_uppercase()), "separators and case don't matter");
    s.on_position_in_at(t0, "x:/elsewhere/other.mkv", late);
    assert!(s.awaiting_position(), "a position from another file stays ignored");
    // a position without a path keeps the plain rule
    s.on_position_at(t0, late);
    assert!(s.awaiting_position());

    // the adopted file reports in: the gate opens, ticks save, the episode can complete
    s.on_position_in_at(t0, &path, late);
    assert!(!s.awaiting_position());
    s.record_duration(8.0 * 100.0).unwrap();
    assert_eq!(
        s.tick_at(t0, late, 800.0, false).unwrap(),
        Some(ProgressOutcome::Saved { position_ms: 66_000 })
    );
    assert_eq!(row(&fx.lib, 1).0, 66_000);
    assert_eq!(
        s.tick_at(t0 + Duration::from_secs(1), 790.0, 800.0, false).unwrap(),
        Some(ProgressOutcome::Completed { title_completed: false })
    );

    // a real switch gates normally again: the old file's late position stays ignored
    conn.execute("UPDATE episodes SET position_ms = 30000 WHERE id = 2", []).unwrap();
    let next = s.step(1, 790.0, 800.0).unwrap().unwrap();
    assert_eq!(next.entry.episode_id, 2);
    s.on_position_in_at(t0, &next.entry.file_path, 790.0);
    assert!(s.awaiting_position(), "the stale-position guard still holds after a step");
    s.on_position_in_at(t0, &next.entry.file_path, 30.1);
    assert!(!s.awaiting_position());
    assert!(!s.adopt(&next.entry.file_path), "nothing to adopt once the gate is open");
}

#[test]
fn dropping_a_session_saves_the_last_known_position() {
    let fx = fixture();
    let mut s = fx.lib.start_playback(2).unwrap();
    let t0 = Instant::now();
    s.tick_at(t0, 40.0, 1440.0, false).unwrap();
    s.on_position_at(t0, 52.5);
    drop(s); // no close()
    assert_eq!(row(&fx.lib, 2).0, 52500);
    assert!(!fx.lib.is_playing());

    // close() saves exactly once, with its own arguments
    let s = fx.lib.start_playback(2).unwrap();
    s.close(61.0, 1440.0).unwrap();
    assert_eq!(row(&fx.lib, 2).0, 61000);
}

#[test]
fn eof_auto_advance_final_save_and_prev_next_bounds() {
    let fx = fixture();
    let mut s = fx.lib.start_playback(1).unwrap();
    let t0 = Instant::now();

    // genuine EOF at 7.9 s: final save completes ep 1, then ep 2 loads
    let next = s
        .advance_on_eof_at(t0, 7.9, 8.0)
        .unwrap()
        .expect("advanced");
    assert_eq!((next.index, next.entry.episode_id), (1, 2));
    assert_eq!(
        row(&fx.lib, 1).1,
        1,
        "ep1 marked watched at >= 95% on advance"
    );
    // duplicate EOF while the next file is starting is swallowed
    assert_eq!(
        s.advance_on_eof_at(t0 + Duration::from_millis(100), 0.0, 8.0)
            .unwrap(),
        None
    );
    assert_eq!(s.index(), 1);
    // once the new file really plays, the guard clears
    s.on_position_at(t0 + Duration::from_millis(600), 0.6);
    let next = s
        .advance_on_eof_at(t0 + Duration::from_secs(1), 3.0, 8.0)
        .unwrap()
        .unwrap();
    assert_eq!(
        next.entry.episode_id, 4,
        "absent ep 3 is not in the playlist"
    );
    assert_eq!(
        row(&fx.lib, 2).0,
        3000,
        "below threshold: position saved before switching"
    );
    // end of playlist: no advance
    s.on_position_at(t0 + Duration::from_secs(2), 1.0);
    assert_eq!(
        s.advance_on_eof_at(t0 + Duration::from_secs(3), 2.0, 8.0)
            .unwrap(),
        None
    );
    assert!(!s.has_next());

    // prev works, and is bounded at the start
    assert_eq!(
        s.step(1, 1.0, 8.0).unwrap(),
        None,
        "next at the end is a no-op"
    );
    assert_eq!(row(&fx.lib, 4).0, 0, "out-of-bounds step saves nothing");
    let prev = s.step(-1, 4.0, 8.0).unwrap().unwrap();
    assert_eq!(prev.entry.episode_id, 2);
    assert_eq!(row(&fx.lib, 4).0, 4000, "step saves the episode being left");
    s.step(-1, 0.0, 8.0).unwrap().unwrap();
    assert_eq!(s.index(), 0);
    assert_eq!(
        s.step(-1, 1.0, 8.0).unwrap(),
        None,
        "prev at the edge must no-op"
    );
    assert_eq!(s.index(), 0);
    assert!(s.load(9).is_err());
}

#[test]
fn completing_the_last_episode_completes_the_title() {
    let fx = fixture();
    // ep 3 is absent on disk but present in the DB (missing = 0), so it
    // still counts; ep 5 is flagged missing and does not
    let conn = rusqlite::Connection::open(fx.lib.db_path()).unwrap();
    conn.execute("UPDATE episodes SET watched = 1 WHERE id IN (1, 2, 3)", [])
        .unwrap();
    let mut s = fx.lib.start_playback(4).unwrap();
    assert_eq!(
        s.tick(8.0, 8.0, false).unwrap(),
        Some(ProgressOutcome::Completed {
            title_completed: true
        })
    );
    assert!(title_watched(&fx.lib));
    // stateless variants
    conn.execute("UPDATE titles SET watched = 0", []).unwrap();
    conn.execute("UPDATE episodes SET watched = 0 WHERE id = 2", [])
        .unwrap();
    assert_eq!(
        fx.lib.record_progress(2, 5000.7, 8000.0).unwrap(),
        Some(ProgressOutcome::Saved { position_ms: 5000 })
    );
    assert_eq!(
        fx.lib.mark_episode_completed(2).unwrap(),
        ProgressOutcome::Completed {
            title_completed: true
        }
    );
    assert!(title_watched(&fx.lib));
    assert!(fx.lib.record_progress(99, 1.0, 1.0).is_err());
}

#[test]
fn durations_volume_and_close_save() {
    let fx = fixture();
    let conn = rusqlite::Connection::open(fx.lib.db_path()).unwrap();
    conn.execute("UPDATE episodes SET duration_ms = NULL WHERE id = 2", [])
        .unwrap();
    let mut s = fx.lib.start_playback(2).unwrap();
    let dur = || -> i64 { conn.query_row("SELECT duration_ms FROM episodes WHERE id = 2", [], |r| r.get(0)).unwrap() };
    s.record_duration(8.25).unwrap();
    assert_eq!(dur(), 8250, "fills an unknown duration");
    s.record_duration(15.0).unwrap();
    assert_eq!(dur(), 8250, "a few seconds off is left alone");
    s.record_duration(99.0).unwrap();
    assert_eq!(dur(), 99000, "a wrong one (off by more than 10 s) is corrected");

    // volume persists across sessions, clamped 0..=130
    assert_eq!(fx.lib.volume(), 100, "default");
    assert_eq!(fx.lib.set_volume(73).unwrap(), 73);
    assert_eq!(fx.lib.volume(), 73);
    assert_eq!(fx.lib.set_volume(500).unwrap(), 130);
    assert_eq!(fx.lib.set_volume(-4).unwrap(), 0);

    // close persists the latest position and keeps personal metadata
    conn.execute("UPDATE episodes SET favorite = 1 WHERE id = 2", [])
        .unwrap();
    s.tick(1.0, 8.25, false).unwrap();
    assert_eq!(
        s.close(3.4567, 8.25).unwrap(),
        Some(ProgressOutcome::Saved { position_ms: 3456 })
    );
    let (pos, watched, last, fav) = row(&fx.lib, 2);
    assert_eq!((pos, watched, fav), (3456, 0, 1));
    assert!(last.is_some());
    assert!(!fx.lib.is_playing());
    // the saved position shows up in Continue (>= trigger only)
    assert!(
        fx.lib.get_continue().unwrap().is_empty(),
        "3.4 s is below the 30 s trigger"
    );
    let s = fx.lib.start_playback(2).unwrap();
    s.close(45.0, 0.0).unwrap();
    let items = fx.lib.get_continue().unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!((items[0].episode_id, items[0].position_ms), (2, 45000));
}

/// An episode is watched at its ending song: a chapter's start when one marks it, else its last
/// 2½ minutes (a short's last 15 %), never later than the threshold.
#[test]
fn an_episode_is_watched_from_its_ending_song() {
    use anime_core::playback::watched_point_ms;
    let ep = 24.0 * 60_000.0;
    assert_eq!(watched_point_ms(ep, 0.95, None), ep - 150_000.0, "24 min: the last 2½ min");
    assert_eq!(watched_point_ms(ep, 0.95, Some(21.0 * 60_000.0)), 21.0 * 60_000.0, "the ED chapter");
    assert_eq!(watched_point_ms(ep, 0.95, Some(5.0 * 60_000.0)), ep - 150_000.0, "an 'ending' that early is no ending");
    assert_eq!(watched_point_ms(ep, 0.80, None), ep * 0.80, "a lower threshold still wins");
    assert_eq!(watched_point_ms(120_000.0, 0.95, None), 102_000.0, "a 2 min short: its last 15 %");
}
