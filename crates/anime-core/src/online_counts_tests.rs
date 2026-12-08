//! Tests for the episode tracker's count mapping (`online_titles.rs`, "episode counts"), through
//! the same local AniList / Kitsu mock as the titles tests.

use super::tests::*;
use super::*;

/// (official, aired, airing, owned, expected, missing) of a season's count.
fn nums(c: &crate::types::EpisodeCount) -> (Option<i64>, Option<i64>, bool, i64, i64, i64) {
    (c.official, c.aired, c.airing, c.owned, c.expected, c.missing)
}

/// A title's count on the Missing wall (`get_library`, `missing_counts`), checked against what
/// its details page sums: the wall and the page must never disagree.
fn wall_missing(t: &T, id: i64) -> i64 {
    let d = t.lib.get_title(id).unwrap();
    let page: i64 = d.season_mappings.iter().filter_map(|m| m.count.as_ref()).chain(d.title_count.as_ref()).map(|c| c.missing).sum();
    for c in d.season_mappings.iter().filter_map(|m| m.count.as_ref()).chain(d.title_count.as_ref()) {
        assert_eq!(c.missing, c.missing_numbers.len() as i64, "{c:?}");
    }
    let card = t.lib.get_library().unwrap().titles.into_iter().find(|c| c.id == id).unwrap();
    assert_eq!(card.missing, page, "the card");
    assert_eq!(t.lib.missing_counts().unwrap().get(&id).copied().unwrap_or(0), page, "missing_counts");
    page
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
    eps.push(ep(1, 0.0, "Gap Show - 00 - Before the Ferry Bell.mkv")); // an extra: no effect
    eps.extend(eps_of(2, 1..=10, "Gap Show"));
    t.title(1, "Gap Show", &eps);
    t.run();
    let s1 = t.map(1, 1);
    assert_eq!(s1.kind, "refused", "titles keep the strict rules");
    let c = s1.count.expect("season 1 counts though incomplete");
    assert_eq!((c.kind.as_str(), c.anilist_id, c.mal_id), ("sequel", 100, Some(5100)));
    assert_eq!(nums(&c), (Some(12), None, false, 4, 12, 8));
    assert_eq!(c.missing_numbers, (5..=12).collect::<Vec<_>>());
    assert_eq!((c.first, c.last), (1, 12));
    assert_eq!(wall_missing(&t, 1), 8);
    let c2 = t.map(1, 2).count.expect("season 2 still identified");
    assert_eq!((c2.anilist_id, c2.official, c2.owned, c2.missing), (101, Some(10), 10, 0));
    assert_eq!(t.at(1, 1, 1.0), "Episode 1", "no titles from a count-only mapping");
    // a file that goes missing no longer counts as owned
    t.lib.db().conn().unwrap().execute("UPDATE episodes SET missing = 1 WHERE title_id = 1 AND season = 2 AND episode_number = 3", []).unwrap();
    let c2 = t.map(1, 2).count.unwrap();
    assert_eq!((c2.owned, c2.missing, c2.missing_numbers.as_slice()), (9, 1, &[3][..]));
    assert_eq!(wall_missing(&t, 1), 9, "the wall follows the files");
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
    assert_eq!(c.missing_numbers, std::iter::once(15).chain(21..=30).collect::<Vec<_>>());
    assert_eq!(wall_missing(&t, 8), 11, "a whole-title count, not doubled by its seasons");
    assert_eq!(wall_missing(&t, 10), 0, "no count, nothing missing");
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
            about(media(195, Some(4), "FINISHED", None, "Saga Show", &[("SEQUEL", 196, "TV", Some(4))]), "Part one.", &["Fantasy"], 78, 2017, "Studio Brindle"),
            about(media(196, Some(4), "FINISHED", None, "Saga Show II", &[]), "Part two.", &["Fantasy"], 79, 2019, "Studio Brindle"),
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
    assert_eq!(s2.about.as_ref().map(|a| (a.anilist_id, a.year)), Some((196, Some(2019))), "the count's entry");
    assert_eq!(t.run(), 0);
}

