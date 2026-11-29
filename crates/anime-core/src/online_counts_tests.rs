//! Tests for the episode tracker's count mapping (`online_titles.rs`, "episode counts"), through
//! the same local AniList / Kitsu mock as the titles tests.

use super::tests::*;
use super::*;

/// (official, aired, airing, owned, expected, missing) of a season's count.
fn nums(c: &crate::types::EpisodeCount) -> (Option<i64>, Option<i64>, bool, i64, i64, i64) {
    (c.official, c.aired, c.airing, c.owned, c.expected, c.missing)
}

#[test]
fn an_incomplete_season_counts_and_the_chain_carries_on_past_it() {
    let fake = Fake {
        shows: vec![("Gap Show", 100)],
        media: vec![
            media(100, Some(12), "FINISHED", None, "Gap Show", &[("SEQUEL", 101, "TV", Some(10))]),
            media(101, Some(10), "FINISHED", None, "Gap Show II", &[]),
        ],
        kitsu: vec![(100, Some(12), numbered(1..=12, "Gap")), (101, Some(10), numbered(1..=10, "Gap II"))],
        ..Default::default()
    };
    let t = setup("count_gap", fake);
    let mut eps = eps_of(1, 1..=4, "Gap Show");
    eps.push(ep(1, 0.0, "Gap Show - 00 - Prologue.mkv")); // an extra: no effect
    eps.extend(eps_of(2, 1..=10, "Gap Show"));
    t.title(1, "Gap Show", &eps);
    t.run();
    let s1 = t.map(1, 1);
    assert_eq!(s1.kind, "refused", "titles keep the strict rules");
    let c = s1.count.expect("season 1 counts though incomplete");
    assert_eq!((c.kind.as_str(), c.anilist_id, c.mal_id), ("sequel", 100, Some(5100)));
    assert_eq!(nums(&c), (Some(12), None, false, 4, 12, 8));
    assert_eq!((c.first, c.last), (1, 12));
    let c2 = t.map(1, 2).count.expect("season 2 still identified");
    assert_eq!((c2.anilist_id, c2.official, c2.owned, c2.missing), (101, Some(10), 10, 0));
    assert_eq!(t.at(1, 1, 1.0), "Episode 1", "no titles from a count-only mapping");
    // a file that goes missing no longer counts as owned
    t.lib.db().conn().unwrap().execute("UPDATE episodes SET missing = 1 WHERE title_id = 1 AND season = 2 AND episode_number = 3", []).unwrap();
    let c2 = t.map(1, 2).count.unwrap();
    assert_eq!((c2.owned, c2.missing), (9, 1));
    assert!(t.lib.get_title(1).unwrap().title_count.is_none(), "per-season counts: no title count");
}

#[test]
fn a_number_out_of_range_refuses_and_stops_the_chain() {
    let fake = Fake {
        shows: vec![("Over Show", 110)],
        media: vec![
            media(110, Some(12), "FINISHED", None, "Over Show", &[("SEQUEL", 111, "TV", Some(12))]),
            media(111, Some(12), "FINISHED", None, "Over Show II", &[]),
        ],
        kitsu: vec![],
        ..Default::default()
    };
    let t = setup("count_over", fake);
    let mut eps = eps_of(1, 1..=4, "Over Show");
    eps.push(ep(1, 30.0, "Over Show - 30.mkv"));
    eps.extend(eps_of(2, 1..=12, "Over Show"));
    t.title(2, "Over Show", &eps);
    t.run();
    let s1 = t.map(2, 1);
    assert!(s1.count.is_none());
    assert!(s1.count_reason.as_deref().unwrap().contains("don't fit"), "{:?}", s1.count_reason);
    let s2 = t.map(2, 2);
    assert!(s2.count.is_none(), "the chain stopped");
    assert!(s2.count_reason.as_deref().unwrap().contains("earlier season"), "{:?}", s2.count_reason);
}

#[test]
fn an_ambiguous_sequel_stops_the_chain() {
    let fake = Fake {
        shows: vec![("Fork Show", 120)],
        media: vec![media(120, Some(12), "FINISHED", None, "Fork Show", &[("SEQUEL", 121, "TV", Some(12)), ("SEQUEL", 122, "ONA", Some(6))])],
        ..Default::default()
    };
    let t = setup("count_fork", fake);
    let mut eps = eps_of(1, 1..=6, "Fork Show");
    // eight: more than the six season 1's entry has left, so not its rest
    eps.extend(eps_of(2, 1..=8, "Fork Show"));
    t.title(3, "Fork Show", &eps);
    t.run();
    assert_eq!(nums(&t.map(3, 1).count.unwrap()), (Some(12), None, false, 6, 12, 6));
    let s2 = t.map(3, 2);
    assert!(s2.count.is_none());
    assert!(s2.count_reason.as_deref().unwrap().contains("ambiguous"), "{:?}", s2.count_reason);
}

