//! The bridge between the UI thread and `anime_core`. The engine's calls block on SQLite and
//! file I/O, so one worker thread owns the `Library`. The view sends it requests and drains
//! results in `poll`. Engine events (library changed, art arrived, progress, scans) turn into
//! refetches here, so the UI thread never waits on anything. Network calls (the cover switcher)
//! run on their own short-lived thread so they never hold up the queue.
//!
//! Playback: the worker also owns the one `PlaybackSession` (its writes block on SQLite). The UI
//! forwards what mpv reports (`PlayProgress`, `PlayEof`) and what the user asks (`PlayStep`,
//! `PlayClose`), and the worker drives the session by the contract in anime-core's
//! `playback.rs`: every switch goes through `load`/`step`/`advance_on_eof` (so the session is
//! gated until mpv reports the new file), positions go to `on_position` before `tick`, the
//! duration to `record_duration`, and `close` does the final save. Each answer carries the
//! session's serial, so a late reply for a closed session never lands on a new one.

use anime_core::{
    AppInfo, ContinueItem, CoreEvent, Error as CoreError, FolderSeason, Library, LibraryView, LoadedEpisode, MatchCandidate,
    OpenOptions, PlaybackSession, PlaylistEntry, ScanStatusInfo, Settings, SettingsPatch, TitleDetail, WatchSnapshot,
};
use crate::listen::Listener;
use anime_core::skip_times::OnlineSkip;
use rune::Waker;
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Arc;
use std::time::Duration;

#[derive(Debug, Clone)]
pub enum Req {
    Library,
    Continue,
    /// Open a title's details (it stays the refetch target until `CloseTitle`).
    Title(i64),
    CloseTitle,
    SetEpisodeWatched(i64, bool),
    /// Several episodes at once (the OP/ED tab's bulk action).
    SetEpisodesWatched(Vec<i64>, bool),
    SetEpisodeFavorite(i64, bool),
    /// `set_title_watched_bulk(title, watched, season)`; `None` is the whole title.
    /// Mark a title's episodes (a season, or all) watched or not: answered with `Resp::Undoable`.
    BulkWatched { title: i64, watched: bool, season: Option<i64>, text: String },
    /// Undo a bulk change.
    RestoreWatch(WatchSnapshot),
    /// The title's finale played, at this many episodes.
    SetCelebrated { title: i64, episodes: i64 },
    HideContinue(i64),
    /// Keep a title off the Missing wall (`true`), or list it there again.
    SetMissingHidden(i64, bool),
    Rescan,
    Settings,
    /// Save, then refetch settings; the string is the confirmation toast.
    SaveSettings(SettingsPatch, String),
    /// "Match & folders" opened on a title: its current match and its folders (it stays the
    /// panel's title, refreshed after scans, until `FixClose`).
    FixOpen(i64),
    FixClose,
    /// Search AniList for the panel (`None`: the folder name); `seq` tells stale answers apart.
    MatchSearch { title: i64, query: Option<String>, seq: u64 },
    PinMatch { title: i64, anilist_id: i64 },
    UnpinMatch(i64),
    /// A folder's season (`None`: automatic again); the title is rescanned.
    SetFolderSeason { title: i64, folder: String, season: Option<i64> },
    ArtBackfill,
    AppInfo,
    /// A JSON status blob for "Copy diagnostics".
    Diagnostics,

