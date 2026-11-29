//! Tests for `online_titles.rs`: the mapping rules end to end, through a local mock of
//! AniList's GraphQL and Kitsu's JSON:API (127.0.0.1 only), into the database and out through
//! `Library::get_title`.

use super::*;
use crate::{Library, OpenOptions};
use std::io::{Read, Write};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

type Route = dyn Fn(&str, &str) -> (u16, String) + Send + Sync;

fn decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            if let Ok(v) = u8::from_str_radix(&s[i + 1..i + 3], 16) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(if b[i] == b'+' { b' ' } else { b[i] });
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// A local HTTP server: every request goes to `route(path with its query decoded, body)`.
/// Returns the base URL and a request counter.
fn serve(route: Arc<Route>) -> (String, Arc<AtomicUsize>) {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let hits = Arc::new(AtomicUsize::new(0));
    let h = hits.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let mut buf = Vec::new();
            let mut chunk = [0u8; 8192];
            // the headers, then as much body as Content-Length says
            let (head, mut body) = loop {
                let n = stream.read(&mut chunk).unwrap_or(0);
                if n == 0 {
                    break (String::from_utf8_lossy(&buf).into_owned(), Vec::new());
                }
                buf.extend_from_slice(&chunk[..n]);
                if let Some(p) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                    break (String::from_utf8_lossy(&buf[..p]).into_owned(), buf[p + 4..].to_vec());
                }
            };
            let len = head
                .lines()
                .find_map(|l| l.to_ascii_lowercase().strip_prefix("content-length:").map(|v| v.trim().parse::<usize>().unwrap_or(0)))
                .unwrap_or(0);
            while body.len() < len {
                let n = stream.read(&mut chunk).unwrap_or(0);
                if n == 0 {
                    break;
                }
                body.extend_from_slice(&chunk[..n]);
            }
            h.fetch_add(1, Ordering::SeqCst);
            let path = decode(head.split_whitespace().nth(1).unwrap_or("/"));
            let (status, text) = route(&path, &String::from_utf8_lossy(&body));
            let (reason, extra) = if status == 200 { ("OK", "") } else { ("Error", "Retry-After: 1\r\n") };
            let resp = format!(
                "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\n{extra}Content-Length: {}\r\nConnection: close\r\n\r\n{text}",
                text.len()
            );
            let _ = stream.write_all(resp.as_bytes());
        }
    });
    (format!("http://{addr}"), hits)
}

const NOT_FOUND: &str = r#"{"data":{"Media":null},"errors":[{"message":"Not Found.","status":404}]}"#;

