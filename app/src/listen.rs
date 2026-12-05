//! The listening job: finds openings and endings by audio (`anime_core::audio_marks`) in files
//! whose chapters don't mark them, one season at a time on its own thread.
//!
//! The episode you start playing goes first, then the rest of its season; a show whose page
//! you open goes next; the rest of the library follows in a quiet pass that waits while a video
//! plays or a full-screen game or app is in front (reading audio would make it stutter). Anything asked for later takes over from what's under way. An episode is listened to
//! once per file: its chapters are read first (a part they mark isn't listened for), then the
//! first and last minutes of its audio are compared with its neighbours' in the season.

use crate::playback::{ending_start, intro_window};
use anime_core::Library;
use anime_core::audio_marks::{self, AudioEpisode, Found};
use std::collections::{HashMap, HashSet, VecDeque};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

/// How many other episodes an episode is compared with, nearest first, before giving up.
const NEIGHBOURS: usize = 4;
/// The longest stretch read from the start, seconds (an opening after a long cold open).
const MAX_HEAD_S: f64 = 420.0;
/// The longest stretch read from the end, seconds (an ending with a long scene after it: one
/// 7½ minutes before the end has been seen).
const MAX_TAIL_S: f64 = 480.0;
/// The longest opening the player skips (`skip_times::opening_fits`): a longer shared stretch
/// is more than the song, and AniSkip's opening is kept instead.
const MAX_OPENING_S: f64 = 150.0;
/// How long one read may take before it's given up.
const READ_TIMEOUT: Duration = Duration::from_secs(60);

/// What to do first: a title (its page was opened), or a played episode's season.
#[derive(Clone, Copy, PartialEq)]
struct Ask {
    title: i64,
    /// (season, episode id): that season first, starting with that episode.
    play: Option<(i64, i64)>,
}

#[derive(Default)]
struct Shared {
    /// Asked for, the latest first.
    urgent: Mutex<VecDeque<Ask>>,
    wake: Condvar,
    playing: AtomicBool,
}

/// The handle the store worker keeps.
#[derive(Clone)]
pub struct Listener {
    sh: Arc<Shared>,
}

impl Listener {
    /// Starts the job, if libmpv is there to read audio with. Scratch audio goes in the
    /// library's data folder (per user on every system).
    pub fn start(lib: Arc<Library>) -> Option<Listener> {
        let dll = anime_mpv::find_dll()?;
        let scratch = lib.data_dir().join("scratch");
        std::fs::create_dir_all(&scratch).ok()?;
        // audio a closed app left half-read (a read takes seconds: an old file is nobody's)
        for e in std::fs::read_dir(&scratch).into_iter().flatten().flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            let old = e.metadata().and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok()).is_some_and(|a| a > Duration::from_secs(600));
            if name.starts_with("audio-") && name.ends_with(".pcm") && old {
                let _ = std::fs::remove_file(e.path());
            }
        }
        let sh = Arc::new(Shared::default());
        let job = sh.clone();
        std::thread::Builder::new()
            .name("animerune-listen".into())
            .spawn(move || {
                // a panic in one season mustn't end listening for the session
                while catch_unwind(AssertUnwindSafe(|| run(&lib, &job, &dll, &scratch))).is_err() {
                    std::thread::sleep(Duration::from_secs(60));
                }
            })
            .ok()?;
        Some(Listener { sh })
    }

    fn ask(&self, a: Ask) {
        let mut q = self.sh.urgent.lock().unwrap();
        q.retain(|x| x.title != a.title || (a.play.is_none() && x.play.is_some()));
        q.push_front(a);
        self.sh.wake.notify_all();
    }

    /// A show's page was opened: listen to it next.
    pub fn hurry(&self, title_id: i64) {
        self.ask(Ask { title: title_id, play: None });
    }

    /// An episode starts playing: its season next, starting with it.
    pub fn hurry_episode(&self, title_id: i64, season: i64, episode_id: i64) {
        self.ask(Ask { title: title_id, play: Some((season, episode_id)) });
    }

    /// While something plays, the library-wide pass waits (what was asked for still goes).
    pub fn set_playing(&self, playing: bool) {
        if self.sh.playing.swap(playing, Ordering::Relaxed) && !playing {
            let _q = self.sh.urgent.lock().unwrap();
            self.sh.wake.notify_all();
        }
    }
}