#[test]
fn an_airing_season_expects_the_episodes_aired_so_far() {
    let fake = Fake {
        shows: vec![("Live Show", 130), ("Open Show", 131)],
        media: vec![
            media(130, Some(12), "RELEASING", Some(6), "Live Show", &[]),
            // no official count yet: aired so far stands in
            media(131, None, "RELEASING", Some(9), "Open Show", &[]),
        ],
        ..Default::default()
    };
    let t = setup("count_airing", fake);
    t.title(4, "Live Show", &eps_of(1, 1..=3, "Live Show"));
    t.title(5, "Open Show", &eps_of(1, 1..=8, "Open Show"));
    t.run();
    assert_eq!(nums(&t.map(4, 1).count.unwrap()), (Some(12), Some(5), true, 3, 5, 2), "5 aired, 3 owned: 2 missing, not 9");
    let c = t.map(5, 1).count.unwrap();
    assert_eq!(nums(&c), (None, Some(8), true, 8, 8, 0));
    assert_eq!(c.last, 8);
}

#[test]
fn continued_numbering_and_split_cours_count_with_their_offsets() {
    let fake = Fake {
        shows: vec![("Carry Show", 140), ("Cour Show", 150)],
        media: vec![
            media(140, Some(12), "FINISHED", None, "Carry Show", &[("SEQUEL", 141, "TV", Some(12))]),
            media(141, Some(12), "FINISHED", None, "Carry Show II", &[]),
            media(150, Some(12), "FINISHED", None, "Cour Show", &[("SEQUEL", 151, "TV", Some(12))]),
            media(151, Some(12), "FINISHED", None, "Cour Show Part 2", &[]),
        ],
        ..Default::default()
    };
    let t = setup("count_offsets", fake);
    let mut eps = eps_of(1, 1..=12, "Carry Show");
    eps.extend(eps_of(2, 13..=18, "Carry Show"));
    t.title(6, "Carry Show", &eps);
    let mut eps = eps_of(1, 1..=20, "Cour Show");
    eps.retain(|e| e.1 != 7.0);
    t.title(7, "Cour Show", &eps);
    t.run();
    let c = t.map(6, 2).count.unwrap();
    assert_eq!((c.anilist_id, c.first, c.last, c.owned, c.missing), (141, 13, 24, 6, 6), "S02 numbered on from S01");
    let c = t.map(7, 1).count.unwrap();
    assert_eq!((c.kind.as_str(), c.official, c.first, c.last, c.owned, c.missing), ("split", Some(24), 1, 24, 19, 5));
}

#[test]
fn absolute_titles_count_as_a_whole_not_per_season() {
    let fake = Fake {
        shows: vec![("Arc Show", 160), ("Slip Show", 170), ("Mixed Show", 180)],
        media: vec![
            media(160, Some(30), "FINISHED", None, "Arc Show", &[]),
            media(170, Some(30), "FINISHED", None, "Slip Show", &[]),
            media(180, Some(30), "FINISHED", None, "Mixed Show", &[]),
        ],
        ..Default::default()
    };
    let t = setup("count_absolute", fake);
    let mut eps = eps_of(1, 1..=10, "Arc Show");
    eps.extend(eps_of(2, 11..=20, "Arc Show").into_iter().filter(|e| e.1 != 15.0));
    t.title(8, "Arc Show", &eps);
    // a parser slip: the title count can't trust the numbers
    let mut eps = eps_of(1, 1..=10, "Slip Show");
    eps.extend(eps_of(2, 11..=20, "Slip Show").into_iter().filter(|e| e.1 != 12.0));
    eps.push(ep(2, 3.0, "Slip Show - 12 - The 3 Brothers.mkv"));
    t.title(9, "Slip Show", &eps);
    // not absolute overall (season 3 starts again at 1), but season 2 carries on season 1
    // inside the same entry: that's absolute numbering, not two seasons of it
    let mut eps = eps_of(1, 1..=10, "Mixed Show");
    eps.extend(eps_of(2, 11..=20, "Mixed Show"));
    eps.extend(eps_of(3, 1..=5, "Mixed Show"));
    t.title(10, "Mixed Show", &eps);
    t.run();
    let d = t.lib.get_title(8).unwrap();
    assert!(d.season_mappings.iter().all(|m| m.count.is_none() && m.count_reason.as_deref() == Some("counted for the whole title")));
    let c = d.title_count.expect("a title count");
    assert_eq!((c.kind.as_str(), c.official, c.owned, c.expected, c.missing), ("absolute", Some(30), 19, 30, 11));
    assert!(t.lib.get_title(9).unwrap().title_count.is_none(), "stray numbers: no title count");
    let d = t.lib.get_title(10).unwrap();
    assert!(d.title_count.is_none());
    let s1 = d.season_mappings.iter().find(|m| m.season == 1).unwrap();
    assert!(s1.count.is_none(), "not 10 of 30");
    assert!(s1.count_reason.as_deref().unwrap().contains("carry on"), "{:?}", s1.count_reason);
}