/// A fake AniList + Kitsu: `shows` by search name → AniList id, `media` by id, Kitsu lists by
/// AniList id (Kitsu id `k{id}`, with its `episodeCount`).
#[derive(Clone, Default)]
pub(super) struct Fake {
    pub(super) shows: Vec<(&'static str, i64)>,
    pub(super) media: Vec<(i64, String)>,
    pub(super) kitsu: Vec<(i64, Option<i64>, Vec<(i64, String)>)>,
    pub(super) kitsu_down: bool,
    /// Requests that reached Kitsu.
    pub(super) kitsu_count: Arc<AtomicUsize>,
    /// AniList ids whose Kitsu episode list answers 404 (hidden from anonymous requests).
    pub(super) kitsu_hidden: Vec<i64>,
}

pub(super) type Rel<'a> = (&'a str, i64, &'a str, Option<i64>);

/// An AniList `Media` answer (MAL id = AniList id + 5000).
pub(super) fn media(id: i64, eps: Option<i64>, status: &str, next: Option<i64>, title: &str, rels: &[Rel]) -> (i64, String) {
    let edges: Vec<Value> = rels
        .iter()
        .map(|(rel, rid, fmt, e)| {
            json!({ "relationType": rel, "node": {
                "id": rid, "idMal": rid + 5000, "episodes": e, "format": fmt, "type": "ANIME",
                "status": "FINISHED", "title": { "romaji": format!("Entry {rid}") } } })
        })
        .collect();
    let m = json!({ "data": { "Media": {
        "id": id, "idMal": id + 5000, "episodes": eps, "format": "TV", "status": status,
        "nextAiringEpisode": next.map(|n| json!({ "episode": n })),
        "title": { "romaji": title, "english": title }, "relations": { "edges": edges } } } });
    (id, m.to_string())
}

/// A [`media`] answer that also says what the show is about (synopsis, genres, score, year,
/// studio), as AniList's richer answer does.
pub(super) fn about(m: (i64, String), description: &str, genres: &[&str], score: i64, year: i64, studio: &str) -> (i64, String) {
    let mut v: Value = serde_json::from_str(&m.1).unwrap();
    let media = &mut v["data"]["Media"];
    media["description"] = json!(description);
    media["genres"] = json!(genres);
    media["averageScore"] = json!(score);
    media["seasonYear"] = json!(year);
    media["studios"] = json!({ "nodes": [{ "name": studio }] });
    (m.0, v.to_string())
}

pub(super) fn numbered(n: std::ops::RangeInclusive<i64>, prefix: &str) -> Vec<(i64, String)> {
    n.map(|i| (i, format!("{prefix} {i}"))).collect()
}

pub(super) fn named(titles: &[&str]) -> Vec<(i64, String)> {
    titles.iter().enumerate().map(|(i, t)| (i as i64 + 1, t.to_string())).collect()
}

fn query_num(path: &str, key: &str) -> Option<i64> {
    path.split(key).nth(1).and_then(|r| r.split('&').next()).and_then(|x| x.parse().ok())
}

impl Fake {
    fn route(self) -> Arc<Route> {
        Arc::new(move |path: &str, body: &str| {
            if path.starts_with("/anilist") {
                let v: Value = serde_json::from_str(body).unwrap_or(Value::Null);
                let vars = &v["variables"];
                if let Some(q) = vars["q"].as_str() {
                    return match self.shows.iter().find(|(n, _)| *n == q) {
                        Some((_, id)) => (
                            200,
                            json!({ "data": { "Media": { "id": id, "title": { "romaji": q },
                                "coverImage": { "extraLarge": "http://x/c.jpg" }, "format": "TV" } } })
                            .to_string(),
                        ),
                        None => (404, NOT_FOUND.into()),
                    };
                }
                let id = vars["id"].as_i64().unwrap_or(-1);
                return match self.media.iter().find(|(m, _)| *m == id) {
                    Some((_, m)) => (200, m.clone()),
                    None => (404, NOT_FOUND.into()),
                };
            }
            self.kitsu_count.fetch_add(1, Ordering::SeqCst);
            if self.kitsu_down {
                return (503, "{}".into());
            }
            if path.starts_with("/kitsu/mappings") {
                let anilist = path.contains("externalSite]=anilist/anime");
                let id = query_num(path, "externalId]=").unwrap_or(-1);
                return match self.kitsu.iter().find(|(a, _, _)| anilist && *a == id) {
                    Some((a, count, _)) => (
                        200,
                        json!({ "data": [{ "id": "m" }],
                            "included": [{ "id": format!("k{a}"), "type": "anime", "attributes": { "episodeCount": count } }] })
                        .to_string(),
                    ),
                    None => (200, r#"{"data":[]}"#.into()),
                };
            }
            if let Some(rest) = path.strip_prefix("/kitsu/anime/k") {
                let id: i64 = rest.split('/').next().and_then(|x| x.parse().ok()).unwrap_or(-1);
                if self.kitsu_hidden.contains(&id) {
                    return (404, r#"{"errors":[{"title":"Record not found","status":"404"}]}"#.into());
                }
                let offset = query_num(path, "offset]=").unwrap_or(0) as usize;
                let Some((_, _, eps)) = self.kitsu.iter().find(|(a, _, _)| *a == id) else { return (404, "{}".into()) };
                let page: Vec<Value> = eps
                    .iter()
                    .skip(offset)
                    .take(20)
                    .map(|(n, t)| {
                        // a placeholder has no romaji either
                        let romaji = (!t.starts_with("Episode")).then(|| format!("{t} (romaji)"));
                        json!({ "attributes": { "number": n, "titles": { "en_us": t, "en_jp": romaji } } })
                    })
                    .collect();
                return (200, json!({ "data": page, "meta": { "count": eps.len() } }).to_string());
            }
            (404, "{}".into())
        })
    }
}

pub(super) struct T {
    root: std::path::PathBuf,
    pub(super) lib: Library,
    finder: ArtFinder,
    hits: Arc<AtomicUsize>,
    kitsu: Arc<AtomicUsize>,
}

impl Drop for T {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

pub(super) fn setup(tag: &str, fake: Fake) -> T {
    let root = std::env::temp_dir().join(format!(
        "anime_core_eptitles_{tag}_{}_{}",
        std::process::id(),
        crate::scanner::monotonic().to_bits()
    ));
    std::fs::create_dir_all(&root).unwrap();
    let lib = Library::open_with(root.join("data"), OpenOptions { background_workers: false }).unwrap();
    let kitsu = fake.kitsu_count.clone();
    let (base, hits) = serve(fake.route());
    let finder = ArtFinder::new(root.join("thumbs"))
        .with_endpoints(&format!("{base}/anilist"), &format!("{base}/kitsu/anime"))
        .without_pacing();
    T { root, lib, finder, hits, kitsu }
}

/// `(season, number, file name, kind)`
pub(super) type Ep = (i64, f64, String, Option<&'static str>);

pub(super) fn eps_of(season: i64, range: std::ops::RangeInclusive<i64>, show: &str) -> Vec<Ep> {
    range.map(|n| (season, n as f64, format!("[Grp] {show} - {n:02}.mkv"), None)).collect()
}

pub(super) fn ep(season: i64, number: f64, file: &str) -> Ep {
    (season, number, file.to_string(), None)
}

impl T {
    pub(super) fn kitsu_hits(&self) -> usize {
        self.kitsu.load(Ordering::SeqCst)
    }

    /// A title whose poster came from AniList, with its episodes.
    pub(super) fn title(&self, id: i64, name: &str, eps: &[Ep]) {
        let conn = self.lib.db().conn().unwrap();
        conn.execute(
            "INSERT INTO titles(id, name, folder_path, path_key, art_source) VALUES(?1, ?2, ?3, ?3, 'anilist')",
            rusqlite::params![id, name, format!("x:/{name}")],
        )
        .unwrap();
        for (s, n, file, kind) in eps {
            conn.execute(
                "INSERT INTO episodes(title_id, season, episode_number, file_path, path_key, kind) VALUES(?1, ?2, ?3, ?4, ?4, ?5)",
                rusqlite::params![id, s, n, format!("x:/{name}/{file}"), kind],
            )
            .unwrap();
        }
    }

    /// Run the queue until it is empty; how many titles it looked at.
    pub(super) fn run(&self) -> usize {
        let mut n = 0;
        loop {
            let conn = self.lib.db().conn().unwrap();
            let (job, _) = next_due(&conn, now_unix()).unwrap();
            let Some(job) = job else { return n };
            run_one(self.lib.db(), &self.finder, &job).expect("no network error");
            n += 1;
            assert!(n < 50, "the queue never empties");
        }
    }

    /// (season, number, display title) as the detail page shows them.
    pub(super) fn shown(&self, title_id: i64) -> Vec<(i64, f64, String)> {
        self.lib.get_title(title_id).unwrap().episodes.into_iter().map(|e| (e.season, e.episode_number, e.display_title)).collect()
    }

    pub(super) fn at(&self, title_id: i64, season: i64, number: f64) -> String {
        self.shown(title_id).into_iter().find(|e| e.0 == season && e.1 == number).unwrap().2
    }

    pub(super) fn map(&self, title_id: i64, season: i64) -> crate::types::SeasonMapping {
        self.lib.get_title(title_id).unwrap().season_mappings.into_iter().find(|m| m.season == season).unwrap()
    }
}

#[test]
fn a_sequel_chain_maps_season_by_season_through_a_movie_and_keeps_file_titles() {
    let fake = Fake {
        shows: vec![("Chain Show", 100)],
        media: vec![
            media(100, Some(3), "FINISHED", None, "Chain Show", &[("SEQUEL", 200, "MOVIE", Some(1)), ("SIDE_STORY", 400, "ONA", Some(13))]),
            media(200, Some(1), "FINISHED", None, "Chain Show Movie", &[("PREQUEL", 100, "TV", Some(3)), ("SEQUEL", 300, "TV", Some(2))]),
            media(300, Some(2), "FINISHED", None, "Chain Show II", &[("PREQUEL", 200, "MOVIE", Some(1))]),
        ],
        kitsu: vec![
            (100, Some(3), named(&["The Devil of the Danube", "Prologue", "Fiat Lux"])),
            (300, Some(2), named(&["Second Start", "Episode 2"])),
        ],
        ..Default::default()
    };
    let t = setup("chain", fake);
    t.title(
        1,
        "Chain Show",
        &[
            ep(1, 1.0, "[Group] Chain Show - S01E01.mkv"),
            ep(1, 2.0, "[Group] Chain Show - S01E02 - A Prologue of Sorts.mkv"),
            ep(1, 3.0, "[Group] Chain Show - S01E03.mkv"),
            ep(2, 1.0, "[Group] Chain Show - S02E01.mkv"),
            ep(2, 2.0, "[Group] Chain Show - S02E02.mkv"),
            (0, 1.0, "[Group] Chain Show - NCOP01.mkv".into(), Some("oped")),
            (0, 2.0, "[Group] Chain Show - NCED01.mkv".into(), Some("oped")),
        ],
    );
    assert_eq!(t.run(), 1);
    assert_eq!(
        t.shown(1),
        vec![
            (0, 1.0, "Opening 1".to_string()),
            (0, 2.0, "Ending 1".to_string()),
            (1, 1.0, "The Devil of the Danube".to_string()),
            (1, 2.0, "A Prologue of Sorts".to_string()),
            (1, 3.0, "Fiat Lux".to_string()),
            (2, 1.0, "Second Start".to_string()),
            (2, 2.0, "Episode 2".to_string()),
        ],
        "the file name's own title wins; Kitsu's placeholder 'Episode 2' is no title; OP/ED untouched"
    );
    let s1 = t.map(1, 1);
    assert_eq!(
        (s1.kind.as_str(), s1.anilist_id, s1.mal_id, s1.episodes_official, s1.number_offset, s1.airing),
        ("sequel", Some(100), Some(5100), Some(3), Some(0), false)
    );
    let s2 = t.map(1, 2);
    assert_eq!((s2.kind.as_str(), s2.anilist_id, s2.episodes_official), ("sequel", Some(300), Some(2)), "looked past the movie");
    assert!(t.lib.season_mappings(1).unwrap().iter().all(|m| m.season != 0), "an OP/ED-only season 0 has no mapping");
    let stored: i64 = t.lib.db().conn().unwrap().query_row("SELECT COUNT(*) FROM online_episode_titles WHERE title_id = 1 AND season = 0", [], |r| r.get(0)).unwrap();
    assert_eq!(stored, 0, "nothing stored for OP/ED rows");

    // nothing changed: nothing to do, no requests
    let before = t.hits.load(Ordering::SeqCst);
    assert_eq!(t.run(), 0);
    assert_eq!(t.hits.load(Ordering::SeqCst), before);

    // a new episode from a scan puts the title back in the queue
    t.lib
        .db()
        .conn()
        .unwrap()
        .execute("INSERT INTO episodes(title_id, season, episode_number, file_path, path_key) VALUES(1, 2, 3, 'x:/n.mkv', 'x:/n.mkv')", [])
        .unwrap();
    assert_eq!(t.run(), 1);
    let s2 = t.map(1, 2);
    assert_eq!(s2.kind, "refused", "3 files against 2 episodes");
    assert_eq!((s2.episodes_official, s2.anilist_id), (None, None), "a refused season exposes no count and no ids");
    assert_eq!(t.at(1, 2, 1.0), "Episode 1", "its titles went with the mapping");
    assert_eq!(t.at(1, 1, 1.0), "The Devil of the Danube", "season 1 still maps");
}

#[test]
fn absolute_numbering_maps_arc_seasons_into_one_entry_and_skips_stray_numbers() {
    let fake = Fake {
        shows: vec![("Long Show", 10)],
        media: vec![media(10, Some(25), "FINISHED", None, "Long Show", &[("SEQUEL", 11, "TV", Some(13))])],
        kitsu: vec![(10, Some(25), numbered(1..=25, "Long"))],
        ..Default::default()
    };
    let t = setup("absolute", fake);
    let mut eps = eps_of(1, 1..=10, "Long Show");
    eps.extend(eps_of(2, 11..=20, "Long Show").into_iter().filter(|e| e.1 != 12.0 && e.1 != 13.0));
    // file titles that agree with the provider confirm the mapping
    eps.push(ep(2, 12.0, "Long Show - 12 - Long 12.mkv"));
    eps.push(ep(2, 13.0, "Long Show - 13 - Long 13.mkv"));
    eps.extend(eps_of(3, 21..=25, "Long Show").into_iter().filter(|e| e.1 != 22.0));
    // a parser slip: episode 22's number read from its title
    eps.push(ep(3, 3.0, "Long Show - 22 - Long 22, The 3-Second Battle.mkv"));
    t.title(2, "Long Show", &eps);
    t.run();
    for s in 1..=3 {
        let m = t.map(2, s);
        assert_eq!((m.kind.as_str(), m.anilist_id, m.number_offset, m.episodes_official), ("absolute", Some(10), Some(0), Some(25)), "season {s}");
    }
    let m = t.map(2, 2);
    assert_eq!((m.parts[0].first, m.parts[0].last), (11, 20));
    assert_eq!(t.at(2, 1, 1.0), "Long 1");
    assert_eq!(t.at(2, 2, 11.0), "Long 11");
    assert_eq!(t.at(2, 3, 25.0), "Long 25", "from page 2 of Kitsu's list");
    assert_eq!(t.at(2, 3, 3.0), "Long 22, The 3-Second Battle", "the stray number keeps its file title");
    let stray: i64 = t
        .lib
        .db()
        .conn()
        .unwrap()
        .query_row("SELECT COUNT(*) FROM online_episode_titles WHERE title_id = 2 AND season = 3 AND episode_number = 3", [], |r| r.get(0))
        .unwrap();
    assert_eq!(stray, 0, "no title stored for a number outside its season");
}

#[test]
fn a_count_mismatch_or_a_shifted_numbering_refuses_and_a_split_cour_maps() {
    let fake = Fake {
        shows: vec![("Short Show", 20), ("Shifted Show", 30), ("Split Show", 40)],
        media: vec![
            media(20, Some(6), "FINISHED", None, "Short Show", &[]),
            media(30, Some(4), "FINISHED", None, "Shifted Show", &[]),
            media(40, Some(2), "FINISHED", None, "Split Show", &[("SEQUEL", 41, "TV", Some(2))]),
            media(41, Some(2), "FINISHED", None, "Split Show Part 2", &[]),
        ],
        kitsu: vec![
            (20, Some(6), numbered(1..=6, "Short")),
            (30, Some(4), named(&["Alpha Dawn", "Bravo Night", "Charlie Storm", "Delta Rain"])),
            (40, Some(2), numbered(1..=2, "Split A")),
            (41, Some(2), numbered(1..=2, "Split B")),
        ],
        ..Default::default()
    };
    let t = setup("refuse", fake);
    // half of a finished entry is too little to tell it from another
    t.title(3, "Short Show", &eps_of(1, 1..=3, "Short Show"));
    // the file titles are the provider's one episode on: the numbering is off
    t.title(
        4,
        "Shifted Show",
        &[
            ep(1, 1.0, "Shifted Show - 01 - Bravo Night.mkv"),
            ep(1, 2.0, "Shifted Show - 02 - Charlie Storm.mkv"),
            ep(1, 3.0, "Shifted Show - 03 - Delta Rain.mkv"),
            ep(1, 4.0, "Shifted Show - 04.mkv"),
        ],
    );
    // a split cour: one local season of 4 is two AniList entries of 2
    t.title(5, "Split Show", &eps_of(1, 1..=4, "Split Show"));
    t.run();
    let m = t.map(3, 1);
    assert_eq!(m.kind, "refused");
    assert!(m.reason.as_deref().unwrap().contains("3 files"), "{:?}", m.reason);
    assert!(t.shown(3).iter().all(|e| e.2.starts_with("Episode ")));
    let m = t.map(4, 1);
    assert_eq!(m.kind, "refused");
    assert!(m.reason.as_deref().unwrap().contains("+1"), "{:?}", m.reason);
    assert_eq!(t.at(4, 1, 4.0), "Episode 4", "no title from a shifted mapping");
    let m = t.map(5, 1);
    assert_eq!((m.kind.as_str(), m.parts.len(), m.episodes_official), ("sequel", 2, Some(4)));
    assert_eq!((m.parts[1].anilist_id, m.parts[1].first, m.parts[1].offset), (41, 3, 2));
    let titles: Vec<String> = t.shown(5).into_iter().map(|e| e.2).collect();
    assert_eq!(titles, vec!["Split A 1", "Split A 2", "Split B 1", "Split B 2"]);
}

#[test]
fn specials_only_when_one_entry_fits_and_a_file_title_confirms_it() {
    let rels: [Rel; 2] = [("SIDE_STORY", 501, "OVA", Some(2)), ("SIDE_STORY", 502, "SPECIAL", Some(3))];
    let fake = Fake {
        shows: vec![("Ova Show", 50), ("Lone Show", 60)],
        media: vec![media(50, Some(2), "FINISHED", None, "Ova Show", &rels), media(60, Some(1), "FINISHED", None, "Lone Show", &rels)],
        kitsu: vec![
            (50, Some(2), numbered(1..=2, "Main")),
            (60, Some(1), numbered(1..=1, "Lone")),
            (501, Some(2), named(&["Beach Episode", "Hot Springs"])),
        ],
        ..Default::default()
    };
    let t = setup("specials", fake);
    let mut eps = eps_of(1, 1..=2, "Ova Show");
    eps.push(ep(0, 1.0, "Ova Show - OVA 01 - Beach Episode.mkv"));
    eps.push(ep(0, 2.0, "Ova Show - OVA 02.mkv"));
    t.title(6, "Ova Show", &eps);
    let mut eps = eps_of(1, 1..=1, "Lone Show");
    eps.push(ep(0, 1.0, "Lone Show - SP01.mkv"));
    t.title(7, "Lone Show", &eps);
    t.run();
    assert_eq!(t.at(6, 0, 1.0), "Beach Episode");
    assert_eq!(t.at(6, 0, 2.0), "Hot Springs", "one OVA entry with 2 episodes, confirmed by a file title");
    let sp = t.map(6, 0);
    assert_eq!((sp.kind.as_str(), sp.anilist_id, sp.mal_id), ("specials", Some(501), Some(5501)));
    assert_eq!(t.map(7, 0).kind, "refused", "a single special is never certain");
    assert_eq!(t.at(7, 0, 1.0), "Special 1");
    assert_eq!(t.at(7, 1, 1.0), "Lone 1");
}

#[test]
fn an_airing_show_maps_on_the_episodes_aired_so_far() {
    let fake = Fake {
        shows: vec![("Airing Show", 70)],
        media: vec![media(70, Some(12), "RELEASING", Some(5), "Airing Show", &[])],
        kitsu: vec![(70, Some(12), numbered(1..=4, "Air"))],
        ..Default::default()
    };
    let t = setup("airing", fake);
    t.title(8, "Airing Show", &eps_of(1, 1..=4, "Airing Show"));
    t.run();
    let m = t.map(8, 1);
    assert_eq!((m.kind.as_str(), m.episodes_official, m.airing, m.next_episode), ("sequel", Some(12), true, Some(5)));
    assert_eq!(t.at(8, 1, 4.0), "Air 4");
    let retry: Option<i64> =
        t.lib.db().conn().unwrap().query_row("SELECT retry_at FROM online_title_state WHERE title_id = 8", [], |r| r.get(0)).unwrap();
    assert!(retry.is_some_and(|r| r - now_unix() <= AIRING_RETRY_SECS), "an airing show is looked at again soon");
}

#[test]
fn a_network_error_records_nothing_for_an_anilist_or_a_kitsu_poster() {
    let fake = Fake {
        shows: vec![("Down Show", 80)],
        media: vec![media(80, Some(2), "FINISHED", None, "Down Show", &[])],
        kitsu_down: true,
        ..Default::default()
    };
    let t = setup("down", fake);
    t.title(9, "Down Show", &eps_of(1, 1..=2, "Down Show"));
    t.title(11, "Kitsu Poster", &eps_of(1, 1..=2, "Kitsu Poster"));
    t.lib.db().conn().unwrap().execute("UPDATE titles SET art_source = 'kitsu' WHERE id = 11", []).unwrap();
    let conn = t.lib.db().conn().unwrap();
    let (job, due) = next_due(&conn, now_unix()).unwrap();
    assert_eq!(due, 2);
    let job = job.unwrap();
    assert_eq!(job.title_id, 9);
    assert!(matches!(run_one(t.lib.db(), &t.finder, &job), Err(Ok(_))), "Kitsu down is a network error");
    let n: i64 = conn.query_row("SELECT COUNT(*) FROM online_title_state WHERE title_id = 9", [], |r| r.get(0)).unwrap();
    assert_eq!(n, 0, "nothing recorded, so it is tried again");
    // a Kitsu-postered title asks Kitsu too when AniList's entry doesn't fit: Kitsu down is a
    // network error for it as well, and nothing is recorded
    let job = Job {
        title_id: 11,
        name: "Kitsu Poster".into(),
        path_key: "x:/Kitsu Poster".into(),
        art_source: Some("kitsu".into()),
        art_choice: 0,
        pin: None,
        sig: "sig".into(),
        counts_only: false,
    };
    assert!(matches!(run_one(t.lib.db(), &t.finder, &job), Err(Ok(_))));
    let n: i64 = conn.query_row("SELECT COUNT(*) FROM online_title_state WHERE title_id = 11", [], |r| r.get(0)).unwrap();
    assert_eq!(n, 0);
}

#[test]
fn a_kitsu_entry_hidden_behind_a_404_keeps_the_mapping_without_titles() {
    let fake = Fake {
        shows: vec![("Hidden Show", 90)],
        media: vec![media(90, Some(2), "FINISHED", None, "Hidden Show", &[])],
        kitsu: vec![(90, Some(2), numbered(1..=2, "Hidden"))],
        kitsu_hidden: vec![90],
        ..Default::default()
    };
    let t = setup("hidden", fake);
    t.title(12, "Hidden Show", &eps_of(1, 1..=2, "Hidden Show"));
    assert_eq!(t.run(), 1, "a 404 is an answer, not a network error");
    let m = t.map(12, 1);
    assert_eq!((m.kind.as_str(), m.episodes_official, m.mal_id), ("sequel", Some(2), Some(5090)), "the AniList mapping holds");
    assert!(m.titles_note.as_deref().unwrap().contains("Kitsu has no entry"), "{:?}", m.titles_note);
    assert_eq!(t.at(12, 1, 1.0), "Episode 1");
}

/// Found on the test library: Kitsu lists Celestia REDUX's titles under the original Celestia
/// too. Both seasons map, neither takes titles.
#[test]
fn kitsu_lists_that_copy_another_entry_give_no_titles() {
    let evol = named(&["A Legend Without An End", "Forbidden Union", "Heart Meter Soars", "Moonlight Girl"]);
    let fake = Fake {
        shows: vec![("Copy Show", 95)],
        media: vec![
            media(95, Some(4), "FINISHED", None, "Copy Show", &[("SEQUEL", 96, "TV", Some(4))]),
            media(96, Some(4), "FINISHED", None, "Copy Show REDUX", &[]),
        ],
        kitsu: vec![(95, Some(4), evol.clone()), (96, Some(4), evol)],
        ..Default::default()
    };
    let t = setup("copied", fake);
    let mut eps = eps_of(1, 1..=4, "Copy Show");
    eps.extend(eps_of(2, 1..=4, "Copy Show"));
    t.title(13, "Copy Show", &eps);
    t.run();
    for s in [1, 2] {
        let m = t.map(13, s);
        assert_eq!(m.kind, "sequel", "the mapping holds");
        assert!(m.titles_note.as_deref().unwrap().contains("same 4 titles"), "{:?}", m.titles_note);
        assert_eq!(t.at(13, s, 2.0), "Episode 2");
    }
}

#[test]
fn a_title_that_keeps_failing_is_set_aside() {
    let t = setup("aside", Fake { shows: vec![("Down Show", 80)], media: vec![media(80, Some(2), "FINISHED", None, "Down Show", &[])], kitsu_down: true, ..Default::default() });
    t.title(9, "Down Show", &eps_of(1, 1..=2, "Down Show"));
    t.title(10, "Fine Show", &eps_of(1, 1..=2, "Fine Show"));
    let conn = t.lib.db().conn().unwrap();
    let (job, _) = next_due(&conn, now_unix()).unwrap();
    let job = job.unwrap();
    set_aside(t.lib.db(), &job, "kitsu: HTTP 503").unwrap();
    let (next, due) = next_due(&conn, now_unix()).unwrap();
    assert_eq!(due, 1);
    assert_ne!(next.unwrap().title_id, job.title_id, "the queue moved on");
    let (_, due) = next_due(&conn, now_unix() + SET_ASIDE_SECS + 1).unwrap();
    assert_eq!(due, 2, "tried again a day later");
}

#[test]
fn the_title_and_each_season_show_what_anilist_says_about_their_own_entry() {
    let fake = Fake {
        shows: vec![("Bio Show", 600), ("Plain Show", 610)],
        media: vec![
            about(
                media(600, Some(2), "FINISHED", None, "Bio Show", &[("SEQUEL", 601, "MOVIE", Some(1))]),
                "A girl sews <i>costumes</i>.<br><br>\nHer friend &amp; rival watches.<br><br>\n(Source: Crunchyroll)",
                &["Romance", "Slice of Life"],
                84,
                2022,
                "Studio Lune",
            ),
            // the movie the chain looks past has its own words, kept too
            about(
                media(601, Some(1), "FINISHED", None, "Bio Show Movie", &[("PREQUEL", 600, "TV", Some(2)), ("SEQUEL", 602, "TV", Some(2))]),
                "The movie.",
                &["Drama"],
                70,
                2023,
                "Studio Lune",
            ),
            about(media(602, Some(2), "FINISHED", None, "Bio Show II", &[("PREQUEL", 601, "MOVIE", Some(1))]), "Season two's story.", &["Romance"], 88, 2024, "Studio Lune"),
            // an entry AniList has no words for
            media(610, Some(2), "FINISHED", None, "Plain Show", &[]),
        ],
        kitsu: vec![(600, Some(2), numbered(1..=2, "Bio")), (602, Some(2), numbered(1..=2, "Bio II"))],
        ..Default::default()
    };
    let t = setup("about", fake);
    let mut eps = eps_of(1, 1..=2, "Bio Show");
    eps.extend(eps_of(2, 1..=2, "Bio Show"));
    t.title(20, "Bio Show", &eps);
    t.title(21, "Plain Show", &eps_of(1, 1..=2, "Plain Show"));
    t.title(22, "Kitsu Poster", &eps_of(1, 1..=2, "Kitsu Poster"));
    t.lib.db().conn().unwrap().execute("UPDATE titles SET art_source = 'kitsu' WHERE id = 22", []).unwrap();
    t.run();

    let d = t.lib.get_title(20).unwrap();
    let a = d.about.expect("the title's match");
    assert_eq!(a.anilist_id, 600);
    assert_eq!(a.description.as_deref(), Some("A girl sews costumes.\n\nHer friend & rival watches."), "cleaned when read");
    assert_eq!((a.genres.clone(), a.score, a.year, a.studio.as_deref()), (vec!["Romance".to_string(), "Slice of Life".into()], Some(84), Some(2022), Some("Studio Lune")));
    let s1 = d.season_mappings.iter().find(|m| m.season == 1).unwrap();
    assert_eq!(s1.about.as_ref().map(|a| a.anilist_id), Some(600));
    let s2 = d.season_mappings.iter().find(|m| m.season == 2).unwrap();
    let a2 = s2.about.as_ref().expect("season 2 is its own entry");
    assert_eq!((a2.anilist_id, a2.description.as_deref(), a2.score), (602, Some("Season two's story."), Some(88)));
    let kept: i64 = t.lib.db().conn().unwrap().query_row("SELECT COUNT(*) FROM online_about WHERE anilist_id IN (600, 601, 602)", [], |r| r.get(0)).unwrap();
    assert_eq!(kept, 3, "every entry the look fetched, the movie it looked past too");

    assert!(t.lib.get_title(21).unwrap().about.is_none(), "AniList had nothing to say: no about at all");
    assert!(t.lib.get_title(22).unwrap().about.is_none(), "no AniList match, no about");

    // a sweep keeps what titles point at and forgets the rest
    let conn = t.lib.db().conn().unwrap();
    conn.execute("INSERT INTO online_about(anilist_id, description, fetched_at) VALUES(999, 'orphan', 'x')", []).unwrap();
    sweep(&conn);
    let ids: Vec<i64> = conn.prepare("SELECT anilist_id FROM online_about ORDER BY anilist_id").unwrap().query_map([], |r| r.get(0)).unwrap().flatten().collect();
    assert_eq!(ids, vec![600, 602, 610], "the movie (nothing points at it) and the orphan go");

    // the folder moved to another show under the same id: nothing of the old one shows
    conn.execute("UPDATE titles SET path_key = 'x:/elsewhere' WHERE id = 20", []).unwrap();
    let d = t.lib.get_title(20).unwrap();
    assert!(d.about.is_none(), "the path-key guard");
    assert!(d.season_mappings.is_empty());
}

#[test]
fn agreement_tolerates_translations_but_not_other_episodes() {
    assert!(agrees("Kael VS. Vorden, The 11-Second Battle", "Kael vs. Vorden, the 11-Second Battle"));
    assert!(agrees("Orrin, The Lamplighter Who Came From The Past", "Orrin, the Lamp Keeper Who Came from the Past"));
    assert!(!agrees("Kael Returns", "Kael Dies"));
    assert!(!agrees("Prologue", "Epilogue"));
    assert_eq!(usable(Some("Episode 12")), None);
    assert_eq!(usable(Some("第3話")), None);
    assert_eq!(usable(Some(" The  Devil ")).as_deref(), Some("The Devil"));
}

#[test]
fn one_or_two_extra_episodes_past_a_finished_entry_still_map_its_own() {
    let fake = Fake {
        shows: vec![("Chimney Dragon", 70)],
        media: vec![media(70, Some(13), "FINISHED", None, "Miss Takahara's Chimney Dragon", &[])],
        kitsu: vec![(70, Some(13), named(&["One", "Two", "Three", "Four", "Five", "Six", "Seven", "Eight", "Nine", "Ten", "Eleven", "Twelve", "Thirteen"]))],
        ..Default::default()
    };
    let t = setup("tail", fake);
    t.title(1, "Chimney Dragon", &eps_of(1, 1..=14, "Chimney Dragon"));
    t.run();
    assert_eq!(t.map(1, 1).kind, "sequel", "14 files against 13 episodes: the 13 map");
    assert_eq!(t.at(1, 1, 13.0), "Thirteen");
    assert_eq!(t.at(1, 1, 14.0), crate::fallback_title(1, 14.0, None, None), "the extra keeps its own name");
}

#[test]
fn a_season_numbered_straight_through_three_entries_maps_to_each() {
    let names = |tag: &str| -> Vec<String> { (1..=12).map(|n| format!("{tag} {n}")).collect() };
    let list = |tag: &str| named(&names(tag).iter().map(String::as_str).collect::<Vec<_>>());
    let fake = Fake {
        shows: vec![("Lost Cats", 10)],
        media: vec![
            media(10, Some(12), "FINISHED", None, "Lost Cats", &[("SEQUEL", 11, "TV", Some(12))]),
            media(11, Some(12), "FINISHED", None, "Lost Cats 2", &[("PREQUEL", 10, "TV", Some(12)), ("SEQUEL", 12, "TV", Some(12))]),
            media(12, Some(12), "FINISHED", None, "Lost Cats 3", &[("PREQUEL", 11, "TV", Some(12)), ("SEQUEL", 13, "TV", Some(12))]),
            media(13, Some(12), "FINISHED", None, "Lost Cats 4", &[("PREQUEL", 12, "TV", Some(12))]),
        ],
        kitsu: vec![(10, Some(12), list("One")), (11, Some(12), list("Two")), (12, Some(12), list("Three"))],
        ..Default::default()
    };
    let t = setup("thru", fake);
    // 1-37: three seasons and one extra past the third's end
    t.title(1, "Lost Cats", &eps_of(1, 1..=37, "Lost Cats"));
    t.run();
    let m = t.map(1, 1);
    assert_eq!(m.kind, "sequel");
    assert_eq!(m.parts.iter().map(|p| (p.anilist_id, p.first, p.last)).collect::<Vec<_>>(), vec![(10, 1, 12), (11, 13, 24), (12, 25, 36)]);
    assert_eq!(t.at(1, 1, 13.0), "Two 1");
    assert_eq!(t.at(1, 1, 36.0), "Three 12");
    assert_eq!(t.at(1, 1, 37.0), crate::fallback_title(1, 37.0, None, None));
    // the third entry not all there yet (1-34: 12 + 12 + 10 of 12) still maps
    t.lib.db().conn().unwrap().execute_batch("DELETE FROM episodes; DELETE FROM titles; DELETE FROM online_title_state;").unwrap();
    t.title(3, "Lost Cats", &eps_of(1, 1..=34, "Lost Cats"));
    t.run();
    assert_eq!(t.map(3, 1).parts.iter().map(|p| (p.anilist_id, p.first, p.last)).collect::<Vec<_>>(), vec![(10, 1, 12), (11, 13, 24), (12, 25, 34)]);
    // the next folder numbered after the seasons the first one held ('S4') follows on
    let mut eps = eps_of(1, 1..=37, "Lost Cats");
    eps.extend(eps_of(4, 1..=12, "Lost Cats"));
    t.lib.db().conn().unwrap().execute_batch("DELETE FROM episodes; DELETE FROM titles; DELETE FROM online_title_state;").unwrap();
    t.title(2, "Lost Cats", &eps);
    t.run();
    assert_eq!(t.map(2, 4).kind, "sequel");
    assert_eq!(t.map(2, 4).anilist_id, Some(13));
}

#[test]
fn the_last_season_not_all_downloaded_maps_what_is_there() {
    let fake = Fake {
        shows: vec![("Shinobi Kagero", 10), ("Two Seasons", 20), ("Remade", 30)],
        media: vec![
            media(10, Some(13), "FINISHED", None, "Shinobi Kagero", &[]),
            media(20, Some(6), "FINISHED", None, "Two Seasons", &[("SEQUEL", 21, "TV", Some(6))]),
            media(21, Some(6), "FINISHED", None, "Two Seasons II", &[("PREQUEL", 20, "TV", Some(6))]),
            media(30, Some(13), "FINISHED", None, "Remade", &[]),
        ],
        kitsu: vec![
            (10, Some(13), numbered(1..=13, "Kagero")),
            (20, Some(6), numbered(1..=6, "One")),
            (21, Some(6), numbered(1..=6, "Two")),
            (30, Some(13), numbered(1..=13, "Remade")),
        ],
        ..Default::default()
    };
    let t = setup("partial", fake);
    // pinned, 1-11 without 9, of 13
    let mut eps = eps_of(1, 1..=8, "Shinobi Kagero");
    eps.extend(eps_of(1, 10..=11, "Shinobi Kagero"));
    t.title(1, "Shinobi Kagero", &eps);
    t.lib.db().conn().unwrap().execute("UPDATE titles SET anilist_pin = 10 WHERE id = 1", []).unwrap();
    // a gap before another season stays refused (it could be anything), and so does the season after
    let mut eps = eps_of(1, 1..=4, "Two Seasons");
    eps.extend(eps_of(1, 6..=6, "Two Seasons"));
    eps.extend(eps_of(2, 1..=5, "Two Seasons"));
    t.title(2, "Two Seasons", &eps);
    // a name's match, not pinned, one season of 12 against 13: it may be another version
    t.title(4, "Remade", &eps_of(1, 1..=12, "Remade"));
    t.run();
    let m = t.map(1, 1);
    assert_eq!((m.kind.as_str(), m.parts.iter().map(|p| (p.first, p.last)).collect::<Vec<_>>()), ("sequel", vec![(1, 11)]));
    assert_eq!(t.at(1, 1, 10.0), "Kagero 10");
    assert_eq!(t.map(2, 1).kind, "refused");
    assert_eq!(t.map(2, 2).kind, "refused");
    assert_eq!(t.map(4, 1).kind, "refused");
    // a whole first season, then 5 of the second's 6: the chain vouches for the entry
    t.lib.db().conn().unwrap().execute_batch("DELETE FROM episodes WHERE title_id = 2; DELETE FROM titles WHERE id = 2;").unwrap();
    let mut eps = eps_of(1, 1..=6, "Two Seasons");
    eps.extend(eps_of(2, 1..=5, "Two Seasons"));
    t.title(3, "Two Seasons", &eps);
    t.run();
    assert_eq!(t.map(3, 2).kind, "sequel");
    assert_eq!(t.at(3, 2, 5.0), "Two 5");
}

#[test]
fn a_movies_tab_is_no_season_and_films_between_seasons_are_looked_past() {
    // Moonlit: Rabbit Girl (13), three films, Snow Queen (13); 11 of Snow Queen downloaded, and
    // the films in a 'Movies' folder the scanner made season 3
    let fake = Fake {
        shows: vec![("Moonlit", 10)],
        media: vec![
            media(10, Some(13), "FINISHED", None, "Moonlit Rabbit Girl", &[("SEQUEL", 11, "MOVIE", Some(1))]),
            media(11, Some(1), "FINISHED", None, "Moonlit Sleeping Girl", &[("PREQUEL", 10, "TV", Some(13)), ("SEQUEL", 12, "MOVIE", Some(1))]),
            media(12, Some(1), "FINISHED", None, "Moonlit Little Sister", &[("PREQUEL", 11, "MOVIE", Some(1)), ("SEQUEL", 13, "MOVIE", Some(1))]),
            media(13, Some(1), "FINISHED", None, "Moonlit Satchel", &[("PREQUEL", 12, "MOVIE", Some(1)), ("SEQUEL", 14, "TV", Some(13))]),
            media(14, Some(13), "FINISHED", None, "Moonlit Snow Queen", &[("PREQUEL", 13, "MOVIE", Some(1))]),
        ],
        kitsu: vec![(10, Some(13), numbered(1..=13, "Rabbit")), (14, Some(13), numbered(1..=13, "Snow"))],
        ..Default::default()
    };
    let t = setup("movies_tab", fake);
    let mut eps = eps_of(1, 1..=13, "Moonlit");
    eps.extend(eps_of(2, 1..=11, "Moonlit"));
    eps.push(ep(3, 1.0, "Movies/Moonlit.Does.Not.Wish.for.a.Sister.Setting.Out.mkv"));
    eps.push(ep(3, 2.0, "Movies/Tsukiyo.Usagi.Yarou.wa.Kaban.Girl.no.Yume.wo.Minai.mkv"));
    t.title(1, "Moonlit", &eps);
    t.run();
    assert_eq!(t.map(1, 2).kind, "sequel");
    assert_eq!(t.map(1, 2).anilist_id, Some(14));
    assert_eq!(t.at(1, 2, 11.0), "Snow 11");
}

#[test]
fn an_episode_0_anilist_counts_in_the_first_part_shifts_the_split() {
    // Muyou Kenja II: files 0-24; AniList counts 13 (0-12) + 12, the episode lists 12 + 12
    let names = |tag: &str| -> Vec<String> { (1..=12).map(|n| format!("{tag} {n}")).collect() };
    let list = |tag: &str| named(&names(tag).iter().map(String::as_str).collect::<Vec<_>>());
    let fake = Fake {
        shows: vec![("Idle", 10)],
        media: vec![
            media(10, Some(13), "FINISHED", None, "Idle II", &[("SEQUEL", 11, "TV", Some(12))]),
            media(11, Some(12), "FINISHED", None, "Idle II Part 2", &[("PREQUEL", 10, "TV", Some(13))]),
        ],
        kitsu: vec![(10, Some(12), list("One")), (11, Some(12), list("Two"))],
        ..Default::default()
    };
    let t = setup("zero", fake);
    t.title(1, "Idle", &eps_of(1, 0..=24, "Idle"));
    t.run();
    let m = t.map(1, 1);
    assert_eq!(m.kind, "sequel");
    assert_eq!(m.parts.iter().map(|p| (p.anilist_id, p.first, p.last, p.offset)).collect::<Vec<_>>(), vec![(10, 1, 12, 0), (11, 13, 24, 12)]);
    assert_eq!(t.at(1, 1, 12.0), "One 12");
    assert_eq!(t.at(1, 1, 13.0), "Two 1");
    assert_eq!(t.at(1, 1, 24.0), "Two 12");
    // without the episode 0, 1-24 against 13 + 12 is still no fit
    t.lib.db().conn().unwrap().execute_batch("DELETE FROM episodes; DELETE FROM titles; DELETE FROM online_title_state;").unwrap();
    t.title(2, "Idle", &eps_of(1, 1..=24, "Idle"));
    t.run();
    assert_eq!(t.map(2, 1).kind, "refused");
}

#[test]
fn a_season_named_for_a_later_arc_skips_the_one_between() {
    let names = |tag: &str, n: i64| -> Vec<String> { (1..=n).map(|i| format!("{tag} {i}")).collect() };
    let list = |tag: &str, n: i64| named(&names(tag, n).iter().map(String::as_str).collect::<Vec<_>>());
    let fake = Fake {
        shows: vec![("Kiseki no Katana", 20)],
        media: vec![
            media(20, Some(26), "FINISHED", None, "Kiseki no Katana", &[("SEQUEL", 21, "TV", Some(7))]),
            media(21, Some(7), "FINISHED", None, "Kiseki no Katana: Yoru Kisha-hen", &[("PREQUEL", 20, "TV", Some(26)), ("SEQUEL", 22, "TV", Some(11))]),
            media(22, Some(11), "FINISHED", None, "Kiseki no Katana: Hanamachi-hen", &[("PREQUEL", 21, "TV", Some(7))]),
        ],
        kitsu: vec![(20, Some(26), list("Kenta", 26)), (21, Some(7), list("Train", 7)), (22, Some(11), list("District", 11))],
        ..Default::default()
    };
    let t = setup("arc", fake);
    let mut eps = eps_of(1, 1..=26, "Kiseki no Katana");
    eps.extend(eps_of(2, 1..=11, "Kiseki no Katana - Hanamachi-hen"));
    t.title(1, "Kiseki no Katana", &eps);
    t.run();
    assert_eq!(t.map(1, 2).anilist_id, Some(22), "season 2 is the arc its files name");
    assert_eq!(t.at(1, 2, 3.0), "District 3");
    // without the arc's name in the files, nothing is guessed
    let t2 = setup("arc2", Fake {
        shows: vec![("Kiseki no Katana", 20)],
        media: vec![
            media(20, Some(26), "FINISHED", None, "Kiseki no Katana", &[("SEQUEL", 21, "TV", Some(7))]),
            media(21, Some(7), "FINISHED", None, "Kiseki no Katana: Yoru Kisha-hen", &[("PREQUEL", 20, "TV", Some(26)), ("SEQUEL", 22, "TV", Some(11))]),
            media(22, Some(11), "FINISHED", None, "Kiseki no Katana: Hanamachi-hen", &[("PREQUEL", 21, "TV", Some(7))]),
        ],
        ..Default::default()
    });
    let mut eps = eps_of(1, 1..=26, "Kiseki no Katana");
    eps.extend(eps_of(2, 1..=11, "Kiseki no Katana"));
    t2.title(1, "Kiseki no Katana", &eps);
    t2.run();
    assert_eq!(t2.map(1, 2).kind, "refused");
}

#[test]
fn a_name_hit_that_cannot_be_the_show_is_told_from_one_that_fits() {
    let s = |first: i64, seasons: usize| Shape { first, seasons };
    let m = |format: &str, episodes: Option<i64>| MediaInfo {
        id: 1,
        id_mal: None,
        episodes,
        format: Some(format.into()),
        status: Some("FINISHED".into()),
        next_airing_episode: None,
        duration: None,
        title: "x".into(),
        romaji: None,
        relations: Vec::new(),
        description: None,
        genres: Vec::new(),
        average_score: None,
        year: None,
        studio: None,
    };
    // Silver Hour's film, Club Days' ONA, Bizarro's 6-episode OVA against a TV-sized season 1
    assert!(clearly_wrong(&m("MOVIE", Some(1)), &s(24, 1)));
    assert!(clearly_wrong(&m("ONA", Some(1)), &s(12, 1)));
    assert!(clearly_wrong(&m("OVA", Some(6)), &s(26, 5)));
    assert!(clearly_wrong(&m("TV", Some(6)), &s(26, 1)), "a third of the files");
    assert!(!clearly_wrong(&m("TV", Some(24)), &s(26, 1)));
    assert!(!clearly_wrong(&m("MOVIE", Some(1)), &s(2, 1)), "a couple of files may well be a film");
    // agreeing counts
    assert!(count_agrees(Some("TV"), Some(24), false, &s(24, 1)));
    assert!(count_agrees(Some("TV"), Some(13), false, &s(12, 1)));
    assert!(!count_agrees(Some("TV"), Some(1), false, &s(3, 1)));
    assert!(!count_agrees(Some("TV"), Some(148), false, &s(62, 1)), "Seeker x Seeker 2011 for the 1999 series");
    assert!(!count_agrees(Some("MUSIC"), Some(1), false, &s(1, 1)), "Hanabira Uta for a Seraphion film");
    assert!(count_agrees(Some("MOVIE"), Some(1), false, &s(1, 1)));
    assert!(count_agrees(Some("TV"), None, true, &s(5, 1)), "airing, no count yet");
    assert!(!count_agrees(Some("TV"), None, false, &s(10, 1)), "announced, not airing: Shinobi Kagero Season 3 for Kagero");
    // a guess must have something in common with the folder
    assert!(shares_word("Mirailompa", &["Mirailonpa: Yume no Gakuen to Kibou no Seitotachi The Animation"]));
    assert!(shares_word("rosaltta", &["Rosaletta: Crimson Fate"]));
    assert!(shares_word("Kings Harbor", &["Ouminato", "King\u{2019}s Harbor"]));
    assert!(shares_word("Boku ga Suki na no wa Neko Dakedo Neko ja Nai", &["Boku ga Suki nano wa Neko dakedo Neko ja Nai"]));
    assert!(shares_word("Seraphion 1.11 You Are (Not) Lost", &["Seraphion: 1.0 You Are (Not) Lost"]));
    assert!(!shares_word("Seraphion 3.33 You Can (Not) Undo", &["Hanabira Uta"]));
    assert!(!shares_word("Tomoyuri", &["Moonschool of the Lost", "Moon School of the Lost"]));
}

#[test]
fn a_pinned_entry_is_the_match_whatever_the_name_finds_or_the_poster_is() {
    let fake = Fake {
        // the name finds the wrong show
        shows: vec![("Seiryuu", 900), ("Local Show", 900)],
        media: vec![
            media(900, Some(1), "FINISHED", None, "Pebblestone the Great", &[]),
            media(100, Some(3), "FINISHED", None, "Gensouden Seiryuu", &[]),
        ],
        kitsu: vec![(100, Some(3), named(&["Journey East", "The Pistol", "Kouryuu"])), (900, Some(1), named(&["Stone King"]))],
        ..Default::default()
    };
    let t = setup("pin", fake);
    t.title(1, "Seiryuu", &eps_of(1, 1..=3, "Seiryuu"));
    // a title whose poster is a local file has no match at all
    t.title(2, "Local Show", &eps_of(1, 1..=3, "Local Show"));
    t.lib.db().conn().unwrap().execute("UPDATE titles SET art_source = 'local' WHERE id = 2", []).unwrap();
    assert_eq!(t.run(), 2);
    assert_eq!(t.map(1, 1).kind, "refused", "3 files against the wrong show's 1 episode");
    assert_eq!(t.map(2, 1).kind, "refused", "no AniList poster, no match");
    assert!(t.lib.current_match_with(&t.finder, 2).unwrap().is_none());

    // pinning goes through the library: the title is looked at again at once, by its pin
    let pinned = t.lib.pin_match_with(&t.finder, 1, 100).unwrap();
    assert_eq!((pinned.anilist_id, pinned.title.as_str(), pinned.pinned), (100, "Gensouden Seiryuu", true));
    assert_eq!((pinned.format.as_deref(), pinned.episodes), (Some("TV"), Some(3)));
    t.lib.db().conn().unwrap().execute("UPDATE titles SET anilist_pin = 100 WHERE id = 2", []).unwrap();
    assert_eq!(t.run(), 2);
    for id in [1, 2] {
        let s1 = t.map(id, 1);
        assert_eq!((s1.kind.as_str(), s1.anilist_id), ("sequel", Some(100)), "title {id} follows its pin");
        assert_eq!(t.at(id, 1, 1.0), "Journey East");
    }
    let current = t.lib.current_match_with(&t.finder, 1).unwrap().unwrap();
    assert_eq!((current.anilist_id, current.pinned), (100, true));

    // the cover switcher's choice no longer counts while pinned
    t.lib.db().conn().unwrap().execute("UPDATE titles SET art_choice = 3 WHERE id = 1", []).unwrap();
    assert_eq!(t.run(), 0, "nothing to look at again");
    assert_eq!(t.lib.art_next(1).unwrap().reason.as_deref(), Some("pinned"), "no cycling away from the pin");

    // undoing the pin goes back to the name's match
    t.lib.unpin_match(1).unwrap();
    assert_eq!(t.run(), 1);
    assert_eq!(t.map(1, 1).kind, "refused");
    assert_eq!(t.at(1, 1, 1.0), "Episode 1", "the pin's titles went with it");
    let current = t.lib.current_match_with(&t.finder, 1).unwrap();
    assert!(current.is_none_or(|m| !m.pinned));
}