    // -- playback (see the module docs) --
    /// Start a session at this episode (closing any earlier one with a final save first).
    PlayStart { episode: i64, serial: u64 },
    /// mpv's clock: `on_position`, `record_duration`, then the 1 Hz `tick`. `path` is the file
    /// mpv reports playing (it opens an adopted session's gate).
    /// `ending`: where the file's chapters put its ending song (watched from there on).
    PlayProgress { time: f64, duration: f64, paused: bool, path: Option<String>, ending: Option<f64> },
    /// The UI adopted the load it started on the press: mpv already plays this file, so its
    /// first position opens the session's gate however far past the resume point it is.
    PlayAdopted { path: String },
    /// Genuine end of file: final save, then `to`, the next episode the player showed (`None`:
    /// it showed none, so `PlayEnd`).
    PlayEof { time: f64, duration: f64, to: Option<i64> },
    /// To the previous or next episode the player showed, with a final save of the current one.
    PlayStep { to: i64, time: f64, duration: f64 },
    /// Leave the player: `close()` (the final save) and refresh what the screens show.
    PlayClose { time: f64, duration: f64 },
    /// Persist the player volume (0–130).
    SetVolume(i64),
    /// Answers once every request before it is done.
    Sync(mpsc::Sender<()>),
    /// Final: stop the engine's workers, answer, and end the thread.
    Shutdown(mpsc::Sender<()>),
}

/// One playlist entry, with the thumbnail the up-next card shows.
#[derive(Debug, Clone)]
pub struct PlayEntry {
    pub episode_id: i64,
    pub season: i64,
    pub number: f64,
    pub path: String,
    pub thumb: Option<String>,
    /// The episode's title for display ("Episode N" when the file name carries none).
    pub title: String,
    /// `title` is the episode's own, not the fallback.
    pub titled: bool,
}

/// What to hand mpv next, and where it sits in the playlist.
#[derive(Debug, Clone)]
pub struct PlayLoad {
    pub serial: u64,
    pub title_name: String,
    pub index: usize,
    pub count: usize,
    pub entry: PlayEntry,
    /// Where to start (0: the beginning).
    pub resume_ms: i64,
    pub prev: Option<PlayEntry>,
    pub next: Option<PlayEntry>,
    /// The persisted volume (0–130), on a session's first load.
    pub volume: Option<i64>,
}

pub enum Resp {
    Ready,
    /// An episode's AniSkip opening and ending (for files whose chapters don't mark them), or `None`.
    Intro { serial: u64, episode: i64, intro: Option<anime_core::skip_times::OnlineSkip> },
    Library(LibraryView),
    Continue(Vec<ContinueItem>),
    Title(TitleDetail),
    Settings(Settings),
    Scan(ScanStatusInfo),
    /// The panel's title's current AniList match (`None`: not matched).
    FixCurrent(i64, Result<Option<MatchCandidate>, String>),
    FixFolders(i64, Result<Vec<FolderSeason>, String>),
    MatchResults { title: i64, seq: u64, res: Result<Vec<MatchCandidate>, String> },
    Pinned(i64, Result<MatchCandidate, String>),
    AppInfo(AppInfo),
    Diagnostics(String),
    /// A confirmation for the toast line.
    Done(String),
    /// A bulk change done: its toast offers Undo, which puts this back.
    Undoable { text: String, snap: WatchSnapshot },
    Error(String),
    /// The library couldn't open at all (the lock file is held, or the data dir is unusable).
    Fatal(String),
    PlayLoad(PlayLoad),
    PlayFailed { serial: u64, msg: String },
    /// End of the playlist: the last episode finished.
    PlayEnd { serial: u64 },
    /// The session stays on its episode (a duplicate end-of-file, or a step out of bounds): no
    /// `PlayLoad` follows, so the UI stops waiting for one.
    PlayKept { serial: u64 },
    PlayClosed,
    /// The persisted player volume (0–130).
    Volume(i64),
}

pub struct Store {
    tx: Sender<Req>,
    rx: Receiver<Resp>,
}

impl Store {
    pub fn start(dir: PathBuf, workers: bool, waker: Waker) -> Store {
        let (tx, req_rx) = mpsc::channel::<Req>();
        let (resp_tx, rx) = mpsc::channel::<Resp>();
        std::thread::Builder::new()
            .name("animerune-store".into())
            .spawn(move || worker(dir, workers, req_rx, resp_tx, waker))
            .expect("store thread");
        Store { tx, rx }
    }

    pub fn send(&self, r: Req) {
        let _ = self.tx.send(r);
    }

    pub fn drain(&self) -> Vec<Resp> {
        self.rx.try_iter().collect()
    }
}