#[test]
fn counts_from_before_the_tracker_are_worked_out_without_kitsu() {
    let fake = Fake {
        shows: vec![("Old Show", 190)],
        media: vec![media(190, Some(12), "FINISHED", None, "Old Show", &[])],
        kitsu: vec![(190, Some(12), numbered(1..=12, "Old"))],
        ..Default::default()
    };
    let t = setup("count_upgrade", fake);
    t.title(11, "Old Show", &eps_of(1, 1..=5, "Old Show"));
    t.run();
    // as a library looked at before counts existed
    let conn = t.lib.db().conn().unwrap();
    conn.execute("UPDATE online_title_state SET counts_version = NULL", []).unwrap();
    conn.execute("UPDATE online_season_map SET count_kind = NULL", []).unwrap();
    assert!(t.map(11, 1).count.is_none());
    let (job, due) = next_due(&conn, now_unix()).unwrap();
    assert_eq!((due, job.as_ref().map(|j| j.counts_only)), (1, Some(true)));
    let kitsu_before = t.kitsu_hits();
    assert_eq!(t.run(), 1);
    assert_eq!(t.kitsu_hits(), kitsu_before, "AniList only");
    assert_eq!(nums(&t.map(11, 1).count.unwrap()), (Some(12), None, false, 5, 12, 7));
    assert_eq!(t.run(), 0, "and then nothing is due");
}

#[test]
fn titles_looked_at_before_synopses_get_them_from_a_counts_only_pass() {
    let fake = Fake {
        shows: vec![("Saga Show", 195)],
        media: vec![
            about(media(195, Some(4), "FINISHED", None, "Saga Show", &[("SEQUEL", 196, "TV", Some(4))]), "Part one.", &["Fantasy"], 90, 2023, "Studio Kumo"),
            about(media(196, Some(4), "FINISHED", None, "Saga Show II", &[]), "Part two.", &["Fantasy"], 91, 2025, "Studio Kumo"),
        ],
        kitsu: vec![(195, Some(4), numbered(1..=4, "Saga")), (196, Some(4), numbered(1..=4, "Saga II"))],
        ..Default::default()
    };
    let t = setup("count_about", fake);
    let mut eps = eps_of(1, 1..=4, "Saga Show");
    // season 2 incomplete: refused for titles, still counted (the count's entry has its words)
    eps.extend(eps_of(2, 1..=2, "Saga Show"));
    t.title(14, "Saga Show", &eps);
    t.run();
    // as a library looked at by version 5, before synopses were kept
    let conn = t.lib.db().conn().unwrap();
    conn.execute("DELETE FROM online_about", []).unwrap();
    conn.execute("UPDATE online_title_state SET counts_version = 5, about_anilist_id = NULL", []).unwrap();
    assert!(t.lib.get_title(14).unwrap().about.is_none());
    let (job, _) = next_due(&conn, now_unix()).unwrap();
    assert_eq!(job.map(|j| j.counts_only), Some(true), "a version bump is a counts-only pass");
    let kitsu_before = t.kitsu_hits();
    assert_eq!(t.run(), 1);
    assert_eq!(t.kitsu_hits(), kitsu_before, "AniList only");
    let d = t.lib.get_title(14).unwrap();
    assert_eq!(d.about.as_ref().and_then(|a| a.description.as_deref()), Some("Part one."));
    let s2 = d.season_mappings.iter().find(|m| m.season == 2).unwrap();
    assert_eq!(s2.kind, "refused");
    assert_eq!(s2.about.as_ref().map(|a| (a.anilist_id, a.year)), Some((196, Some(2025))), "the count's entry");
    assert_eq!(t.run(), 0);
}