/// An OVA filed as S01E11 under a 10-episode first season is no split cour with season 2, and
/// two one-file seasons are no absolute numbering.
#[test]
fn a_stray_number_is_no_split_cour_and_single_files_are_no_absolute_numbering() {
    let fake = Fake {
        shows: vec![("Stray Show", 200), ("Movie Show", 210)],
        media: vec![
            media(200, Some(10), "FINISHED", None, "Stray Show", &[("SEQUEL", 201, "TV", Some(10))]),
            media(201, Some(10), "FINISHED", None, "Stray Show II", &[]),
            media(210, Some(11), "FINISHED", None, "Movie Show", &[]),
        ],
        ..Default::default()
    };
    let t = setup("count_stray", fake);
    let mut eps = eps_of(1, 1..=11, "Stray Show");
    eps.extend(eps_of(2, 1..=10, "Stray Show"));
    t.title(12, "Stray Show", &eps);
    t.title(13, "Movie Show", &[ep(1, 1.0, "Movie Show - The Movie.mkv"), ep(3, 4.0, "Movie Show - S03E04.mkv")]);
    t.run();
    let s1 = t.map(12, 1);
    assert!(s1.count.is_none(), "not 11 of 20: {:?}", s1.count);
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

/// Three movies filed as S01E01-03 under a TV series' poster: files that run far longer than
/// its episodes don't count.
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
            with_minutes(media(220, Some(22), "FINISHED", None, "Film Show", &[]), 24),
            with_minutes(media(230, Some(11), "FINISHED", None, "Tv Show", &[]), 24),
        ],
        ..Default::default()
    };
    let t = setup("count_minutes", fake);
    t.title(15, "Film Show", &eps_of(1, 1..=3, "Film Show"));
    t.title(16, "Tv Show", &eps_of(1, 1..=3, "Tv Show"));
    let conn = t.lib.db().conn().unwrap();
    conn.execute("UPDATE episodes SET duration_ms = 104 * 60000 WHERE title_id = 15", []).unwrap();
    conn.execute("UPDATE episodes SET duration_ms = 23 * 60000 WHERE title_id = 16", []).unwrap();
    t.run();
    let s = t.map(15, 1);
    assert!(s.count.is_none());
    assert!(s.count_reason.as_deref().unwrap().contains("104 min"), "{:?}", s.count_reason);
    assert_eq!(t.map(16, 1).count.unwrap().missing, 8, "ordinary episodes count as before");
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
            // a franchise folder whose match is its "Second Season"
            media(300, Some(22), "FINISHED", None, "Later Show Second Season", &[("PREQUEL", 299, "TV", Some(10))]),
            // season 2's two files are the OVA AniList puts between seasons
            media(310, Some(10), "FINISHED", None, "Ova Gap Show", &[("SEQUEL", 311, "OVA", Some(2))]),
            with(media(311, Some(2), "FINISHED", None, "Ova Gap OVA", &[("SEQUEL", 312, "TV", Some(11))]), "OVA"),
            media(312, Some(11), "FINISHED", None, "Ova Gap Show 2", &[]),
            // a film: matched to the movie, the series is its sequel
            with(media(320, Some(1), "FINISHED", None, "Movie Root", &[("SEQUEL", 321, "TV", Some(11))]), "MOVIE"),
            media(321, Some(11), "FINISHED", None, "Movie Root: The Series", &[]),
            // a third season's 05 and 06 filed as season 1
            media(330, Some(10), "FINISHED", None, "Split Show", &[]),
            // one 188-episode entry split by the release into seasons
            media(340, Some(188), "FINISHED", None, "Long Split", &[("SEQUEL", 341, "TV", Some(48))]),
            media(341, Some(48), "FINISHED", None, "Long Split'", &[]),
        ],
        ..Default::default()
    };
    let t = setup("count_guards", fake);
    t.title(20, "Later Show", &eps_of(1, 1..=13, "Later Show"));
    let mut eps = eps_of(1, 1..=10, "Ova Gap Show");
    eps.extend(eps_of(2, 1..=2, "Ova Gap Show"));
    t.title(21, "Ova Gap Show", &eps);
    t.title(22, "Movie Root", &eps_of(1, 1..=11, "Movie Root"));
    t.title(23, "Split Show", &[ep(1, 5.0, "Split Show S3 - 05.mkv"), ep(1, 6.0, "Split Show S3 - 06.mkv")]);
    let mut eps = eps_of(1, 1..=46, "Long Split");
    eps.extend(eps_of(2, 1..=47, "Long Split"));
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
        missing_numbers: Vec::new(),
        kinds: Default::default(),
        skipped: 0,
        skipped_numbers: Vec::new(),
    };
    // 0…12 on disk against an entry of 13 that counts its episode 0: complete
    let mut c = count(13);
    finish_count(&mut c, &(1..=12).collect::<BTreeSet<_>>(), true, None);
    assert_eq!((c.owned, c.expected, c.missing), (13, 13, 0));
    assert!(c.missing_numbers.is_empty(), "the episode 0 stands in for 13");
    // without the episode 0 it really is one short
    let mut c = count(13);
    finish_count(&mut c, &(1..=12).collect::<BTreeSet<_>>(), false, None);
    assert_eq!((c.owned, c.missing, c.missing_numbers.as_slice()), (12, 1, &[13][..]));
    // a gap elsewhere: the episode 0 is an extra, the gap stays missing
    let mut c = count(13);
    finish_count(&mut c, &(1..=13).filter(|n| *n != 5).collect::<BTreeSet<_>>(), true, None);
    assert_eq!((c.owned, c.missing, c.missing_numbers.as_slice()), (12, 1, &[5][..]));
}

