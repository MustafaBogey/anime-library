//! "Fix this show": the details page's way to correct what the library guessed from a folder.
//!
//! Torrent folders are named however their uploader liked, and a title's AniList match comes
//! from its folder name. That match drives episode titles, the synopsis, season counts and
//! AniSkip times, so a wrong one ("Kestrelmoor" found "Brindlemoor Post Office") spoils them all. Two
//! corrections live here:
//!
//! - **Pin the AniList match** (`titles.anilist_pin`): the pinned entry is the title's match,
//!   whatever its name searches to and wherever its poster came from (see
//!   [`crate::online_titles`]). Pinning takes that entry's cover and banner and puts the title at
//!   the front of the episode-title queue; undoing it goes back to matching by name.
//! - **Set a folder's season** (`folder_seasons`): a subfolder's files go to the season the user
//!   chose, over what the scanner detected (see `scanner.rs`), and the title is rescanned. Rows
//!   follow their files, so watch state stays with each episode.
//!
//! Searching and pinning ask AniList (seconds): call them off the UI thread, like every other
//! blocking call here.

use crate::artfinder::{searchable_name, ArtFinder, ArtFinderError};
use crate::events::CoreEvent;
use crate::types::{FolderSeason, MatchCandidate};
use crate::{Error, Library, Result};
use serde_json::Value;
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};

fn net(e: ArtFinderError) -> Error {
    Error::Network(format!("Couldn't reach AniList ({})", e.0))
}

/// How deep the folder list looks inside a title.
const MAX_FOLDER_DEPTH: usize = 6;
/// The most folders the list shows.
const MAX_FOLDERS: usize = 200;

impl Library {
    fn finder(&self) -> ArtFinder {
        ArtFinder::new(self.inner.thumbs_dir.clone())
    }