/// Found on the test library (a romantic comedy): an OVA filed as S01E13 under a 12-episode first
/// season is no split cour with season 2, and two one-file seasons are no absolute numbering.
#[test]
fn a_stray_number_is_no_split_cour_and_single_files_are_no_absolute_numbering() {
    let fake = Fake {
        shows: vec![("Stray Show", 200), ("Movie Show", 210)],
        media: vec![
            media(200, Some(12), "FINISHED", None, "Stray Show", &[("SEQUEL", 201, "TV", Some(12))]),
            media(201, Some(12), "FINISHED", None, "Stray Show II", &[]),
            media(210, Some(13), "FINISHED", None, "Movie Show", &[]),
        ],
        ..Default::default()
    };
    let t = setup("count_stray", fake);
    let mut eps = eps_of(1, 1..=13, "Stray Show");
    eps.extend(eps_of(2, 1..=12, "Stray Show"));
    t.title(12, "Stray Show", &eps);
    t.title(13, "Movie Show", &[ep(1, 1.0, "Movie Show - The Movie.mkv"), ep(3, 5.0, "Movie Show - S03E05.mkv")]);
    t.run();
    let s1 = t.map(12, 1);
    assert!(s1.count.is_none(), "not 13 of 24: {:?}", s1.count);
    assert!(t.map(12, 2).count.is_none(), "and season 2 isn't counted against the wrong entry");
    let d = t.lib.get_title(13).unwrap();
    assert!(d.title_count.is_none());
    assert!(d.season_mappings.iter().all(|m| m.kind != "absolute"), "no titles from an absolute guess either");
}

#[test]
fn titles_once_mapped_as_absolute_are_looked_at_again_once() {
    let fake = Fake { shows: vec![("Arc Show", 160)], media: vec![media(160, Some(30), "FINISHED", None, "Arc Show", &[])], ..Default::default() };
    let t = setup("count_repair", fake);
    let mut eps = eps_of(1, 1..=10, "Arc Show");
    eps.extend(eps_of(2, 11..=20, "Arc Show"));
    t.title(14, "Arc Show", &eps);
    t.run();
    let conn = t.lib.db().conn().unwrap();
    conn.execute("DELETE FROM settings WHERE key = 'episode_titles_absolute_repair_v1'", []).unwrap();
    sweep(&conn);
    assert_eq!(next_due(&conn, now_unix()).unwrap().1, 1, "requeued");
    t.run();
    sweep(&conn);
    assert_eq!(next_due(&conn, now_unix()).unwrap().1, 0, "once only");
}

/// Found on the test library (a dark fantasy): three arc movies filed as S01E01-03 under the
/// 25-episode TV series' poster. Files that run far longer than its episodes don't count.
#[test]
fn files_far_longer_than_the_entrys_episodes_are_not_counted() {
    let with_minutes = |(id, json): (i64, String), minutes: i64| {
        let mut v: serde_json::Value = serde_json::from_str(&json).unwrap();
        v["data"]["Media"]["duration"] = serde_json::json!(minutes);
        (id, v.to_string())
    };
    let fake = Fake {
        shows: vec![("Film Show", 220), ("Tv Show", 230)],
        media: vec![
            with_minutes(media(220, Some(25), "FINISHED", None, "Film Show", &[]), 24),
            with_minutes(media(230, Some(12), "FINISHED", None, "Tv Show", &[]), 24),
        ],
        ..Default::default()
    };
    let t = setup("count_minutes", fake);
    t.title(15, "Film Show", &eps_of(1, 1..=3, "Film Show"));
    t.title(16, "Tv Show", &eps_of(1, 1..=3, "Tv Show"));
    let conn = t.lib.db().conn().unwrap();
    conn.execute("UPDATE episodes SET duration_ms = 92 * 60000 WHERE title_id = 15", []).unwrap();
    conn.execute("UPDATE episodes SET duration_ms = 23 * 60000 WHERE title_id = 16", []).unwrap();
    t.run();
    let s = t.map(15, 1);
    assert!(s.count.is_none());
    assert!(s.count_reason.as_deref().unwrap().contains("92 min"), "{:?}", s.count_reason);
    assert_eq!(t.map(16, 1).count.unwrap().missing, 9, "ordinary episodes count as before");
}