#[test]
fn a_release_numbered_through_two_seasons_shows_the_second_as_season_two() {
    let fake = Fake {
        shows: vec![("Kiln Show", 190), ("Oar Show", 200)],
        media: vec![
            media(190, Some(10), "FINISHED", None, "Kiln Show", &[("SEQUEL", 191, "TV", Some(10))]),
            media(191, Some(10), "FINISHED", None, "Kiln Show Season 2", &[]),
            media(200, Some(11), "FINISHED", None, "Oar Show", &[("SEQUEL", 201, "TV", Some(12))]),
            media(201, Some(12), "FINISHED", None, "Oar Show Cour 2", &[("SEQUEL", 202, "TV", Some(11))]),
            media(202, Some(11), "FINISHED", None, "Oar Show Season 2", &[]),
        ],
        kitsu: vec![(190, Some(10), numbered(1..=10, "Kiln")), (191, Some(10), numbered(1..=10, "Kiln II"))],
        ..Default::default()
    };
    let t = setup("count_shift", fake);
    // a pottery show: one release's 1 … 19, another's S02E10
    let mut eps = eps_of(1, 1..=19, "Kiln Show");
    eps.push(ep(2, 10.0, "[Tinsel] Kiln Show - S02E10.mkv"));
    t.title(8, "Kiln Show", &eps);
    // a rowing drama: a two-cour first season and a real season 2 from 1 stay as they are
    let mut eps = eps_of(1, 1..=23, "Oar Show");
    eps.extend(eps_of(2, 1..=11, "Oar Show"));
    t.title(9, "Oar Show", &eps);
    t.run();

    let shown = t.shown(8);
    let of = |s: i64| shown.iter().filter(|e| e.0 == s).map(|e| e.1 as i64).collect::<Vec<_>>();
    assert_eq!(of(1), (1..=10).collect::<Vec<_>>());
    assert_eq!(of(2), (1..=10).collect::<Vec<_>>());
    let d = t.lib.get_title(8).unwrap();
    let first_of_two = d.episodes.iter().find(|e| e.season == 2 && e.episode_number == 1.0).unwrap();
    assert!(first_of_two.file_name.ends_with("Kiln Show - 11.mkv"), "{}", first_of_two.file_name);
    assert_eq!(t.at(8, 2, 1.0), "Kiln II 1", "titles mapped as shown");
    assert_eq!(t.at(8, 1, 10.0), "Kiln 10");
    let c1 = t.map(8, 1).count.unwrap();
    let c2 = t.map(8, 2).count.unwrap();
    assert_eq!((c1.anilist_id, c1.owned, c1.missing), (190, 10, 0));
    assert_eq!((c2.anilist_id, c2.owned, c2.missing), (191, 10, 0));
    assert_eq!(wall_missing(&t, 8), 0, "the wall counts the files where the page shows them");

    // marking season 2 watched marks the moved files too, and only season 2
    t.lib.set_title_watched_bulk(8, true, Some(2)).unwrap();
    let d = t.lib.get_title(8).unwrap();
    assert!(d.episodes.iter().filter(|e| e.season == 2).all(|e| e.watched));
    assert!(d.episodes.iter().filter(|e| e.season == 1).all(|e| !e.watched));

    let shown = t.shown(9);
    assert_eq!(shown.iter().filter(|e| e.0 == 1).count(), 23, "no shift into a season that has its own 1 … 11");
    assert_eq!(t.map(9, 1).count.unwrap().kind, "split");
}

#[test]
fn a_show_kept_off_the_missing_wall_stays_off_until_listed_again() {
    let fake = Fake {
        shows: vec![("Skip Show", 120)],
        media: vec![media(120, Some(12), "FINISHED", None, "Skip Show", &[])],
        ..Default::default()
    };
    let t = setup("count_hidden", fake);
    t.title(1, "Skip Show", &eps_of(1, 1..=12, "Skip Show").into_iter().filter(|e| e.1 != 7.0).collect::<Vec<_>>());
    t.run();
    let card = |t: &T| t.lib.get_library().unwrap().titles.into_iter().find(|c| c.id == 1).unwrap();
    assert_eq!((card(&t).missing, card(&t).missing_hidden), (1, false));
    let ev = t.lib.subscribe();
    t.lib.set_missing_hidden(1, true).unwrap();
    assert!(matches!(ev.try_recv(), Ok(crate::CoreEvent::TitleChanged { title_id: 1 })));
    assert_eq!((card(&t).missing, card(&t).missing_hidden), (1, true), "still counted, only kept off the wall");
    assert_eq!(t.lib.get_title(1).unwrap().season_mappings[0].count.as_ref().unwrap().missing_numbers, [7]);
    t.lib.set_missing_hidden(1, false).unwrap();
    assert!(!card(&t).missing_hidden);
    assert!(t.lib.set_missing_hidden(99, true).is_err(), "no such title");
}

// ------------------------------------------------------------------------ filler / recap --

#[test]
fn missing_filler_and_recap_episodes_are_no_gap_and_owned_ones_are_tagged() {
    let fake = Fake {
        shows: vec![("Filler Show", 130)],
        media: vec![media(130, Some(12), "FINISHED", None, "Filler Show", &[])],
        // MAL id = AniList id + 5000
        mal: vec![(5130, numbered(1..=12, "Filler Show"))],
        mal_kinds: vec![(5130, vec![(4, "Filler"), (5, "Recap"), (7, "Filler"), (11, "Filler"), (12, "Filler")])],
        ..Default::default()
    };
    let t = setup("kinds_count", fake);
    let mut eps: Vec<Ep> = eps_of(1, 1..=12, "Filler Show").into_iter().filter(|e| ![4.0, 5.0, 9.0, 11.0, 12.0].contains(&e.1)).collect();
    // one file holding both 11 and 12 (both filler)
    eps.push((1, 11.0, "[Grp] Filler Show - 11-12.mkv".into(), None));
    t.title(1, "Filler Show", &eps);
    t.lib.db().conn().unwrap().execute("UPDATE episodes SET episode_end = 12 WHERE title_id = 1 AND episode_number = 11", []).unwrap();
    t.run();
    let before = t.map(1, 1).count.unwrap();
    assert_eq!(before.missing_numbers, [4, 5, 9], "no markers yet: every gap counts");
    assert_eq!(t.kinds(), 1, "one entry to read");
    assert_eq!(t.kinds(), 0, "a finished entry is read once");
    let c = t.map(1, 1).count.unwrap();
    assert_eq!(c.missing_numbers, [9], "the filler 4 and the recap 5 are left out");
    assert_eq!((c.skipped, c.skipped_numbers.as_slice()), (2, &[4, 5][..]));
    assert_eq!(c.owned, 9, "owned is still what is on disk");
    assert_eq!(wall_missing(&t, 1), 1, "the wall and the badge agree");
    let tags: Vec<(f64, Option<String>)> = t.lib.get_title(1).unwrap().episodes.into_iter().map(|e| (e.episode_number, e.episode_type)).collect();
    assert_eq!(tags.iter().find(|e| e.0 == 7.0).unwrap().1.as_deref(), Some("filler"));
    assert_eq!(tags.iter().find(|e| e.0 == 11.0).unwrap().1.as_deref(), Some("filler"), "a two-episode file of filler");
    assert!(tags.iter().filter(|e| ![7.0, 11.0].contains(&e.0)).all(|e| e.1.is_none()), "{tags:?}");
}