fn run(lib: &Library, sh: &Shared, dll: &Path, scratch: &Path) {
    let mut pass: VecDeque<(i64, i64)> = VecDeque::new();
    // seasons the library pass went through this round: a season still due after it (a file
    // that can't be read, a save that failed) waits for the next round, not straight away
    let mut tried: HashSet<(i64, i64)> = HashSet::new();
    let newer = || !sh.urgent.lock().unwrap().is_empty();
    loop {
        let urgent = sh.urgent.lock().unwrap().pop_front();
        if let Some(a) = urgent {
            let due = lib.audio_work();
            let mut seasons: Vec<(i64, Option<i64>)> = Vec::new();
            if let Some((season, episode)) = a.play {
                seasons.push((season, Some(episode)));
            }
            seasons.extend(due.iter().filter(|(t, s)| *t == a.title && a.play.is_none_or(|p| p.0 != *s)).map(|(_, s)| (*s, None)));
            for (season, first) in seasons {
                if !due.contains(&(a.title, season)) {
                    continue;
                }
                if !listen_season(lib, dll, scratch, a.title, season, first, false, &newer) {
                    break;
                }
            }
            continue;
        }
        if sh.playing.load(Ordering::Relaxed) || screen_busy() {
            wait(sh, Duration::from_secs(30));
            continue;
        }
        if pass.is_empty() {
            pass = lib.audio_work().into_iter().filter(|s| !tried.contains(s)).collect();
            if pass.is_empty() {
                // a round is over: look again in a while (new episodes, replaced files, retries)
                tried.clear();
                wait(sh, Duration::from_secs(600));
                continue;
            }
        }
        if let Some((title, season)) = pass.pop_front() {
            // gives way to what's asked for, to playback or to a game (the season stays due,
            // done so far)
            let give_way = || newer() || sh.playing.load(Ordering::Relaxed) || screen_busy();
            if listen_season(lib, dll, scratch, title, season, None, true, &give_way) {
                tried.insert((title, season));
            } else {
                pass.push_front((title, season));
            }
        }
    }
}

/// Whether a full-screen game or app is in front, or the system is presenting (Windows tells:
/// the same signal that holds back notifications). The library pass waits for it to end.
#[cfg(windows)]
fn screen_busy() -> bool {
    #[link(name = "shell32")]
    unsafe extern "system" {
        fn SHQueryUserNotificationState(state: *mut i32) -> i32;
    }
    // QUNS_BUSY (a full-screen window), QUNS_RUNNING_D3D_FULL_SCREEN, QUNS_PRESENTATION_MODE
    let mut state = 0;
    // SAFETY: the call only writes the state through the pointer it's given
    let ok = unsafe { SHQueryUserNotificationState(&mut state) } == 0;
    ok && matches!(state, 2..=4)
}

#[cfg(not(windows))]
fn screen_busy() -> bool {
    false
}