/// What the hand-check against AniList found on the test library, one guard each.
#[test]
fn guards_from_the_hand_check() {
    let with = |(id, json): (i64, String), format: &str| {
        let mut v: serde_json::Value = serde_json::from_str(&json).unwrap();
        v["data"]["Media"]["format"] = serde_json::json!(format);
        (id, v.to_string())
    };
    let fake = Fake {
        shows: vec![("Later Show", 300), ("Ova Gap Show", 310), ("Movie Root", 320), ("Split Show", 330), ("Long Split", 340)],
        media: vec![
            // a talky franchise: the folder's match is "Second Season"
            media(300, Some(26), "FINISHED", None, "Later Show Second Season", &[("PREQUEL", 299, "TV", Some(12))]),
            // Spikeball: season 4's two files are the OVA AniList puts between seasons
            media(310, Some(12), "FINISHED", None, "Ova Gap Show", &[("SEQUEL", 311, "OVA", Some(2))]),
            with(media(311, Some(2), "FINISHED", None, "Ova Gap OVA", &[("SEQUEL", 312, "TV", Some(13))]), "OVA"),
            media(312, Some(13), "FINISHED", None, "Ova Gap Show 2", &[]),
            // a ninja film: matched to the movie, the series is its sequel
            with(media(320, Some(1), "FINISHED", None, "Movie Root", &[("SEQUEL", 321, "TV", Some(13))]), "MOVIE"),
            media(321, Some(13), "FINISHED", None, "Movie Root: The Series", &[]),
            // One-Kick Man S3 - 06 filed as season 1
            media(330, Some(12), "FINISHED", None, "Split Show", &[]),
            // Ginpachi: one 201-episode entry split by the release into seasons
            media(340, Some(201), "FINISHED", None, "Long Split", &[("SEQUEL", 341, "TV", Some(51))]),
            media(341, Some(51), "FINISHED", None, "Long Split'", &[]),
        ],
        ..Default::default()
    };
    let t = setup("count_guards", fake);
    t.title(20, "Later Show", &eps_of(1, 1..=15, "Later Show"));
    let mut eps = eps_of(1, 1..=12, "Ova Gap Show");
    eps.extend(eps_of(2, 1..=2, "Ova Gap Show"));
    t.title(21, "Ova Gap Show", &eps);
    t.title(22, "Movie Root", &eps_of(1, 1..=13, "Movie Root"));
    t.title(23, "Split Show", &[ep(1, 6.0, "Split Show S3 - 06.mkv"), ep(1, 7.0, "Split Show S3 - 07.mkv")]);
    let mut eps = eps_of(1, 1..=49, "Long Split");
    eps.extend(eps_of(2, 1..=50, "Long Split"));
    t.title(25, "Long Split", &eps);
    t.run();
    let why = |id: i64, s: i64| {
        let m = t.map(id, s);
        assert!(m.count.is_none(), "title {id} S{s} should not count: {:?}", m.count);
        m.count_reason.unwrap()
    };
    assert!(why(20, 1).contains("later season"), "{}", why(20, 1));
    assert_eq!(t.map(21, 1).count.unwrap().missing, 0, "season 1 counts");
    assert!(why(21, 2).contains("fit “Ova Gap OVA” too"), "{}", why(21, 2));
    assert!(why(22, 1).contains("don't fit"), "no split cour from a movie: {}", why(22, 1));
    assert!(why(23, 1).contains("don't fit"), "a season starts at 1: {}", why(23, 1));
    assert!(why(25, 1).contains("the rest of"), "{}", why(25, 1));
    assert!(why(25, 2).contains("earlier season"), "{}", why(25, 2));
}

#[test]
fn a_single_numbered_file_is_too_little_to_count() {
    let fake = Fake { shows: vec![("Kite Show", 350)], media: vec![media(350, Some(2), "FINISHED", None, "Kite Show", &[])], ..Default::default() };
    let t = setup("count_single", fake);
    t.title(26, "Kite Show", &[ep(1, 1.0, "Kite Show (1998).mkv")]);
    t.run();
    let m = t.map(26, 1);
    assert!(m.count.is_none() && m.count_reason.unwrap().contains("single"));
}