#[test]
fn a_show_whose_only_gaps_are_filler_leaves_the_missing_wall() {
    let fake = Fake {
        shows: vec![("Canon Show", 140)],
        media: vec![media(140, Some(6), "FINISHED", None, "Canon Show", &[])],
        mal: vec![(5140, numbered(1..=6, "Canon Show"))],
        mal_kinds: vec![(5140, vec![(3, "Filler")])],
        ..Default::default()
    };
    let t = setup("kinds_wall", fake);
    t.title(1, "Canon Show", &eps_of(1, 1..=6, "Canon Show").into_iter().filter(|e| e.1 != 3.0).collect::<Vec<_>>());
    t.run();
    assert_eq!(wall_missing(&t, 1), 1);
    t.kinds();
    assert_eq!(wall_missing(&t, 1), 0);
    assert!(!t.lib.missing_counts().unwrap().contains_key(&1), "off the Missing wall");
}

#[test]
fn a_recut_counts_the_original_episodes_its_files_list() {
    let fake = Fake {
        shows: vec![("Recut Show", 150)],
        media: vec![media(150, Some(12), "FINISHED", None, "Recut Show", &[])],
        mal: vec![(5150, numbered(1..=12, "Recut Show"))],
        mal_kinds: vec![(5150, vec![(6, "Filler"), (9, "Recap"), (10, "Recap")])],
        ..Default::default()
    };
    let t = setup("kinds_recut", fake);
    // 5 is split between the second file and the third
    let files = ["[1,2]", "[3-5]", "[5,7]", "[9, 10]", "[11-12]"];
    let eps: Vec<Ep> = files.iter().enumerate().map(|(i, l)| ep(1, i as f64 + 1.0, &format!("Recut Show - S01E{:02} {l}.mkv", i + 1))).collect();
    t.title(1, "Recut Show", &eps);
    t.run();
    let c = t.map(1, 1).count.unwrap();
    assert_eq!((c.owned, c.missing_numbers.as_slice()), (10, &[6, 8][..]), "owned are the originals, not 1…5");
    t.kinds();
    let c = t.map(1, 1).count.unwrap();
    assert_eq!((c.missing_numbers.as_slice(), c.skipped_numbers.as_slice()), (&[8][..], &[6][..]));
    assert_eq!(wall_missing(&t, 1), 1);
    let d = t.lib.get_title(1).unwrap();
    assert_eq!(d.episodes.iter().map(|e| e.episode_number).collect::<Vec<_>>(), [1.0, 2.0, 3.0, 4.0, 5.0], "the files keep their numbers");
    let tag = |n: f64| d.episodes.iter().find(|e| e.episode_number == n).unwrap().episode_type.clone();
    assert_eq!(tag(4.0).as_deref(), Some("recap"), "[9, 10]: both recap");
    assert_eq!(tag(3.0), None, "[5,7] is canon");
    assert_eq!(tag(2.0), None);
    // AniSkip is asked about the first original a file holds, not the file's own number
    let conn = t.lib.db().conn().unwrap();
    let id = |n: f64| d.episodes.iter().find(|e| e.episode_number == n).unwrap().id;
    assert_eq!(crate::skip_times::aniskip_episode(&conn, id(4.0)), Some((5150, 9)), "[9, 10]");
    assert_eq!(crate::skip_times::aniskip_episode(&conn, id(2.0)), Some((5150, 3)), "[3-5]");
}

#[test]
fn an_edition_of_two_shorts_a_file_counts_its_files_and_asks_aniskip_for_each_files_first_short() {
    let fake = Fake {
        shows: vec![("Pair Shorts", 190)],
        media: vec![fields(media(190, Some(6), "FINISHED", None, "Pair Shorts", &[]), json!({ "format": "TV_SHORT", "duration": 5 }))],
        kitsu: vec![(190, Some(6), named(&["Alpha", "Beta", "Gamma", "Delta", "Epsilon", "Zeta"]))],
        ..Default::default()
    };
    let t = setup("bundle_of_two", fake);
    // six five-minute shorts, two to a ten-minute file
    t.title(1, "Pair Shorts", &eps_of(1, 1..=3, "Pair Shorts"));
    t.lib.db().conn().unwrap().execute("UPDATE episodes SET duration_ms = 10 * 60000 WHERE title_id = 1", []).unwrap();
    t.run();
    assert_eq!(t.at(1, 1, 2.0), "Gamma / Delta");
    let c = t.map(1, 1).count.unwrap();
    assert_eq!((c.official, c.owned, c.missing), (Some(3), 3, 0), "the three files are the whole edition: {c:?}");
    assert_eq!(wall_missing(&t, 1), 0);
    let conn = t.lib.db().conn().unwrap();
    let id = |n: i64| -> i64 { conn.query_row("SELECT id FROM episodes WHERE episode_number = ?1", [n], |r| r.get(0)).unwrap() };
    assert_eq!(crate::skip_times::aniskip_episode(&conn, id(1)), Some((5190, 1)));
    assert_eq!(crate::skip_times::aniskip_episode(&conn, id(2)), Some((5190, 3)), "the second file holds shorts 3 and 4");
    assert_eq!(crate::skip_times::aniskip_episode(&conn, id(3)), Some((5190, 5)));
}

