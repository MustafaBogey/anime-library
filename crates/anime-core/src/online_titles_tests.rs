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

/// A Kitsu list in the fake: AniList id, its `episodeCount`, and (number, name) per episode.
pub(super) type KitsuList = (i64, Option<i64>, Vec<(i64, String)>);

/// A fake AniList + Kitsu: `shows` by search name → AniList id, `media` by id, Kitsu lists by
/// AniList id (Kitsu id `k{id}`, with its `episodeCount`).
#[derive(Clone, Default)]
pub(super) struct Fake {
    pub(super) shows: Vec<(&'static str, i64)>,
    pub(super) media: Vec<(i64, String)>,
    pub(super) kitsu: Vec<KitsuList>,
    pub(super) kitsu_down: bool,
    /// Requests that reached Kitsu.
    pub(super) kitsu_count: Arc<AtomicUsize>,
    /// AniList ids whose Kitsu episode list answers 404 (hidden from anonymous requests).
    pub(super) kitsu_hidden: Vec<i64>,
    /// MyAnimeList entries' episode names, by MAL id.
    pub(super) mal: Vec<(i64, Vec<(i64, String)>)>,
    /// MyAnimeList's type markers (`Filler`, `Recap`) on those entries' episodes, by MAL id.
    pub(super) mal_kinds: Vec<(i64, Vec<(i64, &'static str)>)>,
    /// AniList's search results (the "Fix this show" kind: several entries) by query.
    pub(super) search: Vec<(&'static str, Vec<i64>)>,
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

/// A [`media`] answer with fields set (`format`, `duration`, `seasonYear`, …).
pub(super) fn fields(m: (i64, String), set: Value) -> (i64, String) {
    let mut v: Value = serde_json::from_str(&m.1).unwrap();
    for (k, x) in set.as_object().unwrap() {
        v["data"]["Media"][k] = x.clone();
    }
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
                if v["query"].as_str().is_some_and(|q| q.contains("Page(perPage: $n)")) {
                    let q = vars["q"].as_str().unwrap_or_default();
                    let ids = self.search.iter().find(|(n, _)| *n == q).map(|(_, ids)| ids.clone()).unwrap_or_default();
                    let found: Vec<Value> = ids
                        .iter()
                        .filter_map(|id| self.media.iter().find(|(m, _)| m == id))
                        .map(|(_, m)| serde_json::from_str::<Value>(m).unwrap()["data"]["Media"].clone())
                        .collect();
                    return (200, json!({ "data": { "Page": { "media": found } } }).to_string());
                }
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
            if let Some(rest) = path.strip_prefix("/mal/anime/") {
                let id: i64 = rest.split('/').next().and_then(|x| x.parse().ok()).unwrap_or(-1);
                let offset = query_num(path, "offset=").unwrap_or(0) as usize;
                let Some((_, eps)) = self.mal.iter().find(|(m, _)| *m == id) else { return (404, String::new()) };
                let marked = self.mal_kinds.iter().find(|(m, _)| *m == id).map(|(_, k)| k.as_slice()).unwrap_or_default();
                let rows: String = eps
                    .iter()
                    .skip(offset)
                    .take(100)
                    .map(|(n, t)| {
                        let span = marked
                            .iter()
                            .find(|(k, _)| k == n)
                            .map(|(_, k)| format!("<span class=\"fl-r di-ib pr4 icon-episode-type-bg\">{k}</span>"))
                            .unwrap_or_default();
                        format!(
                            "<tr class=\"episode-list-data\"><td class=\"episode-number nowrap\" data-raw=\"{n}\">{n}</td>                             <td class=\"episode-title fs12\">{span}<a href=\"x\" class=\"fl-l fw-b \">{t}</a><br><span class=\"di-ib\">{t} ro&nbsp;(jp)</span></td></tr>"
                        )
                    })
                    .collect();
                return (200, format!("<table>{rows}</table>"));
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
        .with_mal(&format!("{base}/mal"))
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

    /// Run the filler / recap queue until it is empty; how many entries it read.
    pub(super) fn kinds(&self) -> usize {
        let mut n = 0;
        loop {
            let conn = self.lib.db().conn().unwrap();
            let (want, _) = crate::episode_kinds::next_due(&conn, now_unix(), &Default::default()).unwrap();
            let Some(want) = want else { return n };
            crate::episode_kinds::fetch_one(self.lib.db(), &self.finder, &want).expect("no network error");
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
            (100, Some(3), named(&["The Copper Kettle Waltz", "Overture", "Saltwind Letters"])),
            (300, Some(2), named(&["Second Errand", "Episode 2"])),
        ],
        ..Default::default()
    };
    let t = setup("chain", fake);
    t.title(
        1,
        "Chain Show",
        &[
            ep(1, 1.0, "[Tinsel] Chain Show - S01E01.mkv"),
            ep(1, 2.0, "[Tinsel] Chain Show - S01E02 - A Kettle Left Boiling.mkv"),
            ep(1, 3.0, "[Tinsel] Chain Show - S01E03.mkv"),
            ep(2, 1.0, "[Tinsel] Chain Show - S02E01.mkv"),
            ep(2, 2.0, "[Tinsel] Chain Show - S02E02.mkv"),
            (0, 1.0, "[Tinsel] Chain Show - NCOP01.mkv".into(), Some("oped")),
            (0, 2.0, "[Tinsel] Chain Show - NCED01.mkv".into(), Some("oped")),
        ],
    );
    assert_eq!(t.run(), 1);
    assert_eq!(
        t.shown(1),
        vec![
            (0, 1.0, "Opening 1".to_string()),
            (0, 2.0, "Ending 1".to_string()),
            (1, 1.0, "The Copper Kettle Waltz".to_string()),
            (1, 2.0, "A Kettle Left Boiling".to_string()),
            (1, 3.0, "Saltwind Letters".to_string()),
            (2, 1.0, "Second Errand".to_string()),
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
    assert_eq!(t.at(1, 1, 1.0), "The Copper Kettle Waltz", "season 1 still maps");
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
    eps.push(ep(3, 3.0, "Long Show - 22 - Long 22, Platform 3 at Dusk.mkv"));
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
    assert_eq!(t.at(2, 3, 3.0), "Long 22, Platform 3 at Dusk", "the stray number keeps its file title");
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

/// A Kitsu data error: a remake's titles listed under its original too. Both seasons map,
/// neither takes titles.
#[test]
fn kitsu_lists_that_copy_another_entry_give_no_titles() {
    let copied = named(&["Rain on the Abacus", "The Ninth Lockkeeper", "Marigold Ledger", "A Spoon for the Tide"]);
    let fake = Fake {
        shows: vec![("Copy Show", 95)],
        media: vec![
            media(95, Some(4), "FINISHED", None, "Copy Show", &[("SEQUEL", 96, "TV", Some(4))]),
            media(96, Some(4), "FINISHED", None, "Copy Show Again", &[]),
        ],
        kitsu: vec![(95, Some(4), copied.clone()), (96, Some(4), copied)],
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
                "A boy mends <i>clocks</i>.<br><br>\nHis sister &amp; mentor keeps watch.<br><br>\n(Source: Crunchyroll)",
                &["Mystery", "Slice of Life"],
                77,
                2019,
                "Studio Brindle",
            ),
            // the movie the chain looks past has its own words, kept too
            about(
                media(601, Some(1), "FINISHED", None, "Bio Show Movie", &[("PREQUEL", 600, "TV", Some(2)), ("SEQUEL", 602, "TV", Some(2))]),
                "The movie.",
                &["Drama"],
                70,
                2020,
                "Studio Brindle",
            ),
            about(media(602, Some(2), "FINISHED", None, "Bio Show II", &[("PREQUEL", 601, "MOVIE", Some(1))]), "Season two's story.", &["Mystery"], 81, 2021, "Studio Brindle"),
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
    assert_eq!(a.description.as_deref(), Some("A boy mends clocks.\n\nHis sister & mentor keeps watch."), "cleaned when read");
    assert_eq!((a.genres.clone(), a.score, a.year, a.studio.as_deref()), (vec!["Mystery".to_string(), "Slice of Life".into()], Some(77), Some(2019), Some("Studio Brindle")));
    let s1 = d.season_mappings.iter().find(|m| m.season == 1).unwrap();
    assert_eq!(s1.about.as_ref().map(|a| a.anilist_id), Some(600));
    let s2 = d.season_mappings.iter().find(|m| m.season == 2).unwrap();
    let a2 = s2.about.as_ref().expect("season 2 is its own entry");
    assert_eq!((a2.anilist_id, a2.description.as_deref(), a2.score), (602, Some("Season two's story."), Some(81)));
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
    assert!(agrees("Rain AND Biscuits, Again", "Rain and biscuits, again"));
    assert!(agrees("Tea And Biscuits For The Long Walk Home", "Tea and Cake for the Long Walk Home"));
    assert!(!agrees("Pell Returns", "Pell Departs"));
    assert!(!agrees("Prologue", "Epilogue"));
    assert_eq!(usable(Some("Episode 12")), None);
    assert_eq!(usable(Some("第3話")), None);
    assert_eq!(usable(Some(" The  Kettle ")).as_deref(), Some("The Kettle"));
}

#[test]
fn one_or_two_extra_episodes_past_a_finished_entry_still_map_its_own() {
    let fake = Fake {
        shows: vec![("Quiet Orchard", 70)],
        media: vec![media(70, Some(11), "FINISHED", None, "Mister Fenwick's Quiet Orchard", &[])],
        kitsu: vec![(70, Some(11), named(&["One", "Two", "Three", "Four", "Five", "Six", "Seven", "Eight", "Nine", "Ten", "Eleven"]))],
        ..Default::default()
    };
    let t = setup("tail", fake);
    t.title(1, "Quiet Orchard", &eps_of(1, 1..=12, "Quiet Orchard"));
    t.run();
    assert_eq!(t.map(1, 1).kind, "sequel", "12 files against 11 episodes: the 11 map");
    assert_eq!(t.at(1, 1, 11.0), "Eleven");
    assert_eq!(t.at(1, 1, 12.0), crate::fallback_title(1, 12.0, None, None), "the extra keeps its own name");
}

#[test]
fn a_season_numbered_straight_through_three_entries_maps_to_each() {
    let names = |tag: &str| -> Vec<String> { (1..=13).map(|n| format!("{tag} {n}")).collect() };
    let list = |tag: &str| named(&names(tag).iter().map(String::as_str).collect::<Vec<_>>());
    let fake = Fake {
        shows: vec![("Tallow Hill", 10)],
        media: vec![
            media(10, Some(13), "FINISHED", None, "Tallow Hill", &[("SEQUEL", 11, "TV", Some(13))]),
            media(11, Some(13), "FINISHED", None, "Tallow Hill 2", &[("PREQUEL", 10, "TV", Some(13)), ("SEQUEL", 12, "TV", Some(13))]),
            media(12, Some(13), "FINISHED", None, "Tallow Hill 3", &[("PREQUEL", 11, "TV", Some(13)), ("SEQUEL", 13, "TV", Some(13))]),
            media(13, Some(13), "FINISHED", None, "Tallow Hill 4", &[("PREQUEL", 12, "TV", Some(13))]),
        ],
        kitsu: vec![(10, Some(13), list("One")), (11, Some(13), list("Two")), (12, Some(13), list("Three"))],
        ..Default::default()
    };
    let t = setup("thru", fake);
    // 1-40: three seasons and one extra past the third's end
    t.title(1, "Tallow Hill", &eps_of(1, 1..=40, "Tallow Hill"));
    t.run();
    let m = t.map(1, 1);
    assert_eq!(m.kind, "sequel");
    assert_eq!(m.parts.iter().map(|p| (p.anilist_id, p.first, p.last)).collect::<Vec<_>>(), vec![(10, 1, 13), (11, 14, 26), (12, 27, 39)]);
    assert_eq!(t.at(1, 1, 14.0), "Two 1");
    assert_eq!(t.at(1, 1, 39.0), "Three 13");
    assert_eq!(t.at(1, 1, 40.0), crate::fallback_title(1, 40.0, None, None));
    // the third entry not all there yet (1-36: 13 + 13 + 10 of 13) still maps
    t.lib.db().conn().unwrap().execute_batch("DELETE FROM episodes; DELETE FROM titles; DELETE FROM online_title_state;").unwrap();
    t.title(3, "Tallow Hill", &eps_of(1, 1..=36, "Tallow Hill"));
    t.run();
    assert_eq!(t.map(3, 1).parts.iter().map(|p| (p.anilist_id, p.first, p.last)).collect::<Vec<_>>(), vec![(10, 1, 13), (11, 14, 26), (12, 27, 36)]);
    // the next folder numbered after the seasons the first one held ('S4') follows on
    let mut eps = eps_of(1, 1..=40, "Tallow Hill");
    eps.extend(eps_of(4, 1..=13, "Tallow Hill"));
    t.lib.db().conn().unwrap().execute_batch("DELETE FROM episodes; DELETE FROM titles; DELETE FROM online_title_state;").unwrap();
    t.title(2, "Tallow Hill", &eps);
    t.run();
    assert_eq!(t.map(2, 4).kind, "sequel");
    assert_eq!(t.map(2, 4).anilist_id, Some(13));
}

#[test]
fn the_last_season_not_all_downloaded_maps_what_is_there() {
    let fake = Fake {
        shows: vec![("Gildmere Watch", 10), ("Two Seasons", 20), ("Remade", 30)],
        media: vec![
            media(10, Some(17), "FINISHED", None, "Gildmere Watch", &[]),
            media(20, Some(6), "FINISHED", None, "Two Seasons", &[("SEQUEL", 21, "TV", Some(6))]),
            media(21, Some(6), "FINISHED", None, "Two Seasons II", &[("PREQUEL", 20, "TV", Some(6))]),
            media(30, Some(13), "FINISHED", None, "Remade", &[]),
        ],
        kitsu: vec![
            (10, Some(17), numbered(1..=17, "Gild")),
            (20, Some(6), numbered(1..=6, "One")),
            (21, Some(6), numbered(1..=6, "Two")),
            (30, Some(13), numbered(1..=13, "Remade")),
        ],
        ..Default::default()
    };
    let t = setup("partial", fake);
    // pinned, 1-14 without 6, of 17
    let mut eps = eps_of(1, 1..=5, "Gildmere Watch");
    eps.extend(eps_of(1, 7..=14, "Gildmere Watch"));
    t.title(1, "Gildmere Watch", &eps);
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
    assert_eq!((m.kind.as_str(), m.parts.iter().map(|p| (p.first, p.last)).collect::<Vec<_>>()), ("sequel", vec![(1, 14)]));
    assert_eq!(t.at(1, 1, 10.0), "Gild 10");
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
    // Quillfeather: a first season (24), two films, Second Frost (11); 9 of Second Frost
    // downloaded, and one film in a 'Movies' folder the scanner made season 3
    let fake = Fake {
        shows: vec![("Quillfeather", 10)],
        media: vec![
            media(10, Some(24), "FINISHED", None, "Quillfeather", &[("SEQUEL", 11, "MOVIE", Some(1))]),
            media(11, Some(1), "FINISHED", None, "Quillfeather: Glass Bell", &[("PREQUEL", 10, "TV", Some(24)), ("SEQUEL", 12, "MOVIE", Some(1))]),
            media(12, Some(1), "FINISHED", None, "Quillfeather: Riverside", &[("PREQUEL", 11, "MOVIE", Some(1)), ("SEQUEL", 13, "TV", Some(11))]),
            media(13, Some(11), "FINISHED", None, "Quillfeather: Second Frost", &[("PREQUEL", 12, "MOVIE", Some(1))]),
        ],
        kitsu: vec![(10, Some(24), numbered(1..=24, "Quill")), (13, Some(11), numbered(1..=11, "Frost"))],
        ..Default::default()
    };
    let t = setup("movies_tab", fake);
    let mut eps = eps_of(1, 1..=24, "Quillfeather");
    eps.extend(eps_of(2, 1..=9, "Quillfeather"));
    eps.push(ep(3, 1.0, "Movies/Quillfeather - Glass Bell (2019).mkv"));
    t.title(1, "Quillfeather", &eps);
    t.run();
    assert_eq!(t.map(1, 2).kind, "sequel");
    assert_eq!(t.map(1, 2).anilist_id, Some(13));
    assert_eq!(t.at(1, 2, 9.0), "Frost 9");
}

#[test]
fn an_episode_0_anilist_counts_in_the_first_part_shifts_the_split() {
    // files 0-19; AniList counts 11 (0-10) + 9, the episode lists 10 + 9
    let names = |tag: &str, n: i64| -> Vec<String> { (1..=n).map(|i| format!("{tag} {i}")).collect() };
    let list = |tag: &str, n: i64| named(&names(tag, n).iter().map(String::as_str).collect::<Vec<_>>());
    let fake = Fake {
        shows: vec![("Sorrel", 10)],
        media: vec![
            media(10, Some(11), "FINISHED", None, "Sorrel II", &[("SEQUEL", 11, "TV", Some(9))]),
            media(11, Some(9), "FINISHED", None, "Sorrel II Part 2", &[("PREQUEL", 10, "TV", Some(11))]),
        ],
        kitsu: vec![(10, Some(10), list("One", 10)), (11, Some(9), list("Two", 9))],
        ..Default::default()
    };
    let t = setup("zero", fake);
    t.title(1, "Sorrel", &eps_of(1, 0..=19, "Sorrel"));
    t.run();
    let m = t.map(1, 1);
    assert_eq!(m.kind, "sequel");
    assert_eq!(m.parts.iter().map(|p| (p.anilist_id, p.first, p.last, p.offset)).collect::<Vec<_>>(), vec![(10, 1, 10, 0), (11, 11, 19, 10)]);
    assert_eq!(t.at(1, 1, 10.0), "One 10");
    assert_eq!(t.at(1, 1, 11.0), "Two 1");
    assert_eq!(t.at(1, 1, 19.0), "Two 9");
    // without the episode 0, 1-19 against 11 + 9 is still no fit
    t.lib.db().conn().unwrap().execute_batch("DELETE FROM episodes; DELETE FROM titles; DELETE FROM online_title_state;").unwrap();
    t.title(2, "Sorrel", &eps_of(1, 1..=19, "Sorrel"));
    t.run();
    assert_eq!(t.map(2, 1).kind, "refused");
}

#[test]
fn a_season_named_for_a_later_arc_skips_the_one_between() {
    let names = |tag: &str, n: i64| -> Vec<String> { (1..=n).map(|i| format!("{tag} {i}")).collect() };
    let list = |tag: &str, n: i64| named(&names(tag, n).iter().map(String::as_str).collect::<Vec<_>>());
    let fake = Fake {
        shows: vec![("Corvane Tidebook", 20)],
        media: vec![
            media(20, Some(22), "FINISHED", None, "Corvane Tidebook", &[("SEQUEL", 21, "TV", Some(5))]),
            media(21, Some(5), "FINISHED", None, "Corvane Tidebook: Salt Road", &[("PREQUEL", 20, "TV", Some(22)), ("SEQUEL", 22, "TV", Some(9))]),
            media(22, Some(9), "FINISHED", None, "Corvane Tidebook: Lighthouse Keepers", &[("PREQUEL", 21, "TV", Some(5))]),
        ],
        kitsu: vec![(20, Some(22), list("Tide", 22)), (21, Some(5), list("Road", 5)), (22, Some(9), list("Lamp", 9))],
        ..Default::default()
    };
    let t = setup("arc", fake);
    let mut eps = eps_of(1, 1..=22, "Corvane Tidebook");
    eps.extend(eps_of(2, 1..=9, "Corvane Tidebook - Lighthouse Keepers"));
    t.title(1, "Corvane Tidebook", &eps);
    t.run();
    assert_eq!(t.map(1, 2).anilist_id, Some(22), "season 2 is the arc its files name");
    assert_eq!(t.at(1, 2, 3.0), "Lamp 3");
    // without the arc's name in the files, nothing is guessed
    let t2 = setup("arc2", Fake {
        shows: vec![("Corvane Tidebook", 20)],
        media: vec![
            media(20, Some(22), "FINISHED", None, "Corvane Tidebook", &[("SEQUEL", 21, "TV", Some(5))]),
            media(21, Some(5), "FINISHED", None, "Corvane Tidebook: Salt Road", &[("PREQUEL", 20, "TV", Some(22)), ("SEQUEL", 22, "TV", Some(9))]),
            media(22, Some(9), "FINISHED", None, "Corvane Tidebook: Lighthouse Keepers", &[("PREQUEL", 21, "TV", Some(5))]),
        ],
        ..Default::default()
    });
    let mut eps = eps_of(1, 1..=22, "Corvane Tidebook");
    eps.extend(eps_of(2, 1..=9, "Corvane Tidebook"));
    t2.title(1, "Corvane Tidebook", &eps);
    t2.run();
    assert_eq!(t2.map(1, 2).kind, "refused");
}

#[test]
fn a_name_hit_that_cannot_be_the_show_is_told_from_one_that_fits() {
    let s = |first: i64, seasons: usize| Shape { first, seasons, minutes: None, files: first, says: None };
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
    // a film, a one-episode ONA, a 5-episode OVA against a TV-sized season 1
    assert!(clearly_wrong(&m("MOVIE", Some(1)), &s(26, 1)));
    assert!(clearly_wrong(&m("ONA", Some(1)), &s(10, 1)));
    assert!(clearly_wrong(&m("OVA", Some(5)), &s(22, 4)));
    assert!(clearly_wrong(&m("TV", Some(7)), &s(22, 1)), "a third of the files");
    assert!(!clearly_wrong(&m("TV", Some(20)), &s(22, 1)));
    assert!(!clearly_wrong(&m("MOVIE", Some(1)), &s(2, 1)), "a couple of files may well be a film");
    // agreeing counts
    assert!(count_agrees(Some("TV"), Some(22), false, &s(22, 1)));
    assert!(count_agrees(Some("TV"), Some(11), false, &s(10, 1)));
    assert!(!count_agrees(Some("TV"), Some(1), false, &s(3, 1)));
    assert!(!count_agrees(Some("TV"), Some(131), false, &s(57, 1)), "a long remake for the shorter original series");
    assert!(!count_agrees(Some("MUSIC"), Some(1), false, &s(1, 1)), "a music video for a film");
    assert!(count_agrees(Some("MOVIE"), Some(1), false, &s(1, 1)));
    assert!(count_agrees(Some("TV"), None, true, &s(5, 1)), "airing, no count yet");
    assert!(!count_agrees(Some("TV"), None, false, &s(10, 1)), "announced, not airing: a show's next season for the show");
    // a guess must have something in common with the folder
    assert!(shares_word("Pemberlo", &["Pemberlu and the Drum of Hours"]));
    assert!(shares_word("vantorel", &["Vantorrel: Ashen Tide"]));
    assert!(shares_word("Smiths Lantern", &["Kajiya no Akari", "Smith\u{2019}s Lantern"]));
    assert!(shares_word("Ame ni Utau no wa Kaze Dake", &["Ame ni Utauno wa Kaze dake"]));
    assert!(shares_word("Orvane Chronicle Remastered", &["Orvane: The Chronicle"]));
    assert!(!shares_word("Orvane 3", &["Petal Hymn"]));
    assert!(!shares_word("Kasumiya", &["Riverglass of the Hidden", "River Glass of the Hidden"]));
    // files the entry plainly isn't: two-hour films against a three-minute short or a TV series,
    // a folder of nothing but OVAs against a TV series; a bundled edition is no contradiction
    let timed = |minutes: f64, says: Option<&'static str>| Shape { first: 3, seasons: 1, minutes: Some(minutes), files: 3, says };
    let specials = |says: Option<&'static str>| Shape { first: 0, seasons: 0, minutes: None, files: 2, says };
    let lasting = |format: &str, d: i64| MediaInfo { duration: Some(d), ..m(format, Some(12)) };
    assert!(contradicts(&lasting("ONA", 3), &timed(125.0, None)).is_some());
    assert!(contradicts(&lasting("TV", 25), &timed(92.0, None)).is_some());
    assert!(contradicts(&lasting("TV", 24), &specials(Some("OVA"))).is_some());
    assert!(contradicts(&lasting("TV", 24), &timed(25.0, Some("OVA"))).is_none(), "a show with its OVAs in the name");
    assert!(contradicts(&lasting("TV_SHORT", 5), &timed(24.0, None)).is_none(), "five shorts a file");
    assert!(contradicts(&lasting("TV", 24), &timed(47.0, None)).is_none(), "double episodes");
    assert!(contradicts(&lasting("OVA", 25), &specials(Some("OVA"))).is_none());
}

#[test]
fn a_pinned_entry_is_the_match_whatever_the_name_finds_or_the_poster_is() {
    let fake = Fake {
        // the name finds the wrong show
        shows: vec![("Kestrelmoor", 4410), ("Local Show", 4410)],
        media: vec![
            media(4410, Some(1), "FINISHED", None, "Brindlemoor Post Office", &[]),
            media(3120, Some(3), "FINISHED", None, "Kestrelmoor Saga", &[]),
        ],
        kitsu: vec![(3120, Some(3), named(&["Over the Weir", "The Tin Compass", "Larkspur"])), (4410, Some(1), named(&["Letters by Night"]))],
        ..Default::default()
    };
    let t = setup("pin", fake);
    t.title(1, "Kestrelmoor", &eps_of(1, 1..=3, "Kestrelmoor"));
    // a title whose poster is a local file has no match at all
    t.title(2, "Local Show", &eps_of(1, 1..=3, "Local Show"));
    t.lib.db().conn().unwrap().execute("UPDATE titles SET art_source = 'local' WHERE id = 2", []).unwrap();
    assert_eq!(t.run(), 2);
    assert_eq!(t.map(1, 1).kind, "refused", "3 files against the wrong show's 1 episode");
    assert_eq!(t.map(2, 1).kind, "refused", "no AniList poster, no match");
    assert!(t.lib.current_match_with(&t.finder, 2).unwrap().is_none());

    // pinning goes through the library: the title is looked at again at once, by its pin
    let pinned = t.lib.pin_match_with(&t.finder, 1, 3120).unwrap();
    assert_eq!((pinned.anilist_id, pinned.title.as_str(), pinned.pinned), (3120, "Kestrelmoor Saga", true));
    assert_eq!((pinned.format.as_deref(), pinned.episodes), (Some("TV"), Some(3)));
    t.lib.db().conn().unwrap().execute("UPDATE titles SET anilist_pin = 3120 WHERE id = 2", []).unwrap();
    assert_eq!(t.run(), 2);
    for id in [1, 2] {
        let s1 = t.map(id, 1);
        assert_eq!((s1.kind.as_str(), s1.anilist_id), ("sequel", Some(3120)), "title {id} follows its pin");
        assert_eq!(t.at(id, 1, 1.0), "Over the Weir");
    }
    let current = t.lib.current_match_with(&t.finder, 1).unwrap().unwrap();
    assert_eq!((current.anilist_id, current.pinned), (3120, true));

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

#[test]
fn names_kitsu_never_gave_come_from_myanimelist() {
    let fake = Fake {
        shows: vec![("Moon Show", 700)],
        media: vec![
            media(700, Some(3), "FINISHED", None, "Moon Show", &[("SEQUEL", 800, "TV", Some(4))]),
            media(800, Some(4), "FINISHED", None, "Moon Show II", &[("PREQUEL", 700, "TV", Some(3))]),
        ],
        // season 1: Kitsu names one of three; season 2: Kitsu splits it, two of four, no names
        kitsu: vec![
            (700, Some(3), named(&["A Lunar Start", "Episode 2", "Episode 3"])),
            (800, Some(2), named(&["Episode 1", "Episode 2"])),
        ],
        mal: vec![
            (5700, named(&["Not This One", "The Crater &amp; the Sea", "Tides"])),
            (5800, named(&["Second Moon", "Night Market", "Dawn", "The Last Orbit"])),
        ],
        ..Default::default()
    };
    let t = setup("mal_names", fake);
    let mut eps = eps_of(1, 1..=3, "Moon Show");
    eps.extend(eps_of(2, 1..=4, "Moon Show"));
    t.title(1, "Moon Show", &eps);
    t.run();
    // Kitsu's own name stays; the missing ones come from MyAnimeList, by number
    assert_eq!(t.at(1, 1, 1.0), "A Lunar Start");
    assert_eq!(t.at(1, 1, 2.0), "The Crater & the Sea");
    assert_eq!(t.at(1, 1, 3.0), "Tides");
    // Kitsu's list doesn't fit the season: MyAnimeList's whole
    assert_eq!(t.at(1, 2, 1.0), "Second Moon");
    assert_eq!(t.at(1, 2, 4.0), "The Last Orbit");
}

#[test]
fn seasons_that_share_one_entry_each_map_to_their_stretch_of_it() {
    let fake = Fake {
        shows: vec![("Pewter Fold", 10)],
        media: vec![
            media(10, Some(11), "FINISHED", None, "Pewter Fold", &[("SEQUEL", 11, "TV", Some(4))]),
            media(11, Some(4), "FINISHED", None, "Pewter Fold Dash", &[("PREQUEL", 10, "TV", Some(11))]),
        ],
        kitsu: vec![(10, Some(11), numbered(1..=11, "Fold")), (11, Some(4), numbered(1..=4, "Dash"))],
        ..Default::default()
    };
    let t = setup("shares", fake);
    // one eleven-episode entry released as seasons of 4, 3 and 4, each numbered from 1; then its sequel
    let mut eps = eps_of(1, 1..=4, "Pewter Fold");
    eps.extend(eps_of(2, 1..=3, "Pewter Fold"));
    eps.extend(eps_of(3, 1..=4, "Pewter Fold"));
    eps.extend(eps_of(4, 1..=4, "Pewter Fold"));
    t.title(1, "Pewter Fold", &eps);
    t.run();
    assert_eq!(t.at(1, 1, 3.0), "Fold 3");
    assert_eq!(t.at(1, 2, 1.0), "Fold 5");
    assert_eq!(t.at(1, 3, 4.0), "Fold 11");
    assert_eq!(t.at(1, 4, 1.0), "Dash 1", "the chain carries on after the shared entry");
    let c = t.map(1, 2).count.unwrap();
    assert_eq!((c.anilist_id, c.official, c.owned, c.missing), (10, Some(3), 3, 0), "each season counts its own stretch");
    assert_eq!(t.map(1, 3).count.unwrap().official, Some(4));
    assert_eq!(t.map(1, 4).count.unwrap().anilist_id, 11);
}

#[test]
fn an_edition_of_joined_shorts_maps_and_a_season_that_names_its_entry_maps_after_a_refusal() {
    let fake = Fake {
        shows: vec![("Hollin Ferry", 20)],
        media: vec![
            fields(media(20, Some(6), "FINISHED", None, "Hollin Ferry", &[("SEQUEL", 21, "TV", Some(2))]), json!({ "format": "TV_SHORT", "duration": 5 })),
            media(21, Some(2), "FINISHED", None, "Hollin Ferry 2", &[("PREQUEL", 20, "TV_SHORT", Some(6)), ("SEQUEL", 22, "ONA", Some(3))]),
            fields(media(22, Some(3), "FINISHED", None, "Hollin Ferry: Afterlight", &[("PREQUEL", 21, "TV", Some(2))]), json!({ "format": "ONA" })),
        ],
        kitsu: vec![
            (20, Some(6), named(&["Alpha", "Beta", "Gamma", "Delta", "Epsilon", "Zeta"])),
            (21, Some(2), numbered(1..=2, "Second")),
            (22, Some(3), numbered(1..=3, "Glow")),
        ],
        ..Default::default()
    };
    let t = setup("bundle", fake);
    // season 1: the five-minute shorts three to a file; season 3: a two-part finale AniList
    // files elsewhere; season 4: 'Afterlight', by its name and its count
    let mut eps = eps_of(1, 1..=2, "Hollin Ferry");
    eps.extend(eps_of(2, 1..=2, "Hollin Ferry 2"));
    eps.extend(eps_of(3, 1..=2, "Hollin Ferry Finale"));
    eps.extend(eps_of(4, 1..=3, "Hollin Ferry Afterlight"));
    t.title(1, "Hollin Ferry", &eps);
    t.lib.db().conn().unwrap().execute("UPDATE episodes SET duration_ms = CASE season WHEN 1 THEN 15 ELSE 24 END * 60000 WHERE title_id = 1", []).unwrap();
    t.run();
    assert_eq!(t.at(1, 1, 1.0), "Alpha / Beta / Gamma");
    assert_eq!(t.at(1, 1, 2.0), "Delta / Epsilon / Zeta");
    let c = t.map(1, 1).count.unwrap();
    assert_eq!((c.anilist_id, c.official, c.owned, c.missing), (20, Some(2), 2, 0), "two files, the whole edition");
    assert_eq!(t.at(1, 2, 2.0), "Second 2");
    let s3 = t.map(1, 3);
    assert_eq!(s3.kind, "refused");
    assert!(s3.count_reason.as_deref().unwrap().contains("season 4 is"), "{:?}", s3.count_reason);
    let s4 = t.map(1, 4);
    assert_eq!((s4.kind.as_str(), s4.anilist_id, s4.count.map(|c| c.anilist_id)), ("sequel", Some(22), Some(22)));
    assert_eq!(t.at(1, 4, 3.0), "Glow 3");
}

#[test]
fn a_gap_inside_a_seasons_exact_extent_still_maps_and_the_next_season_follows() {
    let fake = Fake {
        shows: vec![("Fennick Row", 30), ("Sparse Show", 34)],
        media: vec![
            media(34, Some(12), "FINISHED", None, "Sparse Show", &[]),
            media(30, Some(12), "FINISHED", None, "Fennick Row", &[("SEQUEL", 31, "TV", Some(13))]),
            media(31, Some(13), "FINISHED", None, "Fennick Row Lamplight", &[("SEQUEL", 32, "TV", Some(13))]),
            media(32, Some(13), "FINISHED", None, "Fennick Row Lamplight Part 2", &[("SEQUEL", 33, "TV", Some(6))]),
            media(33, Some(6), "FINISHED", None, "Fennick Row Third", &[]),
        ],
        kitsu: vec![
            (30, Some(12), numbered(1..=12, "One")),
            (31, Some(13), numbered(1..=13, "Mid")),
            (32, Some(13), numbered(1..=13, "Mid B")),
            (33, Some(6), numbered(1..=6, "Late")),
        ],
        ..Default::default()
    };
    let t = setup("gap", fake);
    // season 2 is both parts, 1-26 with 11 missing on disk
    let mut eps = eps_of(1, 1..=12, "Fennick Row");
    eps.extend(eps_of(2, 1..=26, "Fennick Row").into_iter().filter(|e| e.1 != 11.0));
    eps.extend(eps_of(3, 1..=6, "Fennick Row"));
    t.title(1, "Fennick Row", &eps);
    // a lone season of 1, 2 and 12 of 12: far too gappy to be told by its extent
    t.title(2, "Sparse Show", &[ep(1, 1.0, "Sparse Show - 01.mkv"), ep(1, 2.0, "Sparse Show - 02.mkv"), ep(1, 12.0, "Sparse Show - 12.mkv")]);
    t.run();
    assert_eq!(t.map(2, 1).kind, "refused");
    let m = t.map(1, 2);
    assert_eq!(m.parts.iter().map(|p| (p.anilist_id, p.first, p.last)).collect::<Vec<_>>(), vec![(31, 1, 13), (32, 14, 26)]);
    assert_eq!(t.at(1, 2, 6.0), "Mid 6");
    assert_eq!(t.at(1, 2, 26.0), "Mid B 13");
    assert_eq!((t.map(1, 3).anilist_id, t.at(1, 3, 1.0).as_str()), (Some(33), "Late 1"), "the next season follows");
}

#[test]
fn a_season_one_short_of_its_entry_maps_when_the_next_season_is_the_entry_after() {
    let fake = Fake {
        shows: vec![("Ambrel Yard", 40)],
        media: vec![
            media(40, Some(21), "FINISHED", None, "Ambrel Yard", &[("SEQUEL", 41, "TV", Some(18))]),
            media(41, Some(18), "FINISHED", None, "Ambrel Yard Beyond", &[("PREQUEL", 40, "TV", Some(21))]),
        ],
        kitsu: vec![(40, Some(21), numbered(1..=21, "Yard")), (41, Some(18), numbered(1..=18, "Beyond"))],
        ..Default::default()
    };
    let t = setup("short", fake);
    // each season's last episode is filed with the specials
    let mut eps = eps_of(1, 1..=20, "Ambrel Yard");
    eps.extend(eps_of(2, 1..=17, "Ambrel Yard"));
    t.title(1, "Ambrel Yard", &eps);
    t.run();
    assert_eq!((t.map(1, 1).anilist_id, t.at(1, 1, 20.0).as_str()), (Some(40), "Yard 20"));
    assert_eq!((t.map(1, 2).anilist_id, t.at(1, 2, 17.0).as_str()), (Some(41), "Beyond 17"));
    let c = t.map(1, 1).count.unwrap();
    assert_eq!((c.owned, c.missing), (20, 1));
}

#[test]
fn ovas_the_chain_looks_past_are_seasons_when_named_or_in_line() {
    let ova = |m: (i64, String)| fields(m, json!({ "format": "OVA" }));
    let fake = Fake {
        shows: vec![("Quillbarrow", 50), ("Velmora Keep", 60)],
        media: vec![
            media(50, Some(10), "FINISHED", None, "Quillbarrow", &[("SEQUEL", 51, "OVA", Some(3))]),
            ova(media(51, Some(3), "FINISHED", None, "Quillbarrow: Glass Heron", &[("SEQUEL", 52, "TV", Some(12))])),
            media(52, Some(12), "FINISHED", None, "Quillbarrow: Low Comet", &[("SEQUEL", 53, "TV", Some(8))]),
            media(53, Some(8), "FINISHED", None, "Quillbarrow: Low Comet Part 2", &[]),
            media(60, Some(11), "FINISHED", None, "Velmora Keep", &[("SEQUEL", 61, "OVA", Some(4))]),
            ova(media(61, Some(4), "FINISHED", None, "Velmora Keep Second", &[("SEQUEL", 62, "OVA", Some(5))])),
            ova(media(62, Some(5), "FINISHED", None, "Velmora Keep III", &[("SEQUEL", 63, "OVA", Some(2))])),
            ova(media(63, Some(2), "FINISHED", None, "Velmora Keep Epilogue", &[])),
        ],
        kitsu: vec![
            (51, Some(3), numbered(1..=3, "Heron")),
            (52, Some(12), numbered(1..=12, "Comet")),
            (53, Some(8), numbered(1..=8, "Comet B")),
            (61, Some(4), numbered(1..=4, "Keep II")),
            (62, Some(5), numbered(1..=5, "Keep III")),
            (63, Some(2), numbered(1..=2, "Keep Epilogue")),
        ],
        ..Default::default()
    };
    let t = setup("looked_past", fake);
    // the three-episode OVA between two TV seasons, named in its files
    let mut eps = eps_of(1, 1..=10, "Quillbarrow");
    eps.extend(eps_of(2, 1..=3, "Quillbarrow Glass Heron"));
    eps.extend(eps_of(3, 1..=20, "Quillbarrow Low Comet"));
    t.title(1, "Quillbarrow", &eps);
    // OVAs after the TV season and nothing after them, each holding a season, not named
    let mut eps = eps_of(1, 1..=11, "Velmora Keep");
    eps.extend(eps_of(2, 1..=4, "Velmora Keep II"));
    eps.extend(eps_of(3, 1..=5, "Velmora Keep III"));
    eps.extend(eps_of(4, 1..=2, "Velmora Keep V"));
    t.title(2, "Velmora Keep", &eps);
    t.run();
    assert_eq!((t.map(1, 2).anilist_id, t.at(1, 2, 3.0).as_str()), (Some(51), "Heron 3"));
    assert_eq!(t.map(1, 2).count.unwrap().official, Some(3));
    assert_eq!(t.map(1, 3).parts.iter().map(|p| (p.anilist_id, p.first, p.last)).collect::<Vec<_>>(), vec![(52, 1, 12), (53, 13, 20)]);
    assert_eq!(t.map(1, 3).count.unwrap().kind, "split");
    for (s, id, last, name) in [(2, 61, 4.0, "Keep II 4"), (3, 62, 5.0, "Keep III 5"), (4, 63, 2.0, "Keep Epilogue 2")] {
        let m = t.map(2, s);
        assert_eq!((m.anilist_id, m.count.map(|c| c.anilist_id)), (Some(id), Some(id)), "season {s}");
        assert_eq!(t.at(2, s, last), name);
    }
}

#[test]
fn an_entry_and_the_special_after_it_make_one_season() {
    let fake = Fake {
        shows: vec![("Isoren", 70)],
        media: vec![
            media(70, Some(10), "FINISHED", None, "Isoren", &[("SEQUEL", 71, "SPECIAL", Some(2))]),
            fields(media(71, Some(2), "FINISHED", None, "Isoren Specials", &[]), json!({ "format": "SPECIAL" })),
        ],
        kitsu: vec![(70, Some(10), numbered(1..=10, "Isle")), (71, Some(2), named(&["Reed Whistle", "Quiet Ferry"]))],
        ..Default::default()
    };
    let t = setup("with_special", fake);
    t.title(1, "Isoren", &eps_of(1, 1..=12, "Isoren"));
    t.run();
    let m = t.map(1, 1);
    assert_eq!(m.parts.iter().map(|p| (p.anilist_id, p.first, p.last)).collect::<Vec<_>>(), vec![(70, 1, 10), (71, 11, 12)]);
    assert_eq!(t.at(1, 1, 10.0), "Isle 10");
    assert_eq!(t.at(1, 1, 12.0), "Quiet Ferry");
    let c = m.count.unwrap();
    assert_eq!((c.kind.as_str(), c.official, c.missing), ("split", Some(12), 0));
}

#[test]
fn kitsu_listing_a_seasons_two_entries_as_one_names_the_whole_season() {
    let fake = Fake {
        shows: vec![("Sable Wicket", 80)],
        media: vec![
            media(80, Some(4), "FINISHED", None, "Sable Wicket", &[("SEQUEL", 81, "TV", Some(6))]),
            media(81, Some(6), "FINISHED", None, "Sable Wicket (2003)", &[]),
        ],
        // Kitsu has one entry of 10 for the two
        kitsu: vec![(80, Some(10), numbered(1..=10, "Wicket"))],
        ..Default::default()
    };
    let t = setup("whole_list", fake);
    t.title(1, "Sable Wicket", &eps_of(1, 1..=10, "Sable Wicket"));
    t.run();
    assert_eq!(t.map(1, 1).parts.len(), 2);
    assert_eq!(t.at(1, 1, 1.0), "Wicket 1");
    assert_eq!(t.at(1, 1, 10.0), "Wicket 10");
}

#[test]
fn an_ova_numbered_in_among_the_seasons_is_placed_by_its_year_and_otherwise_stays_past_the_end() {
    let year = |m: (i64, String), y: i64| fields(m, json!({ "seasonYear": y }));
    let fake = Fake {
        shows: vec![("Calderwick", 90), ("Ninefold Atrium", 100)],
        media: vec![
            year(media(90, Some(5), "FINISHED", None, "Calderwick", &[("SEQUEL", 91, "TV", Some(5))]), 2006),
            year(media(91, Some(5), "FINISHED", None, "Calderwick 2", &[("SEQUEL", 92, "TV", Some(5))]), 2006),
            year(media(92, Some(5), "FINISHED", None, "Calderwick 3", &[("SEQUEL", 93, "TV", Some(5)), ("SIDE_STORY", 95, "OVA", Some(1))]), 2009),
            year(media(93, Some(5), "FINISHED", None, "Calderwick 4", &[]), 2012),
            fields(media(95, Some(1), "FINISHED", None, "Calderwick 2: Low Tide", &[]), json!({ "format": "OVA", "seasonYear": 2007 })),
            year(media(100, Some(7), "FINISHED", None, "Ninefold Atrium", &[("SIDE_STORY", 101, "SPECIAL", Some(1))]), 2001),
            fields(media(101, Some(1), "FINISHED", None, "Ninefold Atrium: Wax Seals", &[]), json!({ "format": "SPECIAL", "seasonYear": 2002 })),
        ],
        kitsu: vec![
            (90, Some(5), numbered(1..=5, "One")),
            (91, Some(5), numbered(1..=5, "Two")),
            (92, Some(5), numbered(1..=5, "Three")),
            (95, Some(1), named(&["Low Tide"])),
            (100, Some(7), numbered(1..=7, "Atrium")),
        ],
        ..Default::default()
    };
    let t = setup("extras", fake);
    // three seasons numbered straight through, with the OVA released between the second and third
    t.title(1, "Calderwick", &eps_of(1, 1..=16, "Calderwick"));
    // one season and a file past it, a special AniList relates from about the same time: as
    // before, a bonus episode past the end (nothing says it sits elsewhere)
    t.title(2, "Ninefold Atrium", &eps_of(1, 1..=8, "Ninefold Atrium"));
    t.run();
    let m = t.map(1, 1);
    assert_eq!(m.parts.iter().map(|p| (p.anilist_id, p.first, p.last)).collect::<Vec<_>>(), vec![(90, 1, 5), (91, 6, 10), (95, 11, 11), (92, 12, 16)]);
    assert_eq!(t.at(1, 1, 11.0), "Low Tide");
    assert_eq!(t.at(1, 1, 12.0), "Three 1");
    assert_eq!(t.at(1, 1, 16.0), "Three 5");
    let m = t.map(2, 1);
    assert_eq!(m.parts.iter().map(|p| (p.anilist_id, p.first, p.last)).collect::<Vec<_>>(), vec![(100, 1, 7)]);
    assert_eq!(t.at(2, 1, 7.0), "Atrium 7");
    assert_eq!(t.at(2, 1, 8.0), crate::fallback_title(1, 8.0, None, None));
}

#[test]
fn a_list_that_repeats_another_in_other_words_gives_way_to_myanimelists() {
    let first = ["Morning at the Mill", "A Letter Goes Astray", "The Bridge Toll", "Snow on the Orchard"];
    let fake = Fake {
        shows: vec![("Millbrook Diaries", 110)],
        media: vec![
            media(110, Some(4), "FINISHED", None, "Millbrook Diaries", &[("SEQUEL", 111, "TV", Some(4))]),
            media(111, Some(4), "FINISHED", None, "Millbrook Diaries 2", &[("PREQUEL", 110, "TV", Some(4))]),
        ],
        kitsu: vec![
            (110, Some(4), named(&first)),
            // the second season's list: the first's names in other words
            (111, Some(4), named(&["Mill Morning", "The Astray Letter", "Toll of the Bridge", "Orchard Snow"])),
        ],
        mal: vec![(5110, named(&first)), (5111, named(&["Spring Cleaning", "Lost Keys", "The Harvest Fair", "Lanterns Home"]))],
        ..Default::default()
    };
    let t = setup("reworded", fake);
    let mut eps = eps_of(1, 1..=4, "Millbrook Diaries");
    eps.extend(eps_of(2, 1..=4, "Millbrook Diaries"));
    t.title(1, "Millbrook Diaries", &eps);
    t.run();
    assert_eq!(t.at(1, 1, 1.0), "Morning at the Mill");
    assert_eq!(t.at(1, 2, 1.0), "Spring Cleaning");
    assert_eq!(t.at(1, 2, 4.0), "Lanterns Home");

    // names by arc and a numeral repeat no other list
    let list = |id: &str, names: &[&str]| Some(ProviderList { kitsu_id: id.into(), episode_count: None, episodes: named(names).into_iter().map(|(number, t)| ProviderEpisode { number, english: Some(t), romaji: None, kind: None }).collect() });
    let lists: Lists = HashMap::from([
        (1, list("a", &["Market Day I", "Market Day II", "Harbour Fog I", "Harbour Fog II"])),
        (2, list("b", &["Kettle Song I", "Kettle Song II", "Kettle Song III", "Kettle Song IV"])),
    ]);
    assert!(copied_lists(&lists).is_empty());
}

#[test]
fn a_match_the_files_plainly_contradict_is_no_match_and_a_better_one_is_found() {
    let fake = Fake {
        shows: vec![("Signal Reels", 120), ("Ladle Brigade", 130), ("Quill Series", 142), ("Brambleway", 160)],
        search: vec![("Ladle Brigade", vec![130, 131]), ("Mirelle's Almanac - Tin Comet", vec![150, 151])],
        media: vec![
            // a folder of two-hour films whose name finds a three-minute short
            about(fields(media(120, Some(1), "FINISHED", None, "Thimble Moths", &[]), json!({ "format": "ONA", "duration": 3 })), "A short.", &[], 70, 2021, "S"),
            // a folder of two OVAs whose name finds a TV series
            about(fields(media(130, Some(12), "FINISHED", None, "Ladle Brigade Kitchen", &[]), json!({ "duration": 24 })), "A chef.", &[], 70, 2018, "S"),
            about(fields(media(131, Some(2), "FINISHED", None, "Ladle Brigade OVA", &[]), json!({ "format": "OVA", "duration": 25 })), "Two OVAs.", &[], 70, 2014, "S"),
            // a franchise folder whose name finds its second season
            media(140, Some(13), "FINISHED", None, "Firstquill", &[("SEQUEL", 141, "TV", Some(9))]),
            media(141, Some(9), "FINISHED", None, "Nextquill", &[("PREQUEL", 140, "TV", Some(13)), ("SEQUEL", 142, "TV", Some(20))]),
            media(142, Some(20), "FINISHED", None, "Quill Second Season", &[("PREQUEL", 141, "TV", Some(9))]),
            // a name with a bracketed other title, which AniList's search finds nothing for
            media(150, Some(30), "FINISHED", None, "Mirelle's Almanac", &[]),
            media(151, Some(11), "FINISHED", None, "Mirelle's Almanac: The Clockwork Gardener", &[]),
            // a prequel arc made after the series it comes before
            fields(media(160, Some(5), "FINISHED", None, "Brambleway", &[("PREQUEL", 161, "TV", Some(2))]), json!({ "seasonYear": 2005 })),
            fields(media(161, Some(2), "FINISHED", None, "Brambleway 3: Ashen Pass", &[("SEQUEL", 160, "TV", Some(5))]), json!({ "seasonYear": 2009 })),
        ],
        ..Default::default()
    };
    let t = setup("identity", fake);
    t.title(1, "Signal Reels", &eps_of(1, 1..=3, "Signal Reels"));
    t.title(2, "Ladle Brigade OVA", &[ep(0, 1.0, "Ladle Brigade OVA 1.mkv"), ep(0, 2.0, "Ladle Brigade OVA 2.mkv")]);
    let mut eps = eps_of(1, 1..=13, "Firstquill");
    eps.extend(eps_of(2, 1..=9, "Nextquill"));
    t.title(3, "Quill Series", &eps);
    t.title(4, "Mirelle's Almanac - Tin Comet (The Clockwork Gardener)", &eps_of(1, 1..=11, "Mirelle's Almanac"));
    t.title(5, "Brambleway", &eps_of(1, 1..=5, "Brambleway"));
    let conn = t.lib.db().conn().unwrap();
    conn.execute("UPDATE episodes SET duration_ms = 120 * 60000 WHERE title_id = 1", []).unwrap();
    conn.execute("UPDATE titles SET art_source = 'kitsu' WHERE id = 4", []).unwrap();
    drop(conn);
    t.run();
    let about_of = |id: i64| -> Option<i64> {
        t.lib.db().conn().unwrap().query_row("SELECT about_anilist_id FROM online_title_state WHERE title_id = ?1", [id], |r| r.get(0)).unwrap()
    };
    assert_eq!(about_of(1), None, "no synopsis is better than a short's for a folder of films");
    assert!(t.lib.get_title(1).unwrap().about.is_none());
    assert!(t.map(1, 1).reason.as_deref().unwrap().contains("doesn't fit the files"), "{:?}", t.map(1, 1).reason);
    assert_eq!(about_of(2), Some(131), "the OVAs' own entry");
    assert_eq!(about_of(3), Some(140), "back to the first season");
    assert_eq!((t.map(3, 1).anilist_id, t.map(3, 2).anilist_id), (Some(140), Some(141)));
    assert_eq!(about_of(4), Some(151), "found without the bracketed title");
    let c = t.map(5, 1).count.expect("a prequel made later is no earlier season");
    assert_eq!(c.anilist_id, 160);
}

#[test]
fn a_kitsu_list_with_rows_missing_takes_their_names_from_myanimelist_and_otherwise_tries_again() {
    let sparse = || vec![(1, "First Light".to_string()), (3, "Third Bell".to_string())];
    let fake = Fake {
        shows: vec![("Sparse Bells", 180), ("Sparse Hours", 190)],
        media: vec![media(180, Some(3), "FINISHED", None, "Sparse Bells", &[]), media(190, Some(3), "FINISHED", None, "Sparse Hours", &[])],
        // Kitsu counts three episodes but returns rows for 1 and 3 only
        kitsu: vec![(180, Some(3), sparse()), (190, Some(3), sparse())],
        mal: vec![(5180, named(&["First Light", "Second Tide", "Third Bell"])), (5190, named(&["First Light"]))],
        ..Default::default()
    };
    let t = setup("sparse_kitsu", fake);
    t.title(1, "Sparse Bells", &eps_of(1, 1..=3, "Sparse Bells"));
    t.title(2, "Sparse Hours", &eps_of(1, 1..=3, "Sparse Hours"));
    t.run();
    assert_eq!(t.at(1, 1, 1.0), "First Light");
    assert_eq!(t.at(1, 1, 2.0), "Second Tide", "the row Kitsu left out, named by MyAnimeList");
    assert_eq!(t.at(1, 1, 3.0), "Third Bell");
    let retry_at = |id: i64| -> Option<i64> {
        t.lib.db().conn().unwrap().query_row("SELECT retry_at FROM online_title_state WHERE title_id = ?1", [id], |r| r.get(0)).unwrap()
    };
    assert_eq!(retry_at(1), None, "every owned episode named: done");
    assert_eq!(t.at(2, 1, 2.0), crate::fallback_title(1, 2.0, None, None));
    assert!(retry_at(2).is_some(), "an owned episode still unnamed: looked at again later");
}

#[test]
fn a_better_fit_never_walks_back_to_an_entry_the_files_contradict() {
    let fake = Fake {
        shows: vec![("Tidewatch", 170)],
        search: vec![("Tidewatch", vec![170, 171])],
        media: vec![
            // the name's top hit: two 100-minute episodes, for a library of 24-minute ones
            fields(media(170, Some(2), "FINISHED", None, "Tidewatch", &[("SEQUEL", 171, "TV", Some(12))]), json!({ "duration": 100 })),
            // a season that fits season 1, and whose prequel is the entry above
            fields(media(171, Some(12), "FINISHED", None, "Tidewatch Returns", &[("PREQUEL", 170, "TV", Some(2))]), json!({ "duration": 24 })),
        ],
        ..Default::default()
    };
    let t = setup("no_walk_back", fake);
    let mut eps = eps_of(1, 1..=12, "Tidewatch");
    eps.extend(eps_of(2, 1..=12, "Tidewatch"));
    t.title(1, "Tidewatch", &eps);
    t.lib.db().conn().unwrap().execute("UPDATE episodes SET duration_ms = 24 * 60000 WHERE title_id = 1", []).unwrap();
    t.run();
    let about: Option<i64> =
        t.lib.db().conn().unwrap().query_row("SELECT about_anilist_id FROM online_title_state WHERE title_id = 1", [], |r| r.get(0)).unwrap();
    assert_ne!(about, Some(170), "the entry the files contradict never comes back as the match");
    assert_ne!(t.map(1, 1).anilist_id, Some(170));
}

#[test]
fn two_editions_of_joined_shorts_are_each_their_own_entry_not_shares_of_one() {
    let short = |m: (i64, String)| fields(m, json!({ "format": "TV_SHORT", "duration": 12 }));
    let fake = Fake {
        shows: vec![("Button Zeppelin", 210)],
        media: vec![
            short(media(210, Some(20), "FINISHED", None, "Button Zeppelin", &[("SEQUEL", 211, "TV_SHORT", Some(20))])),
            short(media(211, Some(20), "FINISHED", None, "Button Zeppelin Again", &[("PREQUEL", 210, "TV_SHORT", Some(20))])),
        ],
        kitsu: vec![(210, Some(20), numbered(1..=20, "Zeppelin")), (211, Some(20), numbered(1..=20, "Again"))],
        ..Default::default()
    };
    let t = setup("two_bundles", fake);
    // each season: the 20 twelve-minute shorts two to a file, 10 files of 24 minutes
    let mut eps = eps_of(1, 1..=10, "Button Zeppelin");
    eps.extend(eps_of(2, 1..=10, "Button Zeppelin Again"));
    t.title(1, "Button Zeppelin", &eps);
    t.lib.db().conn().unwrap().execute("UPDATE episodes SET duration_ms = 24 * 60000 WHERE title_id = 1", []).unwrap();
    t.run();
    let m = t.map(1, 2);
    assert_eq!(m.parts.iter().map(|p| p.anilist_id).collect::<Vec<_>>(), vec![211], "season 2 is the second entry");
    assert_eq!(t.at(1, 2, 2.0), "Again 3 / Again 4");
    // AniSkip asks for the episode the file really starts with, by either mapping
    let conn = t.lib.db().conn().unwrap();
    assert_eq!(crate::skip_times::mal_episode(&conn, 1, 2, 2, true), Some((5211, 3)));
    assert_eq!(crate::skip_times::mal_episode(&conn, 1, 2, 2, false), Some((5211, 3)));
    assert_eq!(crate::skip_times::mal_episode(&conn, 1, 1, 10, true), Some((5210, 19)));
}

#[test]
fn a_walk_back_from_a_later_season_stops_at_the_earliest_entry_that_fits_not_past_it() {
    let fake = Fake {
        shows: vec![("Moss Garden", 222)],
        media: vec![
            // a two-episode prologue, then two seasons of twelve; the name finds the last
            media(220, Some(2), "FINISHED", None, "Moss Garden: Seedling", &[("SEQUEL", 221, "TV", Some(12))]),
            media(221, Some(12), "FINISHED", None, "Moss Garden", &[("PREQUEL", 220, "TV", Some(2)), ("SEQUEL", 222, "TV", Some(12))]),
            media(222, Some(12), "FINISHED", None, "Moss Garden: Second Bloom", &[("PREQUEL", 221, "TV", Some(12))]),
        ],
        kitsu: vec![(221, Some(12), numbered(1..=12, "Moss")), (222, Some(12), numbered(1..=12, "Bloom"))],
        ..Default::default()
    };
    let t = setup("walk_back_middle", fake);
    let mut eps = eps_of(1, 1..=12, "Moss Garden");
    eps.extend(eps_of(2, 1..=12, "Moss Garden"));
    t.title(1, "Moss Garden", &eps);
    t.run();
    assert_eq!((t.map(1, 1).anilist_id, t.map(1, 2).anilist_id), (Some(221), Some(222)), "season 1 is the middle entry");
    assert_eq!(t.at(1, 1, 12.0), "Moss 12");
    assert_eq!(t.at(1, 2, 1.0), "Bloom 1");
}

#[test]
fn a_later_season_sharing_an_entry_gets_mal_names_for_rows_kitsu_left_out() {
    let fake = Fake {
        shows: vec![("Reed Lantern", 230)],
        media: vec![media(230, Some(10), "FINISHED", None, "Reed Lantern", &[])],
        // Kitsu counts ten but returns rows 1-6 only (all named)
        kitsu: vec![(230, Some(10), numbered(1..=6, "Reed"))],
        mal: vec![(5230, numbered(1..=10, "Lantern"))],
        ..Default::default()
    };
    let t = setup("shares_mal", fake);
    // one ten-episode entry as seasons of 3, 3 and 4, each numbered from 1
    let mut eps = eps_of(1, 1..=3, "Reed Lantern");
    eps.extend(eps_of(2, 1..=3, "Reed Lantern"));
    eps.extend(eps_of(3, 1..=4, "Reed Lantern"));
    t.title(1, "Reed Lantern", &eps);
    t.run();
    assert_eq!(t.at(1, 1, 3.0), "Reed 3", "Kitsu's own names stay");
    assert_eq!(t.at(1, 3, 1.0), "Lantern 7", "season 3's episodes past Kitsu's rows named by MyAnimeList");
    assert_eq!(t.at(1, 3, 4.0), "Lantern 10");
    let retry_at: Option<i64> =
        t.lib.db().conn().unwrap().query_row("SELECT retry_at FROM online_title_state WHERE title_id = 1", [], |r| r.get(0)).unwrap();
    assert_eq!(retry_at, None, "every owned episode named: no endless retry");
}

#[test]
fn a_season_missing_its_first_episode_counts_it_missing_when_the_entry_is_known_to_be_the_shows() {
    let fake = Fake {
        shows: vec![("Cinder Ridge", 240), ("Loose Thread", 240), ("Twin Ferns", 250), ("Twin Ferns Again", 250)],
        media: vec![
            media(240, Some(12), "FINISHED", None, "Cinder Ridge", &[]),
            media(250, Some(12), "FINISHED", None, "Twin Ferns", &[("SEQUEL", 251, "TV", Some(12))]),
            media(251, Some(12), "FINISHED", None, "Twin Ferns II", &[("PREQUEL", 250, "TV", Some(12))]),
        ],
        kitsu: vec![(240, Some(12), numbered(1..=12, "Ridge")), (250, Some(12), numbered(1..=12, "Fern")), (251, Some(12), numbered(1..=12, "Fern II"))],
        ..Default::default()
    };
    let t = setup("first_missing", fake);
    // a pinned show of 2-12 out of 12, and the same files under a name's match alone
    t.title(1, "Cinder Ridge", &eps_of(1, 2..=12, "Cinder Ridge"));
    t.title(2, "Loose Thread", &eps_of(1, 2..=12, "Loose Thread"));
    t.lib.db().conn().unwrap().execute("UPDATE titles SET anilist_pin = 240 WHERE id = 1", []).unwrap();
    // a second season of 2-12 after a whole first; a third title whose second season lacks two
    let mut eps = eps_of(1, 1..=12, "Twin Ferns");
    eps.extend(eps_of(2, 2..=12, "Twin Ferns"));
    t.title(3, "Twin Ferns", &eps);
    let mut eps = eps_of(1, 1..=12, "Twin Ferns");
    eps.extend(eps_of(2, 3..=12, "Twin Ferns"));
    t.title(4, "Twin Ferns Again", &eps);
    t.run();
    let c = t.map(1, 1).count.expect("the pinned season is counted");
    assert_eq!((c.anilist_id, c.official, c.owned, c.missing_numbers.clone()), (240, Some(12), 11, vec![1]));
    assert!(t.map(2, 1).count.is_none(), "a name's match alone isn't trusted with a season that starts late");
    let c = t.map(3, 2).count.expect("a season after one counted along the chain");
    assert_eq!((c.anilist_id, c.missing_numbers.clone()), (251, vec![1]));
    assert!(t.map(4, 2).count.is_none(), "two missing at the start could be another numbering");
}

/// Runs the episode-title job, for real, over chosen titles of a library copy:
/// `ANIMERUNE_LIVE_DB` (a copy's library.db) and `ANIMERUNE_LIVE_TITLES` (ids, comma-separated).
#[test]
#[ignore]
fn live_titles_on_a_copy() {
    let (Ok(path), Ok(ids)) = (std::env::var("ANIMERUNE_LIVE_DB"), std::env::var("ANIMERUNE_LIVE_TITLES")) else { return };
    let ids: Vec<i64> = ids.split(',').filter_map(|x| x.trim().parse().ok()).collect();
    let db = crate::db::Db::new(std::path::PathBuf::from(&path)).unwrap();
    let finder = ArtFinder::new(std::env::temp_dir().join("animerune-live-thumbs"));
    // the chosen titles are looked at again whether due or not
    for id in &ids {
        requeue_one(&db.conn().unwrap(), *id).unwrap();
    }
    let jobs: Vec<Job> = all_due(&db.conn().unwrap(), i64::MAX).unwrap().into_iter().filter(|j| ids.contains(&j.title_id)).collect();
    for job in &jobs {
        let r = run_one(&db, &finder, job);
        eprintln!("{} {}: {:?}", job.title_id, job.name, r.map_err(|e| e.map(|x| x.0)));
    }
}
