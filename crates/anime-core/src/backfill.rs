//! Art backfill worker — port of `art_backfill.py`: walks titles lacking
//! AniList art, circuit-breaker cooldown on repeated transport errors,
//! clean misses recorded as 'miss'.
//!
//! anime-core: a title whose cover download fails [`DOWNLOAD_FAIL_LIMIT`]
//! times is recorded as `art_source = 'dlfail'` so it no longer blocks the
//! queue; `Library::art_backfill(true)` retries both 'miss' and 'dlfail'.
//!
//! anime-core: banners (wide key art for the app's hero). A newly matched
//! poster brings its banner from the same AniList answer. Titles matched
//! before banners existed go through a second, lower-priority queue once the
//! poster queue is empty: one AniList call per title, with the same pacing,
//! circuit breaker and `art_fetch_enabled` switch. `banner_source` records
//! the outcome: 'anilist' / 'kitsu' (a file), 'none' (the match has no
//! banner), 'miss' (no match), 'dlfail' (the download kept failing).
//!
//! Both queues ask AniList strictly ([`ArtFinder::resolve_strict`]): when AniList
//! is rate-limited or down the error goes to the circuit breaker and nothing is
//! recorded, so no title is marked 'miss' or given Kitsu's art for an outage. A
//! title whose poster is AniList's takes its banner from AniList only. Recording
//! no banner ('none', 'miss', 'dlfail') removes the banner file too.
#![allow(dead_code)]

use crate::artfinder::{ArtFinder, ArtFinderError, ArtHit, BannerSave};
use crate::db::SharedDb;
use crate::online_titles::MetaSource;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Receiver;
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// Download failures after which a title is set aside as 'dlfail'.
pub const DOWNLOAD_FAIL_LIMIT: u32 = 3;

/// What the worker needs from the art finder (a seam for tests).
trait ArtSource {
    fn resolve(&self, name: &str) -> Result<Option<ArtHit>, ArtFinderError>;
    fn download(&self, title_id: i64, url: &str) -> Option<String>;
    fn banner_for(&self, name: &str, choice: i64, anilist_only: bool) -> Result<Option<ArtHit>, ArtFinderError>;
    fn download_banner(&self, title_id: i64, url: &str) -> BannerSave;
    /// One AniList entry's art by id: a pinned match ("Fix this show") takes its poster and
    /// banner from its own entry, never from a name search. Errors pass through.
    fn entry_art(&self, _id: i64) -> Result<Option<ArtHit>, ArtFinderError> {
        Ok(None)
    }
    /// What the episode-title queue asks (none: that queue doesn't run).
    fn meta(&self) -> Option<&dyn MetaSource> {
        None
    }
}

impl ArtSource for ArtFinder {
    fn meta(&self) -> Option<&dyn MetaSource> {
        Some(self)
    }
    fn resolve(&self, name: &str) -> Result<Option<ArtHit>, ArtFinderError> {
        ArtFinder::resolve_strict(self, name)
    }
    fn download(&self, title_id: i64, url: &str) -> Option<String> {
        ArtFinder::download(self, title_id, url)
    }
    fn banner_for(&self, name: &str, choice: i64, anilist_only: bool) -> Result<Option<ArtHit>, ArtFinderError> {
        ArtFinder::banner_for(self, name, choice, anilist_only)
    }
    fn download_banner(&self, title_id: i64, url: &str) -> BannerSave {
        ArtFinder::save_banner(self, title_id, url)
    }
    fn entry_art(&self, id: i64) -> Result<Option<ArtHit>, ArtFinderError> {
        Ok(self.entry(id)?.map(hit_of_entry))
    }
}

/// A pinned entry's art as a hit (no cover URL: an empty one, which no download accepts).
pub(crate) fn hit_of_entry(m: crate::types::MatchCandidate) -> ArtHit {
    ArtHit {
        anilist_id: Some(m.anilist_id),
        provider: None,
        title: m.title,
        cover_url: m.cover_url.unwrap_or_default(),
        format: m.format,
        banner_url: m.banner_url,
    }
}

/// The setting that records the one-time banner repair (see [`ArtBackfill::repair_banners`]).
const BANNER_REPAIR_KEY: &str = "banner_repair_v1";

/// Where a hit came from, as `art_source` / `banner_source` record it.
fn source_of(hit: &ArtHit) -> &'static str {
    if hit.provider.as_deref() == Some("kitsu") { "kitsu" } else { "anilist" }
}