/// Sleeps until `d` passes or something is asked for.
fn wait(sh: &Shared, d: Duration) {
    let q = sh.urgent.lock().unwrap();
    if q.is_empty() {
        let _ = sh.wake.wait_timeout(q, d);
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Part {
    Head,
    Tail,
}

/// What reading a file told: its length and chapters (`None` until read; `Some(None)`: it
/// couldn't be read), and the fingerprints read so far with the window each covers.
#[derive(Default)]
struct Heard {
    probe: Option<Option<(f64, Vec<anime_mpv::Chapter>)>>,
    prints: HashMap<Part, Option<Print>>,
}

/// A fingerprint, where its window starts in the file and how long it is, seconds.
#[derive(Clone)]
struct Print {
    items: Vec<u32>,
    from: f64,
    len: f64,
}

/// Listens to a season's due episodes, `first` first. Rests a moment between episodes when
/// `gently`, and stops early when `give_way` says so: false then (the rest stays due).
#[allow(clippy::too_many_arguments)]
fn listen_season(
    lib: &Library,
    dll: &Path,
    scratch: &Path,
    title: i64,
    season: i64,
    first: Option<i64>,
    gently: bool,
    give_way: &dyn Fn() -> bool,
) -> bool {
    let eps: Vec<AudioEpisode> = lib.audio_season(title, season);
    let size = eps.len() as i64;
    if size < 2 {
        return true;
    }
    let mut order: Vec<usize> = (0..eps.len()).collect();
    if let Some(at) = first.and_then(|id| eps.iter().position(|e| e.id == id)) {
        order.rotate_left(at);
    }
    let mut heard: Vec<Heard> = eps.iter().map(|_| Heard::default()).collect();
    for i in order {
        if !eps[i].due(size) {
            continue;
        }
        // a file that can't be read now (a drive away, a broken file) is left for later
        let Some((d, chapters)) = probe(&mut heard[i], dll, &eps[i].path, scratch).cloned() else { continue };
        let (opening_marked, ending_marked) = (intro_window(&chapters, d).is_some(), ending_start(&chapters, d).is_some());
        let short = d < 300.0;
        // a part found before stays found when the season grows
        let (had_op, had_ed) = match eps[i].known {
            Some((o @ Found::At(..), e, _)) => (Some(o), matches!(e, Found::At(..)).then_some(e)),
            Some((_, e @ Found::At(..), _)) => (None, Some(e)),
            _ => (None, None),
        };
        let opening = match had_op {
            Some(o) => o,
            None if opening_marked || short => Found::Chapters,
            None => find(&eps, &mut heard, i, Part::Head, dll, scratch),
        };
        let ending = match had_ed {
            Some(e) => e,
            None if ending_marked || short => Found::Chapters,
            None => find(&eps, &mut heard, i, Part::Tail, dll, scratch),
        };
        lib.save_audio_marks(eps[i].id, opening, ending, size);
        if gently {
            std::thread::sleep(Duration::from_millis(150));
        }
        if give_way() {
            return false;
        }
    }
    true
}

/// The file's length and chapters (read once): `None` when it couldn't be read.
fn probe<'a>(h: &'a mut Heard, dll: &Path, path: &str, scratch: &Path) -> Option<&'a (f64, Vec<anime_mpv::Chapter>)> {
    h.probe
        .get_or_insert_with(|| {
            let a = anime_mpv::read_audio(dll, Path::new(path), 0.0, 0.0, audio_marks::sample_rate(), scratch, READ_TIMEOUT).ok()?;
            (a.duration > 0.0).then_some((a.duration, a.chapters))
        })
        .as_ref()
}

/// The fingerprint of one end of an episode (read once).
fn print<'a>(h: &'a mut Heard, dll: &Path, path: &str, scratch: &Path, part: Part) -> Option<&'a Print> {
    let d = probe(h, dll, path, scratch)?.0;
    h.prints
        .entry(part)
        .or_insert_with(|| {
            if d < 300.0 {
                return None;
            }
            // an opening within the first 35 %, an ending within the last 40 %
            let (from, len) = match part {
                Part::Head => (0.0, (d * 0.35).min(MAX_HEAD_S)),
                Part::Tail => {
                    let len = (d * 0.4).min(MAX_TAIL_S);
                    (-len, len)
                }
            };
            let a = anime_mpv::read_audio(dll, Path::new(path), from, len, audio_marks::sample_rate(), scratch, READ_TIMEOUT).ok()?;
            let len = a.samples.len() as f64 / audio_marks::sample_rate() as f64;
            (len > 30.0).then(|| Print { items: audio_marks::fingerprint(&a.samples), from: a.from, len })
        })
        .as_ref()
}

/// Listens for episode `i`'s opening or ending: the song it shares with its nearest neighbours.
fn find(eps: &[AudioEpisode], heard: &mut [Heard], i: usize, part: Part, dll: &Path, scratch: &Path) -> Found {
    let mut others: Vec<usize> = (0..eps.len()).filter(|j| *j != i).collect();
    others.sort_by_key(|j| j.abs_diff(i));
    let Some(mine) = print(&mut heard[i], dll, &eps[i].path, scratch, part).cloned() else { return Found::Nothing };
    for j in others.into_iter().take(NEIGHBOURS) {
        let Some(theirs) = print(&mut heard[j], dll, &eps[j].path, scratch, part) else { continue };
        let Some(((a, b), _)) = audio_marks::shared_song(&mine.items, &theirs.items) else { continue };
        // a song the window cuts off (it runs on past the read) isn't all there: no skip
        // lands in the middle of it
        let cut = match part {
            Part::Head => b >= mine.len - 1.5,
            Part::Tail => a <= 1.5 && mine.from > 0.0,
        };
        let too_long = part == Part::Head && b - a > MAX_OPENING_S;
        if !cut && !too_long {
            return Found::At(mine.from + a, mine.from + b);
        }
    }
    Found::Nothing
}