    /// A title's name, folder, path key and pin.
    fn fix_title_row(&self, title_id: i64) -> Result<(String, String, String, Option<i64>)> {
        self.db()
            .conn()?
            .query_row(
                "SELECT name, folder_path, path_key, anilist_pin FROM titles WHERE id = ?1",
                [title_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .map_err(|_| Error::NotFound("no such title".into()))
    }

    /// AniList entries for the panel's search: `query` as typed, else the title's folder name
    /// cleaned for searching. Up to ten, in AniList's order, each with a small local cover when
    /// it downloaded; the pinned one is marked. **Network I/O — seconds.**
    pub fn search_matches(&self, title_id: i64, query: Option<String>) -> Result<Vec<MatchCandidate>> {
        self.search_matches_with(&self.finder(), title_id, query)
    }

    pub(crate) fn search_matches_with(&self, finder: &ArtFinder, title_id: i64, query: Option<String>) -> Result<Vec<MatchCandidate>> {
        let (name, _, _, pin) = self.fix_title_row(title_id)?;
        let q = query.map(|q| q.trim().to_string()).filter(|q| !q.is_empty()).unwrap_or_else(|| searchable_name(&name));
        let mut found = finder.search_entries(&q).map_err(net)?;
        for m in found.iter_mut() {
            m.pinned = pin == Some(m.anilist_id);
        }
        with_previews(finder, &mut found);
        Ok(found)
    }

    /// The title's AniList match as the panel shows it: the pinned entry, else the one the
    /// episode-title job matched (`None` when there is neither). Its details come from AniList
    /// when it answers, else from what the job stored. **Network I/O — a second or two.**
    pub fn current_match(&self, title_id: i64) -> Result<Option<MatchCandidate>> {
        self.current_match_with(&self.finder(), title_id)
    }

    pub(crate) fn current_match_with(&self, finder: &ArtFinder, title_id: i64) -> Result<Option<MatchCandidate>> {
        let (_, _, _, pin) = self.fix_title_row(title_id)?;
        let conn = self.db().conn()?;
        let Some(id) = pin.or_else(|| crate::online_titles::recorded_match(&conn, title_id)) else { return Ok(None) };
        let stored = stored_entry(&conn, title_id, id);
        drop(conn);
        let mut m = match finder.entry(id) {
            Ok(Some(m)) => m,
            // AniList is down, or no longer has it: what the job recorded
            _ => stored,
        };
        m.pinned = pin == Some(id);
        with_previews(finder, std::slice::from_mut(&mut m));
        Ok(Some(m))
    }

    /// Pin a title's AniList match: that entry becomes its match for good (until
    /// [`unpin_match`](Self::unpin_match)), its cover and banner replace the title's, and the
    /// title's episode titles, counts, synopsis and season mapping are looked at again right
    /// away. Emits `ArtUpdated` and `TitleChanged`. Returns the pinned entry.
    /// **Network I/O — seconds.**
    pub fn pin_match(&self, title_id: i64, anilist_id: i64) -> Result<MatchCandidate> {
        self.pin_match_with(&self.finder(), title_id, anilist_id)
    }

    pub(crate) fn pin_match_with(&self, finder: &ArtFinder, title_id: i64, anilist_id: i64) -> Result<MatchCandidate> {
        self.fix_title_row(title_id)?;
        let Some(mut entry) = finder.entry(anilist_id).map_err(net)? else {
            return Err(Error::NotFound(format!("AniList has no entry {anilist_id}")));
        };
        let conn = self.db().conn()?;
        // the cover switcher's choice means nothing while pinned, and after an unpin a stale
        // index would point at some other search result: back to the plain search
        conn.execute("UPDATE titles SET anilist_pin = ?1, art_choice = 0 WHERE id = ?2", rusqlite::params![anilist_id, title_id])?;
        // the poster and banner follow the pinned entry (as the cover switcher's do)
        if let Some(rel) = entry.cover_url.as_deref().and_then(|u| finder.download(title_id, u)) {
            conn.execute("UPDATE titles SET art_path = ?1, art_source = 'anilist' WHERE id = ?2", rusqlite::params![rel, title_id])?;
        } else {
            // no cover came: the poster queue fetches the pinned entry's (see `backfill.rs`)
            conn.execute("UPDATE titles SET art_source = NULL WHERE id = ?1 AND art_source IN ('miss', 'dlfail')", [title_id])?;
        }
        match entry.banner_url.as_deref().map(|u| finder.save_banner(title_id, u)) {
            Some(crate::artfinder::BannerSave::Saved(b)) => {
                conn.execute("UPDATE titles SET banner_path = ?1, banner_source = 'anilist' WHERE id = ?2", rusqlite::params![b, title_id])?;
            }
            other => {
                // no banner for this entry, or its download failed: the old match's banner goes,
                // and a failed one goes back to the banner queue (which asks the pinned entry)
                crate::artfinder::remove_banners(&self.inner.thumbs_dir, title_id, None);
                let source = if other.is_none() { Some("none") } else { None };
                conn.execute(
                    "UPDATE titles SET banner_path = NULL, banner_source = ?1 WHERE id = ?2",
                    rusqlite::params![source, title_id],
                )?;
            }
        }
        crate::online_titles::requeue_one(&conn, title_id)?;
        drop(conn);
        self.kick_online();
        self.emit(CoreEvent::ArtUpdated { title_id });
        self.emit(CoreEvent::TitleChanged { title_id });
        entry.pinned = true;
        with_previews(finder, std::slice::from_mut(&mut entry));
        Ok(entry)
    }

    /// Undo a pin: the title is matched by its folder name again, looked at again right away.
    /// Its poster and banner stay until something replaces them. Emits `TitleChanged`.
    pub fn unpin_match(&self, title_id: i64) -> Result<()> {
        self.fix_title_row(title_id)?;
        let conn = self.db().conn()?;
        conn.execute("UPDATE titles SET anilist_pin = NULL WHERE id = ?1", [title_id])?;
        crate::online_titles::requeue_one(&conn, title_id)?;
        drop(conn);
        self.kick_online();
        self.emit(CoreEvent::TitleChanged { title_id });
        Ok(())
    }

    /// The art backfill runs the episode-title queue: wake it from a cooldown.
    fn kick_online(&self) {
        if let Some(a) = &self.inner.artback {
            a.kick();
        }
    }

    /// The title's subfolders that hold videos (directly), each with the season its files are
    /// in now, how many there are, and the season the user set, if any. Sorted by path.
    /// Blocking: walks the title's folder.
    pub fn folder_seasons(&self, title_id: i64) -> Result<Vec<FolderSeason>> {
        let (_, folder_path, path_key, _) = self.fix_title_row(title_id)?;
        let root = PathBuf::from(&folder_path);
        let mut found: BTreeMap<String, (String, usize)> = BTreeMap::new();
        if !crate::is_protected_path(&root) {
            walk_video_folders(&root, &root, 0, &mut found);
        }
        let conn = self.db().conn()?;
        let overrides = crate::scanner::folder_overrides(&conn, &path_key);
        // the season each folder's episodes are in (most of them)
        let mut seasons: HashMap<String, BTreeMap<i64, usize>> = HashMap::new();
        let mut stmt = conn.prepare("SELECT file_path, season FROM episodes WHERE title_id = ?1 AND season >= 0 AND missing = 0 AND COALESCE(kind, '') != 'oped'")?;
        let rows = stmt.query_map([title_id], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))?;
        for (file, season) in rows.flatten() {
            let Some(key) = Path::new(&file).parent().and_then(|p| relative_key(&root, p)) else { continue };
            *seasons.entry(key).or_default().entry(season).or_default() += 1;
        }
        Ok(found
            .into_iter()
            .map(|(folder, (display, files))| FolderSeason {
                season: seasons.get(&folder).and_then(|m| m.iter().max_by_key(|(s, n)| (**n, -**s)).map(|(s, _)| *s)),
                override_season: overrides.get(&folder).map(|s| *s as i64),
                folder,
                display,
                files,
            })
            .collect())
    }

    /// Set the season of one of the title's folders (`folder` as [`FolderSeason::folder`]
    /// gives it; 0 is specials), or with `None` let the scanner decide again. The title is
    /// rescanned by the full scan's rules right after (watch state follows the files).
    pub fn set_folder_season(&self, title_id: i64, folder: &str, season: Option<i64>) -> Result<()> {
        let (_, folder_path, path_key, _) = self.fix_title_row(title_id)?;
        let key = crate::parser::normalize_path(folder);
        if key.is_empty() || key.split('/').any(|s| s.is_empty() || s == "." || s == "..") {
            return Err(Error::Invalid(format!("not a folder inside the title: {folder}")));
        }
        // one of the folders the panel lists: `key` is lower-case, so joining it onto the title
        // folder misses a "Season 2" on a case-sensitive file system
        if season.is_some_and(|s| (0..=999).contains(&s)) && !self.folder_seasons(title_id)?.iter().any(|f| f.folder == key) {
            return Err(Error::NotFound(format!("no folder “{folder}” in the title")));
        }
        let conn = self.db().conn()?;
        match season {
            Some(s) if !(0..=999).contains(&s) => return Err(Error::Invalid(format!("no such season: {s}"))),
            Some(s) => {
                conn.execute(
                    "INSERT INTO folder_seasons(title_path_key, folder, season) VALUES(?1, ?2, ?3)
                     ON CONFLICT(title_path_key, folder) DO UPDATE SET season = excluded.season",
                    rusqlite::params![path_key, key, s],
                )?;
            }
            None => {
                conn.execute("DELETE FROM folder_seasons WHERE title_path_key = ?1 AND folder = ?2", rusqlite::params![path_key, key])?;
            }
        }
        drop(conn);
        self.inner.scanner.enqueue_title(Path::new(&folder_path));
        Ok(())
    }
}

/// Small local covers for a list of entries, fetched side by side (they come from AniList's
/// image CDN, not its API: no pacing).
fn with_previews(finder: &ArtFinder, list: &mut [MatchCandidate]) {
    std::thread::scope(|s| {
        for m in list.iter_mut() {
            let Some(url) = m.thumb_url.clone() else { continue };
            s.spawn(move || {
                m.thumb_path = finder.preview_cover(m.anilist_id, &url).map(|p| p.to_string_lossy().into_owned());
            });
        }
    });
}

/// What the episode-title job stored about an entry, as a candidate (no cover, no format).
fn stored_entry(conn: &rusqlite::Connection, title_id: i64, id: i64) -> MatchCandidate {
    let mut title: Option<String> = None;
    let mut episodes: Option<i64> = None;
    let decisions: Option<String> =
        conn.query_row("SELECT decisions FROM online_title_state WHERE title_id = ?1", [title_id], |r| r.get(0)).ok().flatten();
    if let Some(d) = decisions.and_then(|d| serde_json::from_str::<Value>(&d).ok()) {
        if d["anilist_id"].as_i64() == Some(id) {
            title = d["anilist_title"].as_str().map(str::to_string);
        }
    }
    if let Ok(mut stmt) = conn.prepare("SELECT parts, count_parts FROM online_season_map WHERE title_id = ?1") {
        if let Ok(rows) = stmt.query_map([title_id], |r| Ok((r.get::<_, Option<String>>(0)?, r.get::<_, Option<String>>(1)?))) {
            for (a, b) in rows.flatten() {
                for parts in [a, b].into_iter().flatten() {
                    let Ok(Value::Array(parts)) = serde_json::from_str::<Value>(&parts) else { continue };
                    for p in parts.iter().filter(|p| p["anilist_id"].as_i64() == Some(id)) {
                        title = title.or_else(|| p["title"].as_str().map(str::to_string));
                        episodes = episodes.or(p["episodes"].as_i64());
                    }
                }
            }
        }
    }
    let year: Option<i64> = conn.query_row("SELECT year FROM online_about WHERE anilist_id = ?1", [id], |r| r.get(0)).ok().flatten();
    MatchCandidate {
        anilist_id: id,
        title: title.filter(|t| !t.is_empty()).unwrap_or_else(|| format!("AniList {id}")),
        romaji: None,
        format: None,
        episodes,
        year,
        cover_url: None,
        banner_url: None,
        thumb_url: None,
        thumb_path: None,
        pinned: false,
    }
}

/// `dir`'s path inside `root`, lower-case and '/'-separated (`None` for `root` itself or a path
/// outside it).
fn relative_key(root: &Path, dir: &Path) -> Option<String> {
    let r = crate::parser::normalize_path(&root.to_string_lossy());
    let d = crate::parser::normalize_path(&dir.to_string_lossy());
    d.strip_prefix(&format!("{r}/")).map(str::to_string).filter(|k| !k.is_empty())
}

/// Every folder under `dir` with video files in it: key → (display path, file count).
fn walk_video_folders(root: &Path, dir: &Path, depth: usize, out: &mut BTreeMap<String, (String, usize)>) {
    if depth > MAX_FOLDER_DEPTH || out.len() >= MAX_FOLDERS || crate::is_protected_path(dir) {
        return;
    }
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    let mut videos = 0usize;
    let mut subdirs = Vec::new();
    for e in rd.flatten() {
        match e.file_type() {
            Ok(t) if t.is_dir() => subdirs.push(e.path()),
            Ok(t) if t.is_file() && crate::parser::is_video_extension(&e.file_name().to_string_lossy()) => videos += 1,
            _ => {}
        }
    }
    if videos > 0 {
        if let (Some(key), Ok(rel)) = (relative_key(root, dir), dir.strip_prefix(root)) {
            let display = rel.components().map(|c| c.as_os_str().to_string_lossy().into_owned()).collect::<Vec<_>>().join(" / ");
            out.insert(key, (display, videos));
        }
    }
    subdirs.sort();
    for d in subdirs {
        walk_video_folders(root, &d, depth + 1, out);
    }
}

#[cfg(test)]
mod tests {
    //! The pin through the library (a local mock of AniList), and the folder list.