#[test]
fn crc_tags_and_part_lists_are_no_recut() {
    use crate::episode_kinds::recut_list;
    assert_eq!(recut_list("Starwell Courier - S02E05 [6,7].mkv"), Some(vec![6, 7]));
    assert_eq!(recut_list("Starwell Courier - S02E09 [11-13].mkv"), Some(vec![11, 12, 13]));
    assert_eq!(recut_list("Starwell Courier - S02E04 [5].mkv"), Some(vec![5]));
    assert_eq!(recut_list("X - 01 [ 3 - 5 , 7 ].mp4"), Some(vec![3, 4, 5, 7]));
    for no in [
        "[Grp] Show - 01 [34979618].mkv",
        "[Grp] Show - 01 [2214854].mkv",
        "[Grp] Show - 01 [D0A4AD9B].mkv",
        "[Grp] Show - 01 [1080p].mkv",
        "Show - 01 [12345].mkv",
        "Show - 01 [3-1].mkv",
        "Show - 01 [0].mkv",
        "Show - 01 [1-2-3].mkv",
        "Show - 01 [1] extra.mkv",
        "Show - 01 [1,].mkv",
    ] {
        assert_eq!(recut_list(no), None, "{no}");
    }

    // a season of CRC-tagged files counts its own numbers
    let fake = Fake {
        shows: vec![("Crc Show", 160)],
        media: vec![media(160, Some(4), "FINISHED", None, "Crc Show", &[])],
        ..Default::default()
    };
    let t = setup("kinds_crc", fake);
    let crcs = ["07038465", "01650652", "4FD9A9C1"];
    let eps: Vec<Ep> = crcs.iter().enumerate().map(|(i, c)| ep(1, i as f64 + 1.0, &format!("[Grp] Crc Show - {:02} [{c}].mkv", i + 1))).collect();
    t.title(1, "Crc Show", &eps);
    t.run();
    let c = t.map(1, 1).count.unwrap();
    assert_eq!((c.owned, c.missing_numbers.as_slice()), (3, &[4][..]));

    // lists that don't climb file by file (the same "[1]" on each) are no recut either
    let fake = Fake {
        shows: vec![("Same Show", 170)],
        media: vec![media(170, Some(4), "FINISHED", None, "Same Show", &[])],
        ..Default::default()
    };
    let t = setup("kinds_same", fake);
    let eps: Vec<Ep> = (1..=4).map(|i| ep(1, i as f64, &format!("Same Show - {i:02} [1].mkv"))).collect();
    t.title(1, "Same Show", &eps);
    t.run();
    let c = t.map(1, 1).count.unwrap();
    assert_eq!((c.owned, c.missing), (4, 0));
}

#[test]
fn markers_land_on_local_numbers_through_the_count_parts() {
    use crate::episode_kinds::{local_kinds, Marks};
    let mut marks = Marks::new();
    marks.insert(1, [(2, "filler")].into_iter().collect());
    marks.insert(2, [(3, "recap"), (20, "filler")].into_iter().collect());
    marks.insert(3, [(9, "filler"), (13, "filler")].into_iter().collect());
    // a split cour: the second entry's 3 is local 15; its 20 is past the season
    let split = json!([{ "mal_id": 1, "first": 1, "last": 12 }, { "mal_id": 2, "first": 13, "last": 24 }]);
    let got = local_kinds(&split, &marks);
    assert_eq!(got.into_iter().collect::<Vec<_>>(), vec![(2, "filler".to_string()), (15, "recap".to_string())]);
    // a season holding episodes 8…12 of an entry, numbered 1…5
    let stretch = json!([{ "mal_id": 3, "first": 1, "last": 5, "entry_first": 8 }]);
    assert_eq!(local_kinds(&stretch, &marks).into_iter().collect::<Vec<_>>(), vec![(2, "filler".to_string())]);
    // an edition joining episodes into one file has no one-to-one numbers
    let bundled = json!([{ "mal_id": 3, "first": 1, "last": 6, "bundle": 2 }]);
    assert!(local_kinds(&bundled, &marks).is_empty());
}

/// A source whose MyAnimeList is out of reach.
struct MalDown;

impl MetaSource for MalDown {
    fn anilist_match(&self, _: &str, _: i64) -> Result<Option<i64>, ArtFinderError> {
        Err(ArtFinderError("down".into()))
    }
    fn media(&self, _: i64) -> Result<Option<MediaInfo>, ArtFinderError> {
        Err(ArtFinderError("down".into()))
    }
    fn kitsu_episodes(&self, _: i64, _: Option<i64>) -> Result<Option<ProviderList>, ArtFinderError> {
        Err(ArtFinderError("down".into()))
    }
    fn mal_episodes(&self, _: i64) -> Result<Option<Vec<ProviderEpisode>>, ArtFinderError> {
        Err(ArtFinderError("myanimelist: timed out".into()))
    }
}

#[test]
fn a_network_error_leaves_the_markers_as_they_were() {
    let fake = Fake {
        shows: vec![("Down Show", 180)],
        media: vec![media(180, Some(4), "RELEASING", Some(5), "Down Show", &[])],
        mal: vec![(5180, numbered(1..=4, "Down Show"))],
        mal_kinds: vec![(5180, vec![(2, "Filler")])],
        ..Default::default()
    };
    let t = setup("kinds_down", fake);
    t.title(1, "Down Show", &eps_of(1, 1..=4, "Down Show").into_iter().filter(|e| e.1 != 2.0).collect::<Vec<_>>());
    t.run();
    t.kinds();
    assert_eq!(t.map(1, 1).count.unwrap().skipped_numbers, [2]);
    // airing: due again once its names would be; MyAnimeList is down then
    let conn = t.lib.db().conn().unwrap();
    conn.execute("UPDATE online_kinds_state SET fetched_at = fetched_at - ?1", [AIRING_RETRY_SECS + 1]).unwrap();
    let (want, due) = crate::episode_kinds::next_due(&conn, now_unix(), &Default::default()).unwrap();
    assert_eq!(due, 1, "an airing entry is read again");
    let was: i64 = conn.query_row("SELECT fetched_at FROM online_kinds_state", [], |r| r.get(0)).unwrap();
    assert!(matches!(crate::episode_kinds::fetch_one(t.lib.db(), &MalDown, &want.unwrap()), Err(Ok(_))));
    let still: i64 = conn.query_row("SELECT fetched_at FROM online_kinds_state", [], |r| r.get(0)).unwrap();
    assert_eq!(was, still, "nothing stored");
    assert_eq!(t.map(1, 1).count.unwrap().skipped_numbers, [2], "the markers stay");
}