pub struct ArtBackfill {
    pub db: SharedDb,
    pub finder: ArtFinder,
    stop: Arc<AtomicBool>,
    pub status: parking_lot::Mutex<BackfillStatus>,
    consecutive_errors: parking_lot::Mutex<u32>,
    cooldown_until: parking_lot::Mutex<Option<Instant>>,
    wake_rx: parking_lot::Mutex<Option<Receiver<()>>>,
    pub last_error: Option<String>,
    /// anime-core: art-updated notifications
    events: crate::events::EventBus,
    /// anime-core: per-title cover download failures (this process)
    download_failures: parking_lot::Mutex<HashMap<i64, u32>>,
    /// anime-core: per-title banner download failures (this process)
    banner_failures: parking_lot::Mutex<HashMap<i64, u32>>,
    /// anime-core: per-title episode-title network failures (this process)
    title_failures: parking_lot::Mutex<HashMap<i64, u32>>,
    /// anime-core: per-entry filler / recap network failures, and the entries set aside after
    /// too many (this process)
    kinds_failures: parking_lot::Mutex<HashMap<i64, u32>>,
    kinds_skip: parking_lot::Mutex<std::collections::HashSet<i64>>,
    thread: parking_lot::Mutex<Option<JoinHandle<()>>>,
}

#[derive(Clone, serde::Serialize)]
pub struct BackfillStatus {
    pub running: bool,
    pub matched: i64,
    pub missed: i64,
    pub pending: i64,
    pub current: Option<String>,
    pub errors: i64,
    /// anime-core: titles whose banner hasn't been looked up yet.
    pub banner_pending: i64,
    /// anime-core: titles due for an episode-title / season-mapping look.
    pub titles_pending: i64,
    /// anime-core: MyAnimeList entries due for a filler / recap look.
    pub kinds_pending: i64,
}

pub fn start(
    db: SharedDb,
    thumbs_dir: std::path::PathBuf,
    events: crate::events::EventBus,
) -> (Arc<ArtBackfill>, std::sync::mpsc::Sender<()>) {
    let (tx, rx) = std::sync::mpsc::channel::<()>();
    let worker = Arc::new(ArtBackfill::idle(db, thumbs_dir, events, Some(rx)));
    let w = worker.clone();
    let handle = std::thread::Builder::new()
        .name("art-backfill".into())
        .spawn(move || w.run())
        .expect("art backfill thread");
    *worker.thread.lock() = Some(handle);
    (worker, tx)
}