#[test]
fn a_season_numbered_from_zero_is_not_one_short() {
    use std::collections::BTreeSet;
    let count = |official: i64| crate::types::EpisodeCount {
        kind: "sequel".into(),
        anilist_id: 1,
        mal_id: None,
        official: Some(official),
        aired: None,
        airing: false,
        first: 1,
        last: official,
        owned: 0,
        expected: 0,
        missing: 0,
    };
    // 0…12 on disk against an entry of 13 that counts its episode 0: complete
    let mut c = count(13);
    finish_count(&mut c, &(1..=12).collect::<BTreeSet<_>>(), true);
    assert_eq!((c.owned, c.expected, c.missing), (13, 13, 0));
    // without the episode 0 it really is one short
    let mut c = count(13);
    finish_count(&mut c, &(1..=12).collect::<BTreeSet<_>>(), false);
    assert_eq!((c.owned, c.missing), (12, 1));
    // a gap elsewhere: the episode 0 is an extra, the gap stays missing
    let mut c = count(13);
    finish_count(&mut c, &(1..=13).filter(|n| *n != 5).collect::<BTreeSet<_>>(), true);
    assert_eq!((c.owned, c.missing), (12, 1));
}

#[test]
fn a_release_numbered_through_two_seasons_shows_the_second_as_season_two() {
    let fake = Fake {
        shows: vec![("Doll Show", 190), ("Spy Show", 200)],
        media: vec![
            media(190, Some(12), "FINISHED", None, "Doll Show", &[("SEQUEL", 191, "TV", Some(12))]),
            media(191, Some(12), "FINISHED", None, "Doll Show Season 2", &[]),
            media(200, Some(12), "FINISHED", None, "Spy Show", &[("SEQUEL", 201, "TV", Some(13))]),
            media(201, Some(13), "FINISHED", None, "Spy Show Cour 2", &[("SEQUEL", 202, "TV", Some(12))]),
            media(202, Some(12), "FINISHED", None, "Spy Show Season 2", &[]),
        ],
        kitsu: vec![(190, Some(12), numbered(1..=12, "Doll")), (191, Some(12), numbered(1..=12, "Doll II"))],
        ..Default::default()
    };
    let t = setup("count_shift", fake);
    // a cosplay show: one release's 1 … 23, another's S02E12
    let mut eps = eps_of(1, 1..=23, "Doll Show");
    eps.push(ep(2, 12.0, "[Group] Doll Show - S02E12.mkv"));
    t.title(8, "Doll Show", &eps);
    // a spy family comedy: a two-cour first season and a real season 2 from 1 stay as they are
    let mut eps = eps_of(1, 1..=25, "Spy Show");
    eps.extend(eps_of(2, 1..=12, "Spy Show"));
    t.title(9, "Spy Show", &eps);
    t.run();

    let shown = t.shown(8);
    let of = |s: i64| shown.iter().filter(|e| e.0 == s).map(|e| e.1 as i64).collect::<Vec<_>>();
    assert_eq!(of(1), (1..=12).collect::<Vec<_>>());
    assert_eq!(of(2), (1..=12).collect::<Vec<_>>());
    let d = t.lib.get_title(8).unwrap();
    let first_of_two = d.episodes.iter().find(|e| e.season == 2 && e.episode_number == 1.0).unwrap();
    assert!(first_of_two.file_name.ends_with("Doll Show - 13.mkv"), "{}", first_of_two.file_name);
    assert_eq!(t.at(8, 2, 1.0), "Doll II 1", "titles mapped as shown");
    assert_eq!(t.at(8, 1, 12.0), "Doll 12");
    let c1 = t.map(8, 1).count.unwrap();
    let c2 = t.map(8, 2).count.unwrap();
    assert_eq!((c1.anilist_id, c1.owned, c1.missing), (190, 12, 0));
    assert_eq!((c2.anilist_id, c2.owned, c2.missing), (191, 12, 0));

    // marking season 2 watched marks the moved files too, and only season 2
    t.lib.set_title_watched_bulk(8, true, Some(2)).unwrap();
    let d = t.lib.get_title(8).unwrap();
    assert!(d.episodes.iter().filter(|e| e.season == 2).all(|e| e.watched));
    assert!(d.episodes.iter().filter(|e| e.season == 1).all(|e| !e.watched));

    let shown = t.shown(9);
    assert_eq!(shown.iter().filter(|e| e.0 == 1).count(), 25, "no shift into a season that has its own 1 … 12");
    assert_eq!(t.map(9, 1).count.unwrap().kind, "split");
}