// --------------------------------------------------------------------- a remaster's cut --

#[test]
fn says_remaster_matches_the_word_in_any_case() {
    assert!(says_remaster("Brassveil (Remastered)"));
    assert!(says_remaster("[Grp] Brassveil REMASTER - 03.mkv"));
    assert!(says_remaster("Brassveil_remaster_04.mkv"));
    assert!(!says_remaster("Brassveil - 05 - The Remasterpiece.mkv"), "a word, not a fragment");
    assert!(!says_remaster("Brassveil - 06 - Master of Rooks.mkv"));
}

#[test]
fn refused_count_reads_only_the_count_refusal() {
    let why = files_vs_entry(22, "Brassveil", "26");
    assert_eq!(refused_count("refused", Some(&why)), Some(22));
    assert_eq!(refused_count("sequel", Some(&why)), None, "a mapped season");
    assert_eq!(refused_count("refused", Some(&format!("an earlier season didn't map ({why})"))), None, "refused for another season's count");
    assert_eq!(refused_count("refused", Some("1 special file(s): too few to match with certainty")), None);
    assert_eq!(refused_count("refused", None), None);
}

/// A finished 26-episode entry and one title of the given files under it, looked at.
fn cut_title(tag: &str, name: &'static str, eps: &[Ep]) -> T {
    let fake = Fake {
        shows: vec![(name, 150)],
        media: vec![media(150, Some(26), "FINISHED", None, name, &[])],
        ..Default::default()
    };
    let t = setup(tag, fake);
    t.title(1, name, eps);
    t.run();
    t
}

/// The title's folder renamed (after the look: the fake answers the plain name).
fn rename_folder(t: &T, folder: &str) {
    t.lib.db().conn().unwrap().execute("UPDATE titles SET folder_path = ?1 WHERE id = 1", [folder]).unwrap();
}

fn set_missing(t: &T, season: i64, number: i64, missing: bool) {
    t.lib
        .db()
        .conn()
        .unwrap()
        .execute("UPDATE episodes SET missing = ?3 WHERE title_id = 1 AND season = ?1 AND episode_number = ?2", rusqlite::params![season, number, missing as i64])
        .unwrap();
}

#[test]
fn a_remasters_shorter_cut_leaves_the_originals_tail_off_the_wall() {
    let t = cut_title("remaster_cut", "Brassveil", &eps_of(1, 1..=22, "Brassveil"));
    rename_folder(&t, "x:/Brassveil (Remastered)");
    let s1 = t.map(1, 1);
    assert_eq!(refused_count(&s1.kind, s1.reason.as_deref()), Some(22), "{:?}", s1.reason);
    let c = s1.count.expect("still counted");
    assert_eq!(c.official, Some(26), "AniList's count stays as it is");
    assert_eq!((c.owned, c.expected, c.missing), (22, 22, 0));
    assert!(c.missing_numbers.is_empty(), "23–26 are the original's, not the remaster's");
    assert_eq!(wall_missing(&t, 1), 0, "off the Missing wall");
}

#[test]
fn files_gone_from_a_remasters_cut_since_the_look_are_missing() {
    let t = cut_title("remaster_gone", "Brassveil", &eps_of(1, 1..=22, "Brassveil"));
    rename_folder(&t, "x:/Brassveil (Remastered)");
    // the last file: the cut still ends at the 22 there were
    set_missing(&t, 1, 22, true);
    let c = t.map(1, 1).count.unwrap();
    assert_eq!((c.owned, c.expected, c.missing_numbers.as_slice()), (21, 22, &[22][..]));
    assert_eq!(wall_missing(&t, 1), 1);
    // the first: only it, not the original's tail
    set_missing(&t, 1, 22, false);
    set_missing(&t, 1, 1, true);
    assert_eq!(t.map(1, 1).count.unwrap().missing_numbers, [1]);
    // one between
    set_missing(&t, 1, 1, false);
    set_missing(&t, 1, 9, true);
    assert_eq!(t.map(1, 1).count.unwrap().missing_numbers, [9]);
    assert_eq!(wall_missing(&t, 1), 1);
}

#[test]
fn without_the_word_remaster_the_tail_is_still_missing() {
    let t = cut_title("remaster_none", "Tinwhistle", &eps_of(1, 1..=22, "Tinwhistle"));
    assert_eq!(t.map(1, 1).count.unwrap().missing_numbers, [23, 24, 25, 26]);
    assert_eq!(wall_missing(&t, 1), 4);
}

#[test]
fn a_remaster_with_a_gap_when_looked_at_is_no_cut() {
    // refused for its gap, not its count: what the cut would be is unknown
    let eps: Vec<Ep> = eps_of(1, 1..=22, "Pewterfall").into_iter().filter(|e| e.1 != 9.0).collect();
    let t = cut_title("remaster_gap_seen", "Pewterfall", &eps);
    rename_folder(&t, "x:/Pewterfall (Remastered)");
    let m = t.map(1, 1);
    assert_eq!(refused_count(&m.kind, m.reason.as_deref()), None, "{:?}", m.reason);
    assert_eq!(m.count.unwrap().missing_numbers, [9, 23, 24, 25, 26]);
}