impl ArtBackfill {
    fn idle(
        db: SharedDb,
        thumbs_dir: std::path::PathBuf,
        events: crate::events::EventBus,
        wake_rx: Option<Receiver<()>>,
    ) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        ArtBackfill {
            db,
            finder: ArtFinder::new(thumbs_dir).with_cancel(stop.clone()),
            stop,
            status: parking_lot::Mutex::new(BackfillStatus {
                running: false,
                matched: 0,
                missed: 0,
                pending: 0,
                current: None,
                errors: 0,
                banner_pending: 0,
                titles_pending: 0,
                kinds_pending: 0,
            }),
            consecutive_errors: parking_lot::Mutex::new(0),
            cooldown_until: parking_lot::Mutex::new(None),
            wake_rx: parking_lot::Mutex::new(wake_rx),
            last_error: None,
            events,
            download_failures: parking_lot::Mutex::new(HashMap::new()),
            banner_failures: parking_lot::Mutex::new(HashMap::new()),
            title_failures: parking_lot::Mutex::new(HashMap::new()),
            kinds_failures: parking_lot::Mutex::new(HashMap::new()),
            kinds_skip: parking_lot::Mutex::new(std::collections::HashSet::new()),
            thread: parking_lot::Mutex::new(None),
        }
    }

    /// Signal the worker to stop; waits are abandoned, an in-flight HTTP
    /// request finishes (12 s timeout at most).
    pub fn stop(&self) {
        self.stop.store(true, Ordering::SeqCst);
    }

    /// Take the worker thread's handle (for joining after [`Self::stop`]).
    pub(crate) fn take_thread(&self) -> Option<JoinHandle<()>> {
        self.thread.lock().take()
    }

    fn nap(&self, d: Duration) {
        let end = Instant::now() + d;
        while !self.stop.load(Ordering::SeqCst) && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    pub fn kick(&self) {
        // the worker polls every 5s anyway; kick just clears the cooldown
        *self.cooldown_until.lock() = None;
    }

    /// One-time repair of banners recorded while AniList errors were taken for answers: a title
    /// whose poster is AniList's but whose banner came from Kitsu, or was marked 'miss', goes
    /// back to the banner queue. Returns how many were re-queued.
    pub(crate) fn repair_banners(&self) -> Result<usize, String> {
        if self.db.get_setting_bool(BANNER_REPAIR_KEY, false) {
            return Ok(0);
        }
        let conn = self.db.conn()?;
        let n = conn
            .execute(
                "UPDATE titles SET banner_source = NULL
                 WHERE art_source = 'anilist' AND banner_source IN ('kitsu', 'miss')",
                [],
            )
            .map_err(|e| e.to_string())?;
        self.db
            .set_setting_json(BANNER_REPAIR_KEY, &serde_json::Value::Bool(true))
            .map_err(|e| e.to_string())?;
        Ok(n)
    }

    /// Forget a title's banner: no file, no path, and `source` recorded ('none', 'miss',
    /// 'dlfail', or NULL to queue it again).
    fn clear_banner(&self, conn: &rusqlite::Connection, id: i64, source: Option<&str>) -> Result<(), String> {
        crate::artfinder::remove_banners(&self.finder.cache_dir, id, None);
        conn.execute(
            "UPDATE titles SET banner_path = NULL, banner_source = ?1 WHERE id = ?2",
            rusqlite::params![source, id],
        )
        .map(|_| ())
        .map_err(|e| e.to_string())
    }

    fn run(&self) {
        crate::artfinder::sweep_temp_files(&self.finder.cache_dir);
        let _ = self.repair_banners();
        if let Ok(conn) = self.db.conn() {
            crate::online_titles::sweep(&conn);
        }
        loop {
            if self.stop.load(Ordering::SeqCst) {
                break;
            }
            match self.tick() {
                Ok(true) => continue,
                Ok(false) => self.nap(Duration::from_secs(5)),
                Err(e) => {
                    // never die
                    let _ = e;
                    self.nap(Duration::from_secs(2));
                }
            }
        }
    }

    fn tick(&self) -> Result<bool, String> {
        self.tick_with(&self.finder)
    }

    fn tick_with(&self, finder: &dyn ArtSource) -> Result<bool, String> {
        if self.stop.load(Ordering::SeqCst) {
            return Ok(false);
        }
        if !self.db.get_setting_bool("art_fetch_enabled", true) {
            self.status.lock().running = false;
            self.status.lock().current = None;
            return Ok(false);
        }
        if let Some(until) = *self.cooldown_until.lock() {
            if Instant::now() < until {
                self.status.lock().running = false;
                self.status.lock().current =
                    Some(format!("cooldown {}s", (until - Instant::now()).as_secs()));
                return Ok(false);
            }
        }
        let conn = self.db.conn()?;
        let row: Option<(i64, String, Option<i64>)> = conn
            .query_row(
                "SELECT id, name, coalesce(anilist_pin, anilist_auto) FROM titles WHERE art_source IS NULL OR art_source = ''
                 ORDER BY id LIMIT 1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .ok();
        let pending: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM titles WHERE art_source IS NULL OR art_source = ''",
                [],
                |r| r.get(0),
            )
            .unwrap_or(0);
        {
            let mut st = self.status.lock();
            st.pending = pending;
            st.running = row.is_some();
            st.current = row.as_ref().map(|(_, n, _)| n.clone());
        }
        let Some((id, name, pin)) = row else {
            return self.banner_tick(finder);
        };
        // a pinned match brings its own entry's art
        let looked = match pin {
            Some(p) => finder.entry_art(p),
            None => finder.resolve(&name),
        };
        // anime-core: a hit whose download fails counts as a transport
        // error (circuit breaker) instead of re-querying the same title
        // back-to-back forever
        let resolved = match looked {
            Ok(Some(hit)) => match finder.download(id, &hit.cover_url) {
                Some(rel) => Ok(Some((hit, rel))),
                None => {
                    // one title whose cover keeps failing must not block the
                    // queue forever: set it aside after DOWNLOAD_FAIL_LIMIT
                    let n = {
                        let mut f = self.download_failures.lock();
                        let n = f.entry(id).or_insert(0);
                        *n += 1;
                        *n
                    };
                    if n >= DOWNLOAD_FAIL_LIMIT {
                        self.download_failures.lock().remove(&id);
                        let conn = self.db.conn()?;
                        conn.execute(
                            "UPDATE titles SET art_source = 'dlfail' WHERE id = ?1",
                            [id],
                        )
                        .map_err(|e| e.to_string())?;
                    }
                    Err(ArtFinderError("cover download failed".into()))
                }
            },
            Ok(None) => Ok(None),
            Err(e) => Err(e),
        };
        match resolved {
            Err(ArtFinderError(e)) => {
                *self.consecutive_errors.lock() += 1;
                let mut st = self.status.lock();
                st.errors += 1;
                if *self.consecutive_errors.lock() >= 3 {
                    *self.cooldown_until.lock() = Some(Instant::now() + Duration::from_secs(120));
                    *self.consecutive_errors.lock() = 0;
                }
                let _ = e;
                Ok(true)
            }
            Ok(Some((hit, rel))) => {
                *self.consecutive_errors.lock() = 0;
                self.download_failures.lock().remove(&id);
                let source = source_of(&hit);
                let conn = self.db.conn()?;
                conn.execute(
                    "UPDATE titles SET art_path = ?1, art_source = ?2 WHERE id = ?3",
                    rusqlite::params![rel, source, id],
                )
                .map_err(|e| e.to_string())?;
                // the banner rides on the same answer; a failed download is
                // left for the banner queue to retry (an older match's banner
                // never stays up beside the new poster)
                match hit.banner_url.as_deref() {
                    Some(url) => match finder.download_banner(id, url) {
                        BannerSave::Saved(b) => {
                            conn.execute(
                                "UPDATE titles SET banner_path = ?1, banner_source = ?2 WHERE id = ?3",
                                rusqlite::params![b, source, id],
                            )
                            .map_err(|e| e.to_string())?;
                        }
                        BannerSave::Failed | BannerSave::Busy => self.clear_banner(&conn, id, None)?,
                    },
                    None => self.clear_banner(&conn, id, Some("none"))?,
                }
                self.status.lock().matched += 1;
                self.events
                    .emit(crate::events::CoreEvent::ArtUpdated { title_id: id });
                Ok(true)
            }
            Ok(None) => {
                *self.consecutive_errors.lock() = 0;
                let conn = self.db.conn()?;
                conn.execute(
                    "UPDATE titles SET art_source = 'miss', banner_source = 'miss' WHERE id = ?1",
                    [id],
                )
                .map_err(|e| e.to_string())?;
                self.status.lock().missed += 1;
                Ok(true)
            }
        }
    }

    /// One step of the banner queue (titles matched before banners existed).
    /// `Ok(true)` when it did something, `Ok(false)` when there is nothing left.
    fn banner_tick(&self, finder: &dyn ArtSource) -> Result<bool, String> {
        let conn = self.db.conn()?;
        let pending_sql = "FROM titles WHERE (banner_source IS NULL OR banner_source = '')
                           AND art_source IS NOT NULL AND art_source != ''";
        let row: Option<(i64, String, i64, String, Option<i64>)> = conn
            .query_row(
                // what the user watches lately first: the Home hero's banner arrives in seconds
                &format!(
                    "SELECT id, name, art_choice, art_source, coalesce(anilist_pin, anilist_auto) {pending_sql}
                     ORDER BY (SELECT MAX(last_played_at) FROM episodes WHERE title_id = titles.id) DESC NULLS LAST, id
                     LIMIT 1"
                ),
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )
            .ok();
        let pending: i64 = conn
            .query_row(&format!("SELECT COUNT(*) {pending_sql}"), [], |r| r.get(0))
            .unwrap_or(0);
        {
            let mut st = self.status.lock();
            st.banner_pending = pending;
            st.running = row.is_some();
            st.current = row.as_ref().map(|(_, n, _, _, _)| format!("banner: {n}"));
        }
        let Some((id, name, choice, art_source, pin)) = row else {
            return match finder.meta() {
                Some(meta) => self.titles_tick(meta),
                None => Ok(false),
            };
        };
        let set = |path: &str, source: &str| -> Result<(), String> {
            conn.execute(
                "UPDATE titles SET banner_path = ?1, banner_source = ?2 WHERE id = ?3",
                rusqlite::params![path, source, id],
            )
            .map(|_| ())
            .map_err(|e| e.to_string())
        };
        let clear = |source: &str| -> Result<(), String> {
            self.clear_banner(&conn, id, Some(source))?;
            self.events.emit(crate::events::CoreEvent::ArtUpdated { title_id: id });
            Ok(())
        };
        if art_source == "miss" && pin.is_none() {
            // neither AniList nor Kitsu knew the name: no request to make
            clear("miss")?;
            return Ok(true);
        }
        // a pinned match takes its banner from its own entry; a poster from AniList takes its
        // banner from AniList only
        let looked = match pin {
            Some(p) => finder.entry_art(p),
            None => finder.banner_for(&name, choice, art_source == "anilist"),
        };
        match looked {
            Ok(Some(hit)) => {
                *self.consecutive_errors.lock() = 0;
                let Some(url) = hit.banner_url.clone() else {
                    clear("none")?;
                    return Ok(true);
                };
                match finder.download_banner(id, &url) {
                    BannerSave::Saved(rel) => {
                        self.banner_failures.lock().remove(&id);
                        set(&rel, source_of(&hit))?;
                        self.events.emit(crate::events::CoreEvent::ArtUpdated { title_id: id });
                        Ok(true)
                    }
                    // the image came, the old file is held open: not the URL's fault, try later
                    BannerSave::Busy => {
                        self.note_transport_error();
                        Ok(true)
                    }
                    BannerSave::Failed => {
                        let n = {
                            let mut f = self.banner_failures.lock();
                            let n = f.entry(id).or_insert(0);
                            *n += 1;
                            *n
                        };
                        if n >= DOWNLOAD_FAIL_LIMIT {
                            self.banner_failures.lock().remove(&id);
                            clear("dlfail")?;
                        }
                        self.note_transport_error();
                        Ok(true)
                    }
                }
            }
            Ok(None) => {
                *self.consecutive_errors.lock() = 0;
                clear("miss")?;
                Ok(true)
            }
            Err(_) => {
                self.note_transport_error();
                Ok(true)
            }
        }
    }

    /// One step of the episode-title queue (after posters and banners): one title's season
    /// mappings and episode titles (see `online_titles.rs`). Same pacing, circuit breaker and
    /// `art_fetch_enabled` switch, plus its own `episode_titles_enabled`.
    fn titles_tick(&self, meta: &dyn MetaSource) -> Result<bool, String> {
        if !self.db.get_setting_bool(crate::online_titles::SETTING_KEY, true) {
            self.status.lock().titles_pending = 0;
            return Ok(false);
        }
        let conn = self.db.conn()?;
        let (job, due) = crate::online_titles::next_due(&conn, crate::online_titles::now_unix())?;
        drop(conn);
        {
            let mut st = self.status.lock();
            st.titles_pending = due;
            st.running = job.is_some();
            st.current = job.as_ref().map(|j| format!("episode titles: {}", j.name));
        }
        let Some(job) = job else { return self.kinds_tick(meta) };
        match crate::online_titles::run_one(&self.db, meta, &job) {
            Ok(_) => {
                *self.consecutive_errors.lock() = 0;
                self.title_failures.lock().remove(&job.title_id);
                self.events.emit(crate::events::CoreEvent::TitleChanged { title_id: job.title_id });
                self.events.emit(crate::events::CoreEvent::ContinueChanged);
                Ok(true)
            }
            Err(Ok(net)) => {
                // one title that keeps failing must not hold up the queue
                let n = {
                    let mut f = self.title_failures.lock();
                    let n = f.entry(job.title_id).or_insert(0);
                    *n += 1;
                    *n
                };
                if n >= crate::online_titles::FAIL_LIMIT {
                    self.title_failures.lock().remove(&job.title_id);
                    crate::online_titles::set_aside(&self.db, &job, &net.0)?;
                }
                self.note_transport_error();
                Ok(true)
            }
            Err(Err(db)) => Err(db),
        }
    }

    /// One step of the filler / recap queue (after the episode titles): one MyAnimeList entry's
    /// markers (see `episode_kinds.rs`). Same switches, pacing and circuit breaker; an entry
    /// that keeps failing is left alone until the next launch.
    fn kinds_tick(&self, meta: &dyn MetaSource) -> Result<bool, String> {
        let conn = self.db.conn()?;
        let skip = self.kinds_skip.lock().clone();
        let (want, due) = crate::episode_kinds::next_due(&conn, crate::online_titles::now_unix(), &skip)?;
        drop(conn);
        {
            let mut st = self.status.lock();
            st.kinds_pending = due;
            st.running = want.is_some();
            st.current = want.as_ref().map(|w| format!("filler / recap: MAL {}", w.mal_id));
        }
        let Some(want) = want else { return Ok(false) };
        match crate::episode_kinds::fetch_one(&self.db, meta, &want) {
            Ok(changed) => {
                *self.consecutive_errors.lock() = 0;
                self.kinds_failures.lock().remove(&want.mal_id);
                if changed {
                    for &title_id in &want.titles {
                        self.events.emit(crate::events::CoreEvent::TitleChanged { title_id });
                    }
                }
                Ok(true)
            }
            Err(Ok(_net)) => {
                let n = {
                    let mut f = self.kinds_failures.lock();
                    let n = f.entry(want.mal_id).or_insert(0);
                    *n += 1;
                    *n
                };
                if n >= crate::online_titles::FAIL_LIMIT {
                    self.kinds_failures.lock().remove(&want.mal_id);
                    self.kinds_skip.lock().insert(want.mal_id);
                }
                self.note_transport_error();
                Ok(true)
            }
            Err(Err(db)) => Err(db),
        }
    }

    /// The circuit breaker: three transport errors in a row cool the queue
    /// down for two minutes.
    fn note_transport_error(&self) {
        *self.consecutive_errors.lock() += 1;
        self.status.lock().errors += 1;
        if *self.consecutive_errors.lock() >= 3 {
            *self.cooldown_until.lock() = Some(Instant::now() + Duration::from_secs(120));
            *self.consecutive_errors.lock() = 0;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::Db;

    struct Fake;
    impl ArtSource for Fake {
        fn resolve(&self, name: &str) -> Result<Option<ArtHit>, ArtFinderError> {
            Ok(Some(ArtHit {
                anilist_id: Some(1),
                provider: None,
                title: name.into(),
                cover_url: format!("https://example.invalid/{}.jpg", name),
                format: None,
                banner_url: Some(format!("https://example.invalid/{}-banner.jpg", name)),
            }))
        }
        fn download(&self, title_id: i64, _url: &str) -> Option<String> {
            // title 1's cover always fails; the others succeed
            (title_id != 1).then(|| format!("title/{}_poster.jpg", title_id))
        }
        fn banner_for(&self, name: &str, _choice: i64, anilist_only: bool) -> Result<Option<ArtHit>, ArtFinderError> {
            match name {
                "Down" => Err(ArtFinderError("timeout".into())),
                // AniList has no match; Kitsu would have had one
                "KitsuOnly" if anilist_only => Ok(None),
                "KitsuOnly" => self.resolve(name).map(|h| h.map(|h| ArtHit { provider: Some("kitsu".into()), ..h })),
                "Unknown" => Ok(None),
                _ => self.resolve(name).map(|h| {
                    h.map(|mut h| {
                        if name == "Plain" {
                            h.banner_url = None;
                        }
                        h
                    })
                }),
            }
        }
        fn entry_art(&self, id: i64) -> Result<Option<ArtHit>, ArtFinderError> {
            Ok(Some(ArtHit {
                anilist_id: Some(id),
                provider: None,
                title: format!("Pinned {id}"),
                cover_url: format!("https://example.invalid/pin-{id}.jpg"),
                format: None,
                banner_url: Some(format!("https://example.invalid/pin-{id}-banner.jpg")),
            }))
        }
        fn download_banner(&self, title_id: i64, url: &str) -> BannerSave {
            if url.contains("/pin-") {
                return BannerSave::Saved(format!("banner/{title_id}-pinned.jpg"));
            }
            // title 13's banner always fails; title 16's file is held open
            match title_id {
                13 => BannerSave::Failed,
                16 => BannerSave::Busy,
                _ => BannerSave::Saved(format!("banner/{}.jpg", title_id)),
            }
        }
    }

    #[test]
    fn a_title_whose_download_keeps_failing_is_set_aside() {
        let root = std::env::temp_dir().join(format!(
            "anime_core_backfill_{}_{}",
            std::process::id(),
            crate::scanner::monotonic().to_bits()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let db: SharedDb = Arc::new(Db::new(root.join("t.db")).unwrap());
        db.conn()
            .unwrap()
            .execute_batch(
                "INSERT INTO titles(id, name, folder_path, path_key) VALUES(1,'Bad','x:/a','x:/a');
                 INSERT INTO titles(id, name, folder_path, path_key) VALUES(2,'Good','x:/b','x:/b');",
            )
            .unwrap();
        let w = ArtBackfill::idle(db.clone(), root.join("thumbs"), crate::events::EventBus::new(), None);
        for _ in 0..10 {
            // skip the circuit-breaker cooldown between attempts
            *w.cooldown_until.lock() = None;
            if !w.tick_with(&Fake).unwrap() {
                break;
            }
        }
        let src = |id: i64| -> Option<String> {
            db.conn()
                .unwrap()
                .query_row("SELECT art_source FROM titles WHERE id = ?1", [id], |r| r.get(0))
                .unwrap()
        };
        assert_eq!(src(1).as_deref(), Some("dlfail"));
        assert_eq!(src(2).as_deref(), Some("anilist"), "the queue moved on");
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn banners_come_with_new_posters_and_backfill_old_ones() {
        let root = std::env::temp_dir().join(format!(
            "anime_core_banner_q_{}_{}",
            std::process::id(),
            crate::scanner::monotonic().to_bits()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let db: SharedDb = Arc::new(Db::new(root.join("t.db")).unwrap());
        db.conn()
            .unwrap()
            .execute_batch(
                // 10: new title (poster + banner in one go); 11-15: matched before banners
                "INSERT INTO titles(id, name, folder_path, path_key) VALUES(10,'Fresh','x:/a','x:/a');
                 INSERT INTO titles(id, name, folder_path, path_key, art_source) VALUES(11,'Old','x:/b','x:/b','anilist');
                 INSERT INTO titles(id, name, folder_path, path_key, art_source) VALUES(12,'Plain','x:/c','x:/c','anilist');
                 INSERT INTO titles(id, name, folder_path, path_key, art_source) VALUES(13,'Broken','x:/d','x:/d','anilist');
                 INSERT INTO titles(id, name, folder_path, path_key, art_source) VALUES(14,'Nobody','x:/e','x:/e','miss');
                 INSERT INTO titles(id, name, folder_path, path_key, art_source) VALUES(15,'Unknown','x:/f','x:/f','kitsu');",
            )
            .unwrap();
        let w = ArtBackfill::idle(db.clone(), root.join("thumbs"), crate::events::EventBus::new(), None);
        for _ in 0..20 {
            *w.cooldown_until.lock() = None;
            if !w.tick_with(&Fake).unwrap() {
                break;
            }
        }
        let banner = |id: i64| -> (Option<String>, Option<String>) {
            db.conn()
                .unwrap()
                .query_row("SELECT banner_path, banner_source FROM titles WHERE id = ?1", [id], |r| Ok((r.get(0)?, r.get(1)?)))
                .unwrap()
        };
        assert_eq!(banner(10), (Some("banner/10.jpg".into()), Some("anilist".into())), "rides on the poster");
        assert_eq!(banner(11), (Some("banner/11.jpg".into()), Some("anilist".into())), "backfilled");
        assert_eq!(banner(12), (None, Some("none".into())), "the match has no banner");
        assert_eq!(banner(13), (None, Some("dlfail".into())), "set aside after repeated failures");
        assert_eq!(banner(14), (None, Some("miss".into())), "no request for a known miss");
        assert_eq!(banner(15), (None, Some("miss".into())));
        assert_eq!(w.status.lock().banner_pending, 0);
        let _ = std::fs::remove_dir_all(root);
    }

    fn fresh_db(tag: &str) -> (std::path::PathBuf, SharedDb) {
        let root = std::env::temp_dir().join(format!(
            "anime_core_{tag}_{}_{}",
            std::process::id(),
            crate::scanner::monotonic().to_bits()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let db: SharedDb = Arc::new(Db::new(root.join("t.db")).unwrap());
        (root, db)
    }

    fn banner_row(db: &SharedDb, id: i64) -> (Option<String>, Option<String>) {
        db.conn()
            .unwrap()
            .query_row("SELECT banner_path, banner_source FROM titles WHERE id = ?1", [id], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
    }

    #[test]
    fn an_anilist_poster_never_gets_a_kitsu_banner() {
        let (root, db) = fresh_db("banner_al_only");
        db.conn()
            .unwrap()
            .execute_batch(
                "INSERT INTO titles(id, name, folder_path, path_key, art_source) VALUES(1,'KitsuOnly','x:/a','x:/a','anilist');
                 INSERT INTO titles(id, name, folder_path, path_key, art_source) VALUES(2,'KitsuOnly','x:/b','x:/b','kitsu');",
            )
            .unwrap();
        let w = ArtBackfill::idle(db.clone(), root.join("thumbs"), crate::events::EventBus::new(), None);
        for _ in 0..5 {
            if !w.tick_with(&Fake).unwrap() {
                break;
            }
        }
        assert_eq!(banner_row(&db, 1), (None, Some("miss".into())), "AniList only: no Kitsu cover as its banner");
        assert_eq!(banner_row(&db, 2), (Some("banner/2.jpg".into()), Some("kitsu".into())), "a Kitsu poster may have a Kitsu banner");
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn recording_no_banner_removes_the_file_and_a_locked_file_is_not_a_dlfail() {
        let (root, db) = fresh_db("banner_files");
        db.conn()
            .unwrap()
            .execute_batch(
                // 12: the match has no banner; 15: no match; 16: the old banner is held open
                "INSERT INTO titles(id, name, folder_path, path_key, art_source, banner_path) VALUES(12,'Plain','x:/c','x:/c','anilist','banner/12.jpg');
                 INSERT INTO titles(id, name, folder_path, path_key, art_source, banner_path) VALUES(15,'Unknown','x:/f','x:/f','anilist','banner/15.png');
                 INSERT INTO titles(id, name, folder_path, path_key, art_source, banner_path) VALUES(16,'Held','x:/g','x:/g','anilist','banner/16.jpg');",
            )
            .unwrap();
        let banners = root.join("thumbs").join("banner");
        std::fs::create_dir_all(&banners).unwrap();
        for f in ["12.jpg", "15.png", "16.jpg"] {
            std::fs::write(banners.join(f), b"old").unwrap();
        }
        let w = ArtBackfill::idle(db.clone(), root.join("thumbs"), crate::events::EventBus::new(), None);
        for _ in 0..(DOWNLOAD_FAIL_LIMIT as usize + 4) {
            *w.cooldown_until.lock() = None;
            w.tick_with(&Fake).unwrap();
        }
        assert_eq!(banner_row(&db, 12), (None, Some("none".into())));
        assert_eq!(banner_row(&db, 15), (None, Some("miss".into())));
        assert!(!banners.join("12.jpg").exists() && !banners.join("15.png").exists(), "the files went with the rows");
        assert_eq!(banner_row(&db, 16), (Some("banner/16.jpg".into()), None), "busy: still queued, never 'dlfail'");
        assert!(banners.join("16.jpg").exists());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_new_poster_whose_banner_fails_shows_no_old_banner() {
        let (root, db) = fresh_db("banner_new_fail");
        db.conn()
            .unwrap()
            .execute_batch("INSERT INTO titles(id, name, folder_path, path_key, banner_path, banner_source) VALUES(13,'Again','x:/a','x:/a','banner/13.jpg','anilist');")
            .unwrap();
        let banners = root.join("thumbs").join("banner");
        std::fs::create_dir_all(&banners).unwrap();
        std::fs::write(banners.join("13.jpg"), b"old match").unwrap();
        let w = ArtBackfill::idle(db.clone(), root.join("thumbs"), crate::events::EventBus::new(), None);
        assert!(w.tick_with(&Fake).unwrap());
        let art: Option<String> = db.conn().unwrap().query_row("SELECT art_source FROM titles WHERE id = 13", [], |r| r.get(0)).unwrap();
        assert_eq!(art.as_deref(), Some("anilist"));
        assert_eq!(banner_row(&db, 13), (None, None), "back to the banner queue, the old match's banner gone");
        assert!(!banners.join("13.jpg").exists());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn the_banner_repair_requeues_outage_leftovers_once() {
        let (root, db) = fresh_db("banner_repair");
        db.conn()
            .unwrap()
            .execute_batch(
                "INSERT INTO titles(id, name, folder_path, path_key, art_source, banner_source, banner_path) VALUES(1,'A','x:/a','x:/a','anilist','kitsu','banner/1.jpg');
                 INSERT INTO titles(id, name, folder_path, path_key, art_source, banner_source) VALUES(2,'B','x:/b','x:/b','anilist','miss');
                 INSERT INTO titles(id, name, folder_path, path_key, art_source, banner_source) VALUES(3,'C','x:/c','x:/c','kitsu','kitsu');
                 INSERT INTO titles(id, name, folder_path, path_key, art_source, banner_source) VALUES(4,'D','x:/d','x:/d','anilist','anilist');
                 INSERT INTO titles(id, name, folder_path, path_key, art_source, banner_source) VALUES(5,'E','x:/e','x:/e','anilist','none');",
            )
            .unwrap();
        let w = ArtBackfill::idle(db.clone(), root.join("thumbs"), crate::events::EventBus::new(), None);
        assert_eq!(w.repair_banners().unwrap(), 2);
        assert_eq!(banner_row(&db, 1).1, None, "a Kitsu banner on an AniList poster is looked up again");
        assert_eq!(banner_row(&db, 1).0.as_deref(), Some("banner/1.jpg"), "shown until its replacement lands");
        assert_eq!(banner_row(&db, 2).1, None);
        assert_eq!(banner_row(&db, 3).1.as_deref(), Some("kitsu"));
        assert_eq!(banner_row(&db, 4).1.as_deref(), Some("anilist"));
        assert_eq!(banner_row(&db, 5).1.as_deref(), Some("none"));
        db.conn().unwrap().execute("UPDATE titles SET banner_source = 'kitsu' WHERE id = 1", []).unwrap();
        assert_eq!(w.repair_banners().unwrap(), 0, "once only");
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_pinned_title_takes_its_banner_from_the_pinned_entry() {
        let (root, db) = fresh_db("banner_pin");
        db.conn()
            .unwrap()
            .execute_batch(
                // the name finds nothing, and the poster isn't AniList's: the pin still has a banner
                "INSERT INTO titles(id, name, folder_path, path_key, art_source, anilist_pin) VALUES(1,'Unknown','x:/a','x:/a','local',4242);
                 INSERT INTO titles(id, name, folder_path, path_key, art_source) VALUES(2,'Unknown','x:/b','x:/b','anilist');",
            )
            .unwrap();
        let w = ArtBackfill::idle(db.clone(), root.join("thumbs"), crate::events::EventBus::new(), None);
        for _ in 0..5 {
            if !w.tick_with(&Fake).unwrap() {
                break;
            }
        }
        assert_eq!(banner_row(&db, 1), (Some("banner/1-pinned.jpg".into()), Some("anilist".into())));
        assert_eq!(banner_row(&db, 2), (None, Some("miss".into())), "unpinned: the name search as before");
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn banner_queue_respects_the_circuit_breaker() {
        let root = std::env::temp_dir().join(format!(
            "anime_core_banner_cb_{}_{}",
            std::process::id(),
            crate::scanner::monotonic().to_bits()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let db: SharedDb = Arc::new(Db::new(root.join("t.db")).unwrap());
        db.conn()
            .unwrap()
            .execute_batch("INSERT INTO titles(id, name, folder_path, path_key, art_source) VALUES(1,'Down','x:/a','x:/a','anilist');")
            .unwrap();
        let w = ArtBackfill::idle(db.clone(), root.join("thumbs"), crate::events::EventBus::new(), None);
        for _ in 0..3 {
            assert!(w.tick_with(&Fake).unwrap());
        }
        assert!(w.cooldown_until.lock().is_some(), "three failures in a row cool down");
        assert!(!w.tick_with(&Fake).unwrap(), "nothing runs while cooling down");
        let src: Option<String> = db.conn().unwrap().query_row("SELECT banner_source FROM titles WHERE id = 1", [], |r| r.get(0)).unwrap();
        assert_eq!(src, None, "a transport error records nothing");
        db.set_setting_json("art_fetch_enabled", &serde_json::Value::Bool(false)).unwrap();
        *w.cooldown_until.lock() = None;
        assert!(!w.tick_with(&Fake).unwrap(), "the online-art setting stops banners too");
        let _ = std::fs::remove_dir_all(root);
    }
}