    use crate::{Library, OpenOptions};

    fn temp(tag: &str) -> std::path::PathBuf {
        let root = std::env::temp_dir().join(format!("anime_core_fix_{tag}_{}_{}", std::process::id(), crate::scanner::monotonic().to_bits()));
        std::fs::create_dir_all(&root).unwrap();
        root
    }

    #[test]
    fn folder_seasons_lists_video_folders_with_their_season_and_override() {
        let root = temp("folders");
        let show = root.join("Show");
        for f in ["Season 1/Show - 01.mkv", "Season 1/Show - 02.mkv", "Extras/Show - SP01.mkv", "Notes/readme.txt"] {
            let p = show.join(f);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(&p, b"fixture").unwrap();
        }
        let lib = Library::open_with(root.join("data"), OpenOptions { background_workers: false }).unwrap();
        let conn = lib.db().conn().unwrap();
        let key = crate::parser::normalize_path(&show.to_string_lossy());
        conn.execute("INSERT INTO titles(id, name, folder_path, path_key) VALUES(1, 'Show', ?1, ?2)", rusqlite::params![show.to_string_lossy(), key])
            .unwrap();
        for (n, f) in ["Season 1/Show - 01.mkv", "Season 1/Show - 02.mkv"].iter().enumerate() {
            let p = show.join(f).to_string_lossy().into_owned();
            conn.execute(
                "INSERT INTO episodes(title_id, season, episode_number, file_path, path_key) VALUES(1, 1, ?1, ?2, ?3)",
                rusqlite::params![n as i64 + 1, p, crate::parser::normalize_path(&p)],
            )
            .unwrap();
        }
        conn.execute("INSERT INTO folder_seasons(title_path_key, folder, season) VALUES(?1, 'extras', 0)", [&key]).unwrap();
        let list = lib.folder_seasons(1).unwrap();
        let got: Vec<(&str, Option<i64>, usize, Option<i64>)> =
            list.iter().map(|f| (f.folder.as_str(), f.season, f.files, f.override_season)).collect();
        assert_eq!(got, vec![("extras", None, 1, Some(0)), ("season 1", Some(1), 2, None)]);
        assert_eq!(list[1].display, "Season 1");
        // a path that leaves the title is refused
        assert!(lib.set_folder_season(1, "../Other", Some(2)).is_err());
        assert!(lib.set_folder_season(1, "Missing", Some(2)).is_err());
        lib.set_folder_season(1, "Season 1", Some(3)).unwrap();
        lib.set_folder_season(1, "Extras", None).unwrap();
        let list = lib.folder_seasons(1).unwrap();
        assert_eq!(list.iter().map(|f| f.override_season).collect::<Vec<_>>(), vec![None, Some(3)]);
        drop(conn);
        drop(lib);
        let _ = std::fs::remove_dir_all(root);
    }
}