#[test]
fn an_episode_file_name_saying_remastered_also_marks_the_cut() {
    // two seasons; the first 12 files of a 15-episode entry, the word in a second-season
    // episode's name
    let fake = Fake {
        shows: vec![("Quernlight", 170)],
        media: vec![
            media(170, Some(15), "FINISHED", None, "Quernlight", &[("SEQUEL", 171, "TV", Some(10))]),
            media(171, Some(10), "FINISHED", None, "Quernlight II", &[]),
        ],
        ..Default::default()
    };
    let t = setup("remaster_file", fake);
    let mut eps = eps_of(1, 1..=12, "Quernlight");
    eps.extend(eps_of(2, 1..=10, "Quernlight").into_iter().filter(|e| e.1 != 4.0));
    eps.push(ep(2, 4.0, "Quernlight - S02E04 - Remastered Lighthouse.mkv"));
    t.title(1, "Quernlight", &eps);
    t.run();
    let s1 = t.map(1, 1);
    assert_eq!(refused_count(&s1.kind, s1.reason.as_deref()), Some(12), "{:?}", s1.reason);
    let c = s1.count.unwrap();
    assert_eq!((c.official, c.expected, c.missing), (Some(15), 12, 0));
    assert_eq!(t.map(1, 2).count.unwrap().missing, 0);
    assert_eq!(wall_missing(&t, 1), 0);
}

#[test]
fn a_cut_ends_at_the_count_recorded_at_the_look() {
    use std::collections::BTreeSet;
    let mut c = crate::types::EpisodeCount {
        kind: "sequel".into(),
        anilist_id: 1,
        mal_id: None,
        official: Some(26),
        aired: None,
        airing: false,
        first: 1,
        last: 26,
        owned: 0,
        expected: 0,
        missing: 0,
        missing_numbers: Vec::new(),
        kinds: Default::default(),
        skipped: 0,
        skipped_numbers: Vec::new(),
    };
    finish_count(&mut c, &(2..=22).collect::<BTreeSet<_>>(), false, Some(22));
    assert_eq!(c.missing_numbers, [1], "the first gone: only it");
    finish_count(&mut c, &(1..=21).collect::<BTreeSet<_>>(), false, Some(22));
    assert_eq!(c.missing_numbers, [22], "the last gone: only it");
    finish_count(&mut c, &(1..=22).collect::<BTreeSet<_>>(), false, Some(22));
    assert!(c.missing_numbers.is_empty());
    finish_count(&mut c, &(1..=22).collect::<BTreeSet<_>>(), false, None);
    assert_eq!(c.missing_numbers, [23, 24, 25, 26], "no cut");
    finish_count(&mut c, &(1..=22).collect::<BTreeSet<_>>(), false, Some(30));
    assert_eq!(c.expected, 26, "a refusal for more files than the entry's cuts nothing");
    // an episode 0 beside the cut: a prologue, not the last episode gone since
    finish_count(&mut c, &(1..=21).collect::<BTreeSet<_>>(), true, Some(22));
    assert_eq!((c.owned, c.missing_numbers.as_slice()), (21, &[22][..]));
}

#[test]
fn a_season_of_recut_files_is_never_a_remasters_cut() {
    let eps = |files: &[(i64, &str)]| -> Vec<CountEp> {
        files.iter().map(|(s, f)| CountEp::new(*s, 1.0, None, false, None).with_file(f)).collect()
    };
    let plain = eps(&[(1, "Brassveil Remastered - 01.mkv"), (2, "Brassveil Remastered - 01.mkv")]);
    assert_eq!(remaster_cut(Some(7), "x:/Brassveil", 1, &plain), Some(7));
    // files listing the originals they hold ("[1,2]"): a file is no episode, so no cut
    let recut = eps(&[(1, "Brassveil Remastered - 01 [1,2].mkv"), (2, "Brassveil Remastered - 01.mkv")]);
    assert_eq!(remaster_cut(Some(7), "x:/Brassveil", 1, &recut), None);
    assert_eq!(remaster_cut(Some(7), "x:/Brassveil", 2, &recut), Some(7), "only that season");
}

// ------------------------------------------------------------------------- skip filler --

/// "Lanternmoor", episodes 1–6 on disk (real files), MAL marking 3 filler and 4 recap, the
/// markers read (`read_marks`); the `skip_filler` setting as given. Episode id by number.
fn skip_fixture(tag: &str, skip: bool, read_marks: bool) -> (T, impl Fn(i64) -> i64, std::path::PathBuf) {
    let fake = Fake {
        shows: vec![("Lanternmoor", 160)],
        media: vec![media(160, Some(6), "FINISHED", None, "Lanternmoor", &[])],
        mal: vec![(5160, numbered(1..=6, "Lanternmoor"))],
        mal_kinds: vec![(5160, vec![(3, "Filler"), (4, "Recap")])],
        ..Default::default()
    };
    let t = setup(tag, fake);
    t.title(1, "Lanternmoor", &eps_of(1, 1..=6, "Lanternmoor"));
    t.run();
    if read_marks {
        t.kinds();
    }
    let media = std::env::temp_dir().join(format!("anime_core_skip_{tag}_{}_{}", std::process::id(), crate::scanner::monotonic().to_bits()));
    std::fs::create_dir_all(&media).unwrap();
    let conn = t.lib.db().conn().unwrap();
    for n in 1..=6 {
        let f = media.join(format!("Lanternmoor - {n:02}.mkv"));
        std::fs::write(&f, b"fixture").unwrap();
        conn.execute("UPDATE episodes SET file_path = ?1 WHERE title_id = 1 AND episode_number = ?2", rusqlite::params![f.to_string_lossy(), n]).unwrap();
    }
    t.lib.save_settings(&crate::SettingsPatch { skip_filler: Some(skip), ..Default::default() }).unwrap();
    let ids: Vec<(i64, i64)> = conn
        .prepare("SELECT episode_number, id FROM episodes WHERE title_id = 1")
        .unwrap()
        .query_map([], |r| Ok((r.get::<_, f64>(0)? as i64, r.get(1)?)))
        .unwrap()
        .flatten()
        .collect();
    (t, move |n| ids.iter().find(|(k, _)| *k == n).unwrap().1, media)
}