/// Run `f` on its own short-lived thread and send what it answers: network calls (AniList)
/// and folder walks never hold up the queue.
fn off_queue(lib: &Arc<Library>, push: &(impl Fn(Resp) + Clone + Send + 'static), name: &str, f: impl FnOnce(&Library) -> Resp + Send + 'static) {
    let (lib, push) = (lib.clone(), push.clone());
    let _ = std::thread::Builder::new().name(name.into()).spawn(move || push(f(&lib)));
}

/// Look up the episode's opening and ending off the worker thread, so playback never waits on
/// it: what listening found in the file (`listen.rs`), else AniSkip's (a cache hit is instant, a
/// lookup takes a moment). When the episode is due for listening (never listened to, or due
/// again: see [`anime_core::audio_marks::AudioEpisode::due`]), the listener does its season next
/// and the answer is sent again once it has (a few seconds).
fn ask_intro(lib: &Arc<Library>, out: &Sender<Resp>, waker: &Waker, serial: u64, episode: i64, listener: Option<&Listener>) {
    let (lib, out, waker, listener) = (lib.clone(), out.clone(), waker.clone(), listener.cloned());
    std::thread::spawn(move || {
        let online = lib.online_skip(episode);
        let answer = || {
            let (op, ed) = lib.audio_marks(episode);
            if op.is_none() && ed.is_none() {
                return online;
            }
            let o = online.unwrap_or_default();
            Some(OnlineSkip { op: op.or(o.op), ed: ed.or(o.ed) })
        };
        let _ = out.send(Resp::Intro { serial, episode, intro: answer() });
        waker();
        let Some(listener) = listener else { return };
        // due by the listener's own rule: never listened to, or a part not found that may be
        // found now (the season grew, a reference learned a song)
        let Some(place) = lib.audio_place(episode).filter(|p| p.due) else { return };
        let (title, season) = (place.title_id, place.season);
        if !lib.audio_work().contains(&(title, season)) {
            return;
        }
        listener.hurry_episode(title, season, episode);
        for _ in 0..120 {
            std::thread::sleep(Duration::from_secs(1));
            if lib.audio_place(episode).is_some_and(|p| p.checked_at != place.checked_at || !p.due) {
                let _ = out.send(Resp::Intro { serial, episode, intro: answer() });
                waker();
                return;
            }
        }
    });
}

fn worker(dir: PathBuf, workers: bool, reqs: Receiver<Req>, out: Sender<Resp>, waker: Waker) {
    let push = {
        let out = out.clone();
        let waker = waker.clone();
        move |r: Resp| {
            let _ = out.send(r);
            waker();
        }
    };
    let lib = match Library::open_with(&dir, OpenOptions { background_workers: workers }) {
        Ok(l) => Arc::new(l),
        Err(CoreError::Busy(_)) => {
            push(Resp::Fatal(format!(
                "Another copy of AnimeRune is already using your library ({}). Close it (check the tray too), then open Anime Library again.",
                dir.display()
            )));
            return;
        }
        Err(e) => {
            push(Resp::Fatal(format!("Couldn't open the library at {}: {e}", dir.display())));
            return;
        }
    };
    let events = lib.subscribe();
    // openings and endings by listening, for files whose chapters don't mark them
    let listener = if workers { Listener::start(lib.clone()) } else { None };
    push(Resp::Ready);
    push(Resp::Scan(lib.scan_status()));
    let mut open_title: Option<i64> = None;
    // the title "Match & folders" is open on
    let mut fix_title: Option<i64> = None;
    let mut play: Option<Session> = None;
    loop {
        // requests first, then engine events; wake at least every 250 ms to hear events
        let mut todo: Vec<Req> = Vec::new();
        match reqs.recv_timeout(Duration::from_millis(250)) {
            Ok(r) => todo.push(r),
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => return,
        }
        while let Ok(r) = reqs.try_recv() {
            todo.push(r);
        }
        if let Some(l) = &listener {
            l.set_playing(play.is_some());
        }
        let (mut want_lib, mut want_cont, mut want_title, mut want_scan, mut want_settings) = (false, false, false, false, false);
        // the open panel's folders after a scan, its match after the title was looked at again
        let (mut want_folders, mut want_match) = (false, false);
        while let Ok(ev) = events.try_recv() {
            match ev {
                CoreEvent::ScanStarted { .. } | CoreEvent::ScanProgress { .. } => want_scan = true,
                CoreEvent::ScanFinished { .. } => {
                    want_scan = true;
                    want_lib = true;
                    want_cont = true;
                    want_title = open_title.is_some();
                    want_folders = fix_title.is_some();
                }
                CoreEvent::LibraryChanged => {
                    want_lib = true;
                    want_cont = true;
                    want_title = open_title.is_some();
                }
                CoreEvent::ArtUpdated { title_id } => {
                    want_lib = true;
                    want_title |= Some(title_id) == open_title;
                }
                // while a session plays, its 1 Hz saves would refetch Continue every second; the
                // close refreshes it once instead
                CoreEvent::PlaybackProgress { .. } => want_cont |= play.is_none(),
                CoreEvent::ContinueChanged | CoreEvent::ThumbnailReady { .. } => want_cont = true,
                CoreEvent::TitleChanged { title_id } => {
                    want_lib = true;
                    want_title |= Some(title_id) == open_title;
                    want_match |= Some(title_id) == fix_title;
                }
                CoreEvent::EpisodeCompleted { .. } => {
                    want_lib = true;
                    want_cont = true;
                    want_title = open_title.is_some();
                }
                CoreEvent::SettingsChanged => want_settings = true,
            }
        }
        let mut quit: Option<mpsc::Sender<()>> = None;
        for r in todo {
            let res: anime_core::Result<()> = match r {
                Req::PlayStart { episode, serial } => {
                    crate::timing::mark("worker: PlayStart received");
                    if let Some(old) = play.take() {
                        old.close_at_last();
                    }
                    let started = lib.start_playback(episode);
                    crate::timing::mark("worker: start_playback done");
                    match started.and_then(|sess| Session::begin(&lib, sess, serial)) {
                        Ok((sess, load)) => {
                            play = Some(sess);
                            crate::timing::mark("worker: session loaded, PlayLoad sent");
                            ask_intro(&lib, &out, &waker, load.serial, load.entry.episode_id, listener.as_ref());
                                push(Resp::PlayLoad(load));
                        }
                        Err(e) => push(Resp::PlayFailed { serial, msg: play_error(&e) }),
                    }
                    Ok(())
                }
                Req::PlayProgress { time, duration, paused, path, ending } => match &mut play {
                    Some(p) => {
                        p.sess.set_ending(ending);
                        p.progress(time, duration, paused, path.as_deref())
                    }
                    None => Ok(()),
                },
                Req::PlayAdopted { path } => {
                    if let Some(p) = &mut play {
                        p.sess.adopt(&path);
                    }
                    Ok(())
                }
                Req::PlayEof { time, duration, to } => {
                    if let Some(p) = &mut play {
                        let serial = p.serial;
                        // what the player showed decides, not a second look at the playlist
                        match to.and_then(|id| p.sess.index_of(id)) {
                            None => {
                                // the last file: keep what it reached (ticks may have missed the end)
                                let _ = p.sess.final_save(time, duration);
                                push(Resp::PlayEnd { serial });
                            }
                            Some(i) => match p.sess.advance_on_eof_to(i, time, duration) {
                                Ok(Some(l)) => {
                                    let load = p.answer(&lib, l, None);
                                    ask_intro(&lib, &out, &waker, load.serial, load.entry.episode_id, listener.as_ref());
                                    push(Resp::PlayLoad(load));
                                }
                                // a duplicate end-of-file while the next file starts: nothing switches
                                Ok(None) => push(Resp::PlayKept { serial }),
                                Err(e) => push(Resp::PlayFailed { serial, msg: play_error(&e) }),
                            },
                        }
                    }
                    Ok(())
                }
                Req::PlayStep { to, time, duration } => {
                    if let Some(p) = &mut play {
                        let step = match p.sess.index_of(to) {
                            Some(i) => p.sess.step_to(i, time, duration),
                            None => Ok(None),
                        };
                        match step {
                            Ok(Some(l)) => {
                                let load = p.answer(&lib, l, None);
                                ask_intro(&lib, &out, &waker, load.serial, load.entry.episode_id, listener.as_ref());
                                push(Resp::PlayLoad(load));
                            }
                            Ok(None) => push(Resp::PlayKept { serial: p.serial }),
                            Err(e) => push(Resp::PlayFailed { serial: p.serial, msg: play_error(&e) }),
                        }
                    }
                    Ok(())
                }
                Req::PlayClose { time, duration } => {
                    if let Some(p) = play.take() {
                        if let Err(e) = p.sess.close(time, duration) {
                            push(Resp::Error(format!("Couldn't save your place: {e}")));
                        }
                        push(Resp::PlayClosed);
                    }
                    want_cont = true;
                    want_lib = true;
                    want_title = open_title.is_some();
                    Ok(())
                }
                Req::SetVolume(v) => lib.set_volume(v).map(|_| ()),
                Req::Sync(ack) => {
                    let _ = ack.send(());
                    Ok(())
                }
                Req::Shutdown(ack) => {
                    if let Some(old) = play.take() {
                        old.close_at_last();
                    }
                    lib.shutdown();
                    quit = Some(ack);
                    Ok(())
                }
                Req::Library => { want_lib = true; Ok(()) }
                Req::Continue => { want_cont = true; Ok(()) }
                Req::Title(id) => {
                    open_title = Some(id);
                    want_title = true;
                    if let Some(l) = &listener {
                        l.hurry(id);
                    }
                    Ok(())
                }
                Req::CloseTitle => { open_title = None; Ok(()) }
                Req::SetEpisodeWatched(id, on) => lib.set_episode_watched(id, on),
                Req::SetEpisodesWatched(ids, on) => ids.iter().try_for_each(|id| lib.set_episode_watched(*id, on)),
                Req::SetEpisodeFavorite(id, on) => lib.set_episode_favorite(id, on),
                Req::BulkWatched { title, watched, season, text } => lib.watch_snapshot(title).and_then(|snap| {
                    lib.set_title_watched_bulk(title, watched, season)?;
                    push(Resp::Undoable { text, snap });
                    Ok(())
                }),
                Req::RestoreWatch(snap) => lib.restore_watch(&snap).map(|_| push(Resp::Done("↺  Put back as it was".into()))),
                Req::SetCelebrated { title, episodes } => lib.set_celebrated(title, episodes),
                Req::HideContinue(id) => lib.hide_continue(id),
                Req::SetMissingHidden(id, hidden) => lib.set_missing_hidden(id, hidden),
                Req::Rescan => {
                    lib.rescan();
                    want_scan = true;
                    Ok(())
                }
                Req::Settings => { want_settings = true; Ok(()) }
                Req::SaveSettings(patch, msg) => lib.save_settings(&patch).map(|_| {
                    want_settings = true;
                    want_cont = true;
                    push(Resp::Done(msg));
                }),
                Req::FixOpen(id) => {
                    fix_title = Some(id);
                    want_match = true;
                    want_folders = true;
                    Ok(())
                }
                Req::FixClose => {
                    fix_title = None;
                    Ok(())
                }
                Req::MatchSearch { title, query, seq } => {
                    // network I/O: seconds; never on the queue
                    off_queue(&lib, &push, "animerune-match", move |lib| Resp::MatchResults {
                        title,
                        seq,
                        res: lib.search_matches(title, query).map_err(|e| e.to_string()),
                    });
                    Ok(())
                }
                Req::PinMatch { title, anilist_id } => {
                    off_queue(&lib, &push, "animerune-pin", move |lib| Resp::Pinned(title, lib.pin_match(title, anilist_id).map_err(|e| e.to_string())));
                    Ok(())
                }
                Req::UnpinMatch(id) => lib.unpin_match(id).map(|_| {
                    want_match |= fix_title == Some(id);
                    push(Resp::Done("Pin removed — matching by the folder name again".into()));
                }),
                Req::SetFolderSeason { title, folder, season } => {
                    // a failure too: the panel showed the choice ahead, and the fresh list
                    // puts back what is really set (and clears "rescanning…")
                    want_folders |= fix_title == Some(title);
                    lib.set_folder_season(title, &folder, season)
                }
                Req::ArtBackfill => lib.art_backfill(true).map(|_| push(Resp::Done("Cover art fetch queued".into()))),
                Req::AppInfo => { push(Resp::AppInfo(lib.get_app_info())); Ok(()) }
                Req::Diagnostics => match lib.get_status() {
                    Ok(st) => {
                        let blob = serde_json::json!({ "app": "AnimeRune", "info": lib.get_app_info(), "status": st });
                        push(Resp::Diagnostics(serde_json::to_string_pretty(&blob).unwrap_or_default()));
                        Ok(())
                    }
                    Err(e) => Err(e),
                },
            };
            if let Err(e) = res {
                push(Resp::Error(e.to_string()));
            }
            if quit.is_some() {
                break;
            }
        }
        if let Some(ack) = quit {
            let _ = ack.send(());
            return;
        }
        if want_scan {
            push(Resp::Scan(lib.scan_status()));
        }
        if want_lib {
            match lib.get_library() {
                Ok(v) => push(Resp::Library(v)),
                Err(e) => push(Resp::Error(e.to_string())),
            }
        }
        if want_cont {
            match lib.get_continue() {
                Ok(v) => push(Resp::Continue(v)),
                Err(e) => push(Resp::Error(e.to_string())),
            }
        }
        if want_title && let Some(id) = open_title {
            match lib.get_title(id) {
                Ok(v) => push(Resp::Title(v)),
                Err(e) => push(Resp::Error(e.to_string())),
            }
        }
        if let Some(id) = fix_title {
            if want_match {
                off_queue(&lib, &push, "animerune-match", move |lib| Resp::FixCurrent(id, lib.current_match(id).map_err(|e| e.to_string())));
            }
            if want_folders {
                off_queue(&lib, &push, "animerune-folders", move |lib| Resp::FixFolders(id, lib.folder_seasons(id).map_err(|e| e.to_string())));
            }
        }
        if want_settings {
            match lib.get_settings() {
                Ok(v) => push(Resp::Settings(v)),
                Err(e) => push(Resp::Error(e.to_string())),
            }
            push(Resp::Volume(lib.volume()));
        }
    }
}

/// The worker's playback session, with the serial the UI knows it by.
struct Session {
    sess: PlaybackSession,
    serial: u64,
    /// The last clock mpv reported for the current file, for a close the UI didn't send (a new
    /// session replacing this one, or shutdown).
    last: (f64, f64),
}

impl Session {
    /// The session's first file goes through `load` too, so it is gated like every later
    /// switch: a position mpv still holds from an earlier session can't land on it.
    fn begin(lib: &Library, mut sess: PlaybackSession, serial: u64) -> anime_core::Result<(Session, PlayLoad)> {
        let loaded = sess.load(sess.index())?;
        let mut s = Session { sess, serial, last: (0.0, 0.0) };
        let load = s.answer(lib, loaded, Some(lib.volume()));
        Ok((s, load))
    }

    fn progress(&mut self, time: f64, duration: f64, paused: bool, path: Option<&str>) -> anime_core::Result<()> {
        match path {
            Some(p) => self.sess.on_position_in(p, time),
            None => self.sess.on_position(time),
        }
        if !self.sess.awaiting_position() {
            self.last = (time, duration);
        }
        self.sess.record_duration(duration)?;
        self.sess.tick(time, duration, paused).map(|_| ())
    }

    fn answer(&mut self, lib: &Library, l: LoadedEpisode, volume: Option<i64>) -> PlayLoad {
        self.last = (0.0, 0.0);
        let (prev, next) = self.sess.neighbours();
        let entries = self.sess.entries();
        let entry = |e: &PlaylistEntry| PlayEntry {
            episode_id: e.episode_id,
            season: e.season,
            number: e.episode_number,
            path: e.file_path.clone(),
            thumb: lib.episode_thumb_path(e.episode_id).map(|p| p.to_string_lossy().into_owned()),
            title: e.display_title.clone(),
            titled: crate::app::is_titled(&e.display_title, e.season, e.episode_number, e.episode_end),
        };
        PlayLoad {
            serial: self.serial,
            title_name: self.sess.title_name().to_string(),
            index: l.index,
            count: entries.len(),
            entry: entry(&l.entry),
            // round, not truncate: the seconds came from integer ms, and the UI matches them exactly
            resume_ms: l.resume_seconds.map(|s| (s * 1000.0).round() as i64).unwrap_or(0),
            // the session's own neighbours: past filler and recap when it skips them
            prev: prev.and_then(|i| entries.get(i)).map(entry),
            next: next.and_then(|i| entries.get(i)).map(entry),
            volume,
        }
    }

    fn close_at_last(self) {
        let (t, d) = self.last;
        let _ = self.sess.close(t, d);
    }
}

fn play_error(e: &CoreError) -> String {
    match e {
        CoreError::Busy(_) => "Another episode is still closing. Try again in a moment.".into(),
        CoreError::FileMissing(_) => "That episode's file isn't on disk any more".into(),
        CoreError::NotFound(_) => "That episode isn't in the library any more".into(),
        CoreError::Protected(_) => "That file belongs to another app's data, so AnimeRune won't open it".into(),
        e => format!("Couldn't start playback: {e}"),
    }
}

#[cfg(test)]
mod tests {
    //! The store worker against a temporary library (never the user's): the playback replies
    //! the UI relies on.

    use super::*;
    use std::time::Instant;

    struct Fx {
        root: PathBuf,
        files: Vec<String>,
    }

    impl Drop for Fx {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    /// Title 1 with episodes 1..=3 (real files, 24 min each); episode 1 resumes at 60 s.
    fn fixture(tag: &str) -> Fx {
        let root = std::env::temp_dir().join(format!("animerune_store_{tag}_{}_{:?}", std::process::id(), Instant::now()).replace([':', ' ', '.'], "_"));
        std::fs::create_dir_all(root.join("media")).unwrap();
        let data = root.join("data");
        let db = {
            let lib = Library::open_with(&data, OpenOptions { background_workers: false }).unwrap();
            lib.db_path().to_path_buf()
        };
        let conn = rusqlite::Connection::open(db).unwrap();
        conn.execute("INSERT INTO titles(id, name, folder_path, path_key) VALUES(1,'Show','x:/s','x:/s')", []).unwrap();
        let mut files = Vec::new();
        for n in 1..=3i64 {
            let f = root.join("media").join(format!("Show - {n:02}.mkv"));
            std::fs::write(&f, b"fixture").unwrap();
            let f = f.to_string_lossy().into_owned();
            conn.execute(
                "INSERT INTO episodes(id, title_id, season, episode_number, file_path, path_key, duration_ms, position_ms)
                 VALUES(?1, 1, 1, ?1, ?2, ?3, 1440000, ?4)",
                rusqlite::params![n, f, format!("s/{n}"), if n == 1 { 60_000 } else { 0 }],
            )
            .unwrap();
            files.push(f);
        }
        Fx { root, files }
    }

    fn store(fx: &Fx) -> Store {
        Store::start(fx.root.join("data"), false, Arc::new(|| {}))
    }

    /// The next playback reply (other replies skipped), within a few seconds.
    fn next_play(s: &Store) -> Resp {
        let t0 = Instant::now();
        while t0.elapsed() < Duration::from_secs(10) {
            for r in s.drain() {
                if matches!(r, Resp::PlayLoad(_) | Resp::PlayFailed { .. } | Resp::PlayEnd { .. } | Resp::PlayKept { .. }) {
                    return r;
                }
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("no playback reply");
    }

    fn sync(s: &Store) {
        let (ack, done) = mpsc::channel();
        s.send(Req::Sync(ack));
        done.recv_timeout(Duration::from_secs(10)).unwrap();
    }

    fn stop(s: &Store) {
        let (ack, done) = mpsc::channel();
        s.send(Req::Shutdown(ack));
        done.recv_timeout(Duration::from_secs(10)).unwrap();
    }

    fn position(fx: &Fx, id: i64) -> i64 {
        let db = fx.root.join("data").join("library.db");
        rusqlite::Connection::open(db).unwrap().query_row("SELECT position_ms FROM episodes WHERE id = ?1", [id], |r| r.get(0)).unwrap()
    }

    fn progress(s: &Store, time: f64, path: &str) {
        s.send(Req::PlayProgress { time, duration: 1440.0, paused: false, path: Some(path.into()), ending: None });
    }

    /// mpv started on the press and played past resume + 5 s before the session answered: once
    /// the UI says it adopted that load, its positions save.
    #[test]
    fn an_adopted_late_load_saves_progress() {
        let fx = fixture("adopt");
        let s = store(&fx);
        s.send(Req::PlayStart { episode: 1, serial: 1 });
        let Resp::PlayLoad(l) = next_play(&s) else { panic!("no PlayLoad") };
        assert_eq!(l.resume_ms, 60_000);
        s.send(Req::PlayAdopted { path: l.entry.path.clone() });
        progress(&s, 66.0, &fx.files[0]);
        progress(&s, 67.5, &fx.files[0]);
        s.send(Req::PlayClose { time: 68.0, duration: 1440.0 });
        sync(&s);
        stop(&s);
        assert_eq!(position(&fx, 1), 68_000, "the ticks and the final save landed");
    }

    /// Without the adoption the same late positions look stale and nothing is saved: the gate
    /// the adoption opens is the one that guards real switches.
    #[test]
    fn without_adoption_late_positions_stay_gated() {
        let fx = fixture("noadopt");
        let s = store(&fx);
        s.send(Req::PlayStart { episode: 1, serial: 1 });
        let Resp::PlayLoad(_) = next_play(&s) else { panic!("no PlayLoad") };
        progress(&s, 66.0, &fx.files[0]);
        s.send(Req::PlayClose { time: 68.0, duration: 1440.0 });
        sync(&s);
        stop(&s);
        assert_eq!(position(&fx, 1), 60_000);
    }

    /// A second end-of-file while the next file starts is swallowed by the session; the UI gets
    /// `PlayKept` so it stops waiting for a load that isn't coming.
    #[test]
    fn a_duplicate_eof_is_answered() {
        let fx = fixture("eof");
        let s = store(&fx);
        s.send(Req::PlayStart { episode: 1, serial: 7 });
        let Resp::PlayLoad(l) = next_play(&s) else { panic!("no PlayLoad") };
        s.send(Req::PlayAdopted { path: l.entry.path.clone() });
        progress(&s, 1439.0, &fx.files[0]);
        s.send(Req::PlayEof { time: 1440.0, duration: 1440.0, to: l.next.as_ref().map(|e| e.episode_id) });
        let Resp::PlayLoad(next) = next_play(&s) else { panic!("no advance") };
        assert_eq!(next.entry.episode_id, 2);
        s.send(Req::PlayEof { time: 0.0, duration: 0.0, to: next.next.as_ref().map(|e| e.episode_id) });
        assert!(matches!(next_play(&s), Resp::PlayKept { serial: 7 }), "the duplicate gets an answer");
        // a step to an episode not in the playlist is answered the same way
        s.send(Req::PlayStep { to: 999, time: 0.0, duration: 0.0 });
        assert!(matches!(next_play(&s), Resp::PlayKept { serial: 7 }));
        s.send(Req::PlayClose { time: 0.0, duration: 0.0 });
        stop(&s);
    }
}