fn number_at(s: &crate::PlaybackSession, i: Option<usize>) -> Option<f64> {
    i.map(|i| s.entries()[i].episode_number)
}

#[test]
fn skip_filler_is_off_by_default_and_saves() {
    let t = setup("skip_setting", Fake::default());
    assert!(!t.lib.get_settings().unwrap().skip_filler);
    t.lib.save_settings(&crate::SettingsPatch { skip_filler: Some(true), ..Default::default() }).unwrap();
    assert!(t.lib.get_settings().unwrap().skip_filler);
}

#[test]
fn skip_filler_passes_over_filler_and_recap_to_the_next_canon_episode() {
    let (t, id, media) = skip_fixture("skip_on", true, true);
    assert_eq!(t.lib.get_title(1).unwrap().episodes.iter().filter(|e| e.episode_type.is_some()).count(), 2, "3 and 4 tagged");
    let mut s = t.lib.start_playback(id(2)).unwrap();
    assert_eq!(s.entries().len(), 6, "the playlist keeps every episode");
    assert_eq!(number_at(&s, s.next_index()), Some(5.0), "past the filler 3 and the recap 4");
    let l = s.advance_on_eof(1440.0, 1440.0).unwrap().expect("the end of 2 plays 5");
    assert_eq!(l.entry.episode_number, 5.0);
    assert_eq!(number_at(&s, s.prev_index()), Some(2.0));
    let l = s.step(-1, 10.0, 1440.0).unwrap().expect("previous");
    assert_eq!(l.entry.episode_number, 2.0, "previous passes over them too");
    let l = s.step(1, 10.0, 1440.0).unwrap().expect("next");
    assert_eq!(l.entry.episode_number, 5.0);
    drop(s);
    // a filler started from the list plays, and goes on to the next canon episode
    let mut s = t.lib.start_playback(id(3)).unwrap();
    assert_eq!(s.current().episode_number, 3.0);
    assert_eq!(number_at(&s, s.next_index()), Some(5.0));
    assert_eq!(s.step(1, 10.0, 1440.0).unwrap().unwrap().entry.episode_number, 5.0);
    drop(s);
    // the last canon episode: nothing next
    let s = t.lib.start_playback(id(6)).unwrap();
    assert!(!s.has_next() && s.has_prev());
    drop(s);
    // what the player showed plays, whatever skipping says now
    let mut s = t.lib.start_playback(id(2)).unwrap();
    let three = s.index_of(id(3)).unwrap();
    assert_eq!(s.advance_on_eof_to(three, 1440.0, 1440.0).unwrap().unwrap().entry.episode_number, 3.0);
    assert!(s.advance_on_eof_to(three + 1, 0.0, 0.0).unwrap().is_none(), "a duplicate end of file");
    let one = s.index_of(id(1)).unwrap();
    assert_eq!(s.step_to(one, 10.0, 1440.0).unwrap().unwrap().entry.episode_number, 1.0);
    assert!(s.step_to(one, 10.0, 1440.0).unwrap().is_none(), "already there");
    drop(s);
    let _ = std::fs::remove_dir_all(media);
}

#[test]
fn without_skip_filler_next_is_the_next_file() {
    let (t, id, media) = skip_fixture("skip_off", false, true);
    let mut s = t.lib.start_playback(id(2)).unwrap();
    assert_eq!(number_at(&s, s.next_index()), Some(3.0));
    assert_eq!(s.advance_on_eof(1440.0, 1440.0).unwrap().unwrap().entry.episode_number, 3.0);
    drop(s);
    let _ = std::fs::remove_dir_all(media);
}

#[test]
fn the_skip_list_is_the_show_pages_tags() {
    let (t, _, media) = skip_fixture("skip_same", true, true);
    let page: std::collections::HashSet<i64> = t.lib.get_title(1).unwrap().episodes.into_iter().filter(|e| e.episode_type.is_some()).map(|e| e.id).collect();
    assert_eq!(page.len(), 2);
    assert_eq!(crate::library::filler_and_recap(&t.lib.db().conn().unwrap(), 1), page);
    let _ = std::fs::remove_dir_all(media);
}

#[test]
fn the_setting_and_new_tags_apply_to_the_next_move_of_a_playing_session() {
    let (t, id, media) = skip_fixture("skip_live", false, false);
    let s = t.lib.start_playback(id(2)).unwrap();
    assert_eq!(number_at(&s, s.next_index()), Some(3.0));
    // turned on while it plays: no tags yet, so nothing to pass over
    t.lib.save_settings(&crate::SettingsPatch { skip_filler: Some(true), ..Default::default() }).unwrap();
    assert_eq!(number_at(&s, s.next_index()), Some(3.0));
    // the tags arrive
    t.kinds();
    assert_eq!(number_at(&s, s.next_index()), Some(5.0));
    assert_eq!(s.neighbours().1, s.next_index());
    // turned off again
    t.lib.save_settings(&crate::SettingsPatch { skip_filler: Some(false), ..Default::default() }).unwrap();
    assert_eq!(number_at(&s, s.next_index()), Some(3.0));
    drop(s);
    let _ = std::fs::remove_dir_all(media);
}
