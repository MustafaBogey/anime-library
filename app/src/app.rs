//! App state, the router's types and the store plumbing: `apply` folds the worker's answers into
//! state, `setup` starts the store, and `poll` drains it before every frame. Navigation helpers
//! live here too, so every screen moves through the same few functions.

use crate::data::{Req, Resp, Store};
use crate::playback::{self, Engine, Play, Warm};
use anime_core::{AppInfo, Episode, ScanStatusInfo, Settings, SettingsPatch, TitleDetail};
use rune::{Image, ImageCache, Live, TextEdit, Tx, Waker};
use std::cell::Cell;
use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::{Duration, Instant};

// ----------------------------------------------------------------------------------- router --

/// Where the window is. `main.rs` routes on this.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
pub enum Screen {
    Home,
    Watched,
    Favorites,
    /// Shows with episodes missing inside the seasons they have.
    Missing,
    Settings,
    Details(i64),
    /// Full-window video; `App::play` says what plays and where Back goes.
    Player,
}

impl Screen {
    /// The screens that show the poster wall (and that search filters).
    pub fn is_wall(self) -> bool {
        matches!(self, Screen::Home | Screen::Watched | Screen::Favorites | Screen::Missing)
    }
    /// Where the screen sits in the nav (Home, Watched, Favorites, Missing, Settings), if it is a
    /// tab.
    pub fn tab_order(self) -> Option<u8> {
        match self {
            Screen::Home => Some(0),
            Screen::Watched => Some(1),
            Screen::Favorites => Some(2),
            Screen::Missing => Some(3),
            Screen::Settings => Some(4),
            _ => None,
        }
    }

    /// Index of a wall screen's saved scroll offset (`App::scrolls`).
    pub fn wall_index(self) -> Option<usize> {
        match self {
            Screen::Home => Some(0),
            Screen::Watched => Some(1),
            Screen::Favorites => Some(2),
            Screen::Missing => Some(3),
            _ => None,
        }
    }
    pub fn scroll_key(self) -> &'static str {
        match self {
            Screen::Home => "home-scroll",
            Screen::Watched => "watched-scroll",
            Screen::Favorites => "favorites-scroll",
            Screen::Missing => "missing-scroll",
            Screen::Settings => "settings-scroll",
            Screen::Details(_) => "details-scroll",
            Screen::Player => "player-scroll",
        }
    }
}

/// Full-window layers drawn above every screen.
pub enum Overlay {
    /// The Violet Eclipse film at launch, over the app loading underneath.
    Intro(Box<IntroLayer>),
}

/// The launch intro. It waits, black, for the first settings read (a few milliseconds): only
/// then does it know whether `intro_enabled` is on, and either plays or steps aside. Once on, it
/// stays black until the GPU has drawn the window (`GPU_DREW`).
pub struct IntroLayer {
    pub intro: anime_intro::Intro,
    pub armed: bool,
    /// The settings said play: the film starts once the GPU draws the window.
    pub wanted: bool,
    /// The first poll (not `setup`: a cold start can take seconds to show its first frame).
    pub born: Option<Instant>,
}

/// How long the black intro layer waits for settings before giving up and showing the app.
const INTRO_DECIDE: Duration = Duration::from_millis(1500);

/// Set when the GPU first presents the window. A window opens on the CPU and the GPU takes over
/// once it's made (a fraction of a second warm, seconds cold); a film already playing when it
/// does hitched mid-animation, so the intro starts, still on black, once the GPU draws.
pub static GPU_DREW: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// The longest the intro waits for the GPU (from the first poll) before playing on the CPU.
const INTRO_GPU_WAIT: Duration = Duration::from_millis(2000);

/// The intro's score: shipped in `assets/` beside the exe (or next to it, or in a macOS bundle's
/// `Resources/`), else the dev copy: the crate's `assets/` under `cargo run` (which sets
/// `CARGO_MANIFEST_DIR` at run time), or the build path in debug builds only, so a release exe
/// carries no build path.
fn score_path() -> Option<PathBuf> {
    let mut candidates = Vec::new();
    if let Some(dir) = std::env::current_exe().ok().and_then(|e| e.parent().map(|d| d.to_path_buf())) {
        candidates.push(dir.join("assets").join("eclipse-score.wav"));
        candidates.push(dir.join("eclipse-score.wav"));
        candidates.push(dir.join("..").join("Resources").join("assets").join("eclipse-score.wav"));
    }
    if let Some(dir) = std::env::var_os("CARGO_MANIFEST_DIR") {
        candidates.push(PathBuf::from(dir).join("assets").join("eclipse-score.wav"));
    }
    #[cfg(debug_assertions)]
    candidates.push(PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/assets/eclipse-score.wav")));
    candidates.into_iter().find(|p| p.is_file())
}

/// Which element a details poster flew from, so it flies back to the same place.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Origin {
    Wall,
    Hero,
}

/// A season tab on the details page.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
pub enum Tab {
    Season(i64),
    OpEd,
}

// ------------------------------------------------------------------------------------ model --

/// What a poster on the wall needs.
#[derive(Clone)]
pub struct Title {
    pub id: i64,
    pub name: String,
    /// Lower-cased name, for the search filter.
    pub lower: String,
    pub art: Option<String>,
    /// The engine's cache-busting art URL: it changes when the poster file does.
    pub art_ver: String,
    /// AniList banner art (wide key art), and its cache-busting URL.
    pub banner: Option<String>,
    pub banner_ver: String,
    pub episodes: i64,
    pub watched_n: i64,
    /// The regular episodes (no specials), and how many are watched.
    pub main_n: i64,
    pub main_watched: i64,
    /// The title-level "Watched" flag (what the Watched wall lists).
    pub watched: bool,
    pub favorites: i64,
    /// A season of it is still airing (AniList, as last checked).
    pub airing: bool,
    /// The episode count its finale played at (`None`: never, or reset since).
    pub celebrated_at: Option<i64>,
    /// Episodes missing inside the seasons it has (the episode tracker's counts).
    pub missing: i64,
    /// Kept off the Missing wall ("Don't list in Missing").
    pub missing_hidden: bool,
}

impl Title {
    pub fn done(&self) -> bool {
        self.watched || (self.episodes > 0 && self.watched_n >= self.episodes)
    }

    /// The series is finished, for its finale: every regular episode watched (specials are
    /// extras), or every episode when it has only specials, or the title marked Watched.
    pub fn finished(&self) -> bool {
        if self.main_n > 0 { self.watched || self.main_watched >= self.main_n } else { self.done() }
    }

    /// It belongs on the Missing wall: episodes missing, and not kept off it.
    pub fn listed_missing(&self) -> bool {
        self.missing > 0 && !self.missing_hidden
    }

    /// The episodes finishing it took.
    pub fn finale_count(&self) -> i64 {
        if self.main_n > 0 { self.main_n } else { self.episodes }
    }

    /// Its finale is due: finished, not still airing, and not celebrated yet at this size. A
    /// show celebrates once; again only after "Mark unwatched" resets it, or a new season grows
    /// it and that is finished too.
    pub fn celebration_due(&self) -> bool {
        self.finished() && self.episodes > 0 && !self.airing && self.celebrated_at.is_none_or(|n| self.finale_count() > n)
    }
}

/// What a Continue Watching card needs.
#[derive(Clone)]
pub struct ContinueItem {
    pub episode: i64,
    pub title: i64,
    pub name: String,
    pub season: i64,
    pub number: String,
    pub position_ms: i64,
    pub duration_ms: i64,
    pub thumb: Option<String>,
    /// The video file (the player starts loading it on the press).
    pub path: String,
    /// The episode's own title, when the file name carries one ("A Kettle on the Night Ferry").
    pub ep_title: Option<String>,
}

/// An open title, with its tabs worked out once.
pub struct Detail {
    pub t: TitleDetail,
    pub tabs: Vec<Tab>,
}

pub struct Toast {
    pub id: u64,
    pub text: String,
    pub error: bool,
    /// Set by `poll` on the toast's first frame (the clock lives there).
    pub due: Option<f64>,
    /// A bulk change's toast: its Undo button puts this back.
    pub undo: Option<anime_core::WatchSnapshot>,
}

/// State a headless `--scene` asks `setup` to prepare once the library has loaded.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Boot {
    None,
    Hover,
    Details,
    Menu,
    /// Details with "Match & folders" open, once its match, search and folders have answered.
    Fix,
    Search,
    Toast,
    EmptyWatched,
    /// The series-complete finale over Home (ANIMERUNE_SCENE_TITLE, else the hero's title).
    Finale,
}

/// The card the pointer rests on lights the page behind it in its own colours (`ambient`'s
/// Ambilight). Hover handlers that can't reach `App` write the cells; `glance_poll` decides.
pub struct Glance {
    /// The card under the pointer, and since when.
    pub hover: Rc<Cell<Option<(Spot, Instant)>>>,
    /// When the pointer last left one.
    pub left: Rc<Cell<Option<Instant>>>,
    /// The card whose light is up.
    pub shown: Option<Spot>,
    /// Each hovered poster's light (`ambient::Light`), read once from its file on a thread as
    /// the pointer arrives, so it's ready before the glow fades in.
    pub palettes: HashMap<i64, crate::components::ambient::Light>,
    reading: std::collections::HashSet<i64>,
    read_tx: std::sync::mpsc::Sender<(i64, crate::components::ambient::Light)>,
    read_rx: std::sync::mpsc::Receiver<(i64, crate::components::ambient::Light)>,
    /// The one reader thread's queue (started with the first poster).
    /// (id, poster file, wanted now: jumps the queue)
    ask: Option<std::sync::mpsc::Sender<(i64, String, bool)>>,
    /// The lights on the page: the shown one at full, the ones it replaced fading out. A light
    /// stays mounted while it fades (a `Live`, not an exit transition a later commit could cut
    /// short) and goes once dark.
    pub lit: Vec<Lit>,
}

/// A card a title shows on: the same show can sit on the wall and in Continue Watching at
/// once, and its light belongs to the one the pointer is on.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Spot {
    pub title: i64,
    pub shelf: Shelf,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Shelf {
    /// A poster on a wall (Home's library, Watched, Favorites).
    Wall,
    /// A Continue Watching card on Home.
    Continue,
    /// A card in the open Continue Watching dock.
    Dock,
}

/// One card's light on the page (its glow, its backdrop, the nav pill's tint).
pub struct Lit {
    pub spot: Spot,
    /// 0 → 1 as it comes alive, back to 0 as it fades; bound smoothed, both ways on one curve.
    pub fade: Live<f32>,
    /// A touch smaller while dark: it swells gently out of its card and sinks back.
    pub size: Live<f32>,
    off: Option<Instant>,
    /// It mounts dark and is raised a moment later, once its glow is on the page (a value set
    /// before its element mounts would land at once instead of rising).
    raised: bool,
    born: Instant,
}

/// How long a new light waits, mounted and dark, before it rises.
const LIT_MOUNT: Duration = Duration::from_millis(40);
/// A dark light's size: small enough to read as swelling out of the card, not so small its
/// edge outruns its fade.
const LIT_DARK_SIZE: f32 = 0.96;

/// How long a light takes to fade out before it leaves the page.
const LIT_GONE: Duration = Duration::from_millis(1100);

impl Default for Glance {
    fn default() -> Self {
        let (read_tx, read_rx) = std::sync::mpsc::channel();
        Glance { hover: Default::default(), left: Default::default(), shown: None, palettes: HashMap::new(), reading: Default::default(), read_tx, read_rx, ask: None, lit: Vec::new() }
    }
}

/// A poster file's light, decoded small (off the UI thread).
fn read_palette(path: &str) -> Option<crate::components::ambient::Light> {
    let img = image::open(path).ok()?.thumbnail(72, 108).to_rgba8();
    Some(crate::components::ambient::light(img.as_raw(), img.width(), img.height()))
}

/// How long the pointer rests on a poster before it lights (sweeping across the wall lights
/// nothing), and how long a light holds once the pointer leaves (only enough to ride out a
/// flicker at the card's edge: the leaving starts its fade, so moving on, the old light goes
/// down first and the new one comes up after).
const GLANCE_AFTER: Duration = Duration::from_millis(500);
const GLANCE_LINGER: Duration = Duration::from_millis(80);

/// A hover handler's half of the glance: `spot` is under the pointer (`on`) or no longer.
pub fn glance_hover(hover: &Cell<Option<(Spot, Instant)>>, left: &Cell<Option<Instant>>, spot: Spot, on: bool, tx: &mut Tx) {
    let now = Instant::now();
    if on {
        if hover.get().is_none_or(|(h, _)| h != spot) {
            hover.set(Some((spot, now)));
            // the light it left starts down now, not once this one is due
            tx.wake_after(Duration::ZERO);
        }
        left.set(None);
        tx.wake_after(GLANCE_AFTER);
    } else if hover.get().is_some_and(|(h, _)| h == spot) {
        hover.set(None);
        left.set(Some(now));
        tx.wake_after(GLANCE_LINGER);
    }
}

/// The room's light follows a resting pointer: true when the art it wears changed.
fn glance_poll(s: &mut App, tx: &mut Tx) -> bool {
    let g = &mut s.glance;
    let now = Instant::now();
    let want = match (g.hover.get(), g.left.get()) {
        (Some((id, since)), _) => {
            let age = now.saturating_duration_since(since);
            // a light still up (or still fading) comes straight back; a new one waits for the
            // pointer to rest, while the last one goes down first
            if age >= GLANCE_AFTER || g.lit.iter().any(|l| l.spot == id) {
                Some(id)
            } else {
                tx.wake_after(GLANCE_AFTER - age);
                None
            }
        }
        (None, Some(at)) if g.shown.is_some() => {
            let age = now.saturating_duration_since(at);
            if age >= GLANCE_LINGER {
                None
            } else {
                tx.wake_after(GLANCE_LINGER - age);
                g.shown
            }
        }
        _ => None,
    };
    let moved = want != g.shown;
    g.shown = want;
    let mut rebuild = false;
    // the lights: the shown one up, the rest fading; a new one mounts dark (and rises below),
    // a dark one leaves
    if moved {
        for l in &mut s.glance.lit {
            if Some(l.spot) == want {
                if l.raised {
                    l.fade.set(1.0);
                    l.size.set(1.0);
                }
                l.off = None;
            } else if l.off.is_none() {
                l.fade.set(0.0);
                l.size.set(LIT_DARK_SIZE);
                l.off = Some(now);
            }
        }
        if let Some(spot) = want
            && !s.glance.lit.iter().any(|l| l.spot == spot)
        {
            s.glance.lit.push(Lit { spot, fade: Live::new(0.0), size: Live::new(LIT_DARK_SIZE), off: None, raised: false, born: now });
            rebuild = true;
            tx.wake_after(LIT_MOUNT);
        }
    }
    let before = s.glance.lit.len();
    s.glance.lit.retain(|l| l.off.is_none_or(|t| now.saturating_duration_since(t) < LIT_GONE));
    rebuild |= s.glance.lit.len() != before;
    if let Some(t) = s.glance.lit.iter().filter_map(|l| l.off).min() {
        tx.wake_after(LIT_GONE.saturating_sub(now.saturating_duration_since(t)) + Duration::from_millis(20));
    }
    // every poster on screen has its light read ahead, on one reader thread, so a glance never
    // waits for it; the page rebuilds once a batch is in (the cards bake their outline's colour
    // in), or at once for the light it needs now
    let hovered = s.glance.hover.get().map(|(spot, _)| spot.title);
    let want = want.map(|spot| spot.title);
    let mut arrived = false;
    while let Ok((id, pal)) = s.glance.read_rx.try_recv() {
        s.glance.reading.remove(&id);
        s.glance.palettes.insert(id, pal);
        // its glow mounts only now: give it a moment before it rises
        for l in s.glance.lit.iter_mut().filter(|l| l.spot.title == id && !l.raised) {
            l.born = now;
            tx.wake_after(LIT_MOUNT);
        }
        arrived = true;
        rebuild |= Some(id) == want || Some(id) == hovered;
    }
    let urgent: Vec<i64> = hovered.into_iter().chain(want).collect();
    let mut todo: Vec<i64> = urgent.clone();
    todo.extend(s.posters.keys().copied());
    for id in todo {
        if s.glance.palettes.contains_key(&id) || s.glance.reading.contains(&id) {
            continue;
        }
        let Some(path) = s.title(id).and_then(|t| t.art.clone()) else { continue };
        let ask = s.glance.ask.get_or_insert_with(|| {
            let (ask, asked) = std::sync::mpsc::channel::<(i64, String, bool)>();
            let (out, waker) = (s.glance.read_tx.clone(), s.waker.clone());
            // read ahead gently (a pause after each, so launch isn't crowded); the poster
            // being looked at goes first
            std::thread::Builder::new().name("poster-light".into()).spawn(move || {
                let mut queue: std::collections::VecDeque<(i64, String, bool)> = Default::default();
                loop {
                    if queue.is_empty() {
                        match asked.recv() {
                            Ok(job) => queue.push_back(job),
                            Err(_) => return,
                        }
                    }
                    queue.extend(asked.try_iter());
                    let at = queue.iter().position(|j| j.2).unwrap_or(0);
                    let Some((id, path, now)) = queue.remove(at) else { continue };
                    if let Some(pal) = read_palette(&path) {
                        let _ = out.send((id, pal));
                        if let Some(w) = &waker {
                            w();
                        }
                    }
                    if !now {
                        std::thread::sleep(Duration::from_millis(12));
                    }
                }
            }).ok();
            ask
        });
        if ask.send((id, path, urgent.contains(&id))).is_ok() {
            s.glance.reading.insert(id);
        }
    }
    // (not while a light is up: a rebuild then could catch its animation mid-stride; the
    // one when it goes takes the batch in)
    rebuild |= arrived && s.glance.reading.is_empty() && s.glance.lit.is_empty();
    // a new light, mounted dark a moment ago with its colours in, rises
    let g = &mut s.glance;
    for l in g.lit.iter_mut().filter(|l| !l.raised && l.off.is_none()) {
        if !g.palettes.contains_key(&l.spot.title) {
            continue;
        }
        let age = now.saturating_duration_since(l.born);
        if age >= LIT_MOUNT {
            l.fade.set(1.0);
            l.size.set(1.0);
            l.raised = true;
        } else {
            tx.wake_after(LIT_MOUNT - age);
        }
    }
    if !rebuild {
        return false;
    }
    // a light's entrance is a transition: a commit from poll would land it at once
    tx.animated();
    true
}

/// A series just finished: its poster, an eclipse closing round it and its name, once the
/// player has gone (`components::finale`).
pub struct Finale {
    pub title: i64,
    pub name: String,
    pub episodes: i64,
    /// The clock it starts at (set on the first poll off the player, a beat later).
    pub start: Option<f64>,
    /// Seconds since `start` (negative: not yet).
    pub t: f32,
    /// When the player first offered "Finish series", and whether that card has tucked away
    /// (it shows `FINISH_SHOWN`, then only while the player's controls do).
    pub offered: Option<Instant>,
    pub tucked: bool,
}

/// How long "Finish series" stays before it tucks away, clear of a scene after the credits.
const FINISH_SHOWN: Duration = Duration::from_secs(10);

/// The pause between leaving the player and the finale, so the page settles first.
const FINALE_DELAY: f64 = 0.7;

/// Queues `t`'s finale (from `start` on the clock, else a beat after the player closes) and
/// loads its poster.
/// A real finish's finale: queued, and remembered so it plays once per show.
fn celebrate(s: &mut App, t: &Title) {
    let n = t.finale_count();
    if let Some(x) = s.titles.iter_mut().find(|x| x.id == t.id) {
        x.celebrated_at = Some(n);
    }
    s.send(Req::SetCelebrated { title: t.id, episodes: n });
    start_finale(s, t, None);
    s.watching = None;
}

fn start_finale(s: &mut App, t: &Title, start: Option<f64>) {
    s.finale = Some(Finale { title: t.id, name: t.name.clone(), episodes: t.finale_count(), start, t: -1.0, offered: None, tucked: false });
    if let Some(cache) = &s.cache {
        load_poster(cache, &mut s.posters, t);
    }
}

pub struct App {
    pub store: Option<Store>,
    pub ready: bool,
    pub error: Option<String>,
    pub titles: Vec<Title>,
    /// Bumped on every library refresh (virtual list versions key on it).
    pub titles_rev: u64,
    pub cont: Vec<ContinueItem>,
    pub cont_loaded: bool,
    pub scan: Option<ScanStatusInfo>,
    /// Titles in the library when the current scan started (the ring's 100 %).
    pub scan_base: i64,
    pub settings: Option<Settings>,
    pub info: Option<AppInfo>,

    pub screen: Screen,
    /// Where Back from Details goes.
    pub back: Screen,
    pub overlay: Option<Overlay>,
    /// The library couldn't open (another instance holds it): the whole window says so.
    pub fatal: Option<String>,

    /// The mpv core and its surface; created off-thread at launch.
    pub engine: Engine,
    /// The player screen's state.
    pub play: Play,
    /// What the pointer and focus rest on, and the file preloaded for it.
    pub warm: Warm,
    /// Full-window stills of the episodes the player loads (its loading picture).
    pub stills: HashMap<i64, (String, Image)>,
    /// The persisted player volume (0–130), once read.
    pub volume: Option<i64>,
    /// Shutdown already ran.
    pub down: bool,
    pub waker: Option<Waker>,

    pub detail: Option<Detail>,
    pub tab: Option<Tab>,
    pub fav_only: bool,
    pub menu_open: bool,
    /// The details page shows the whole synopsis ("More"), not its first three lines.
    pub about_open: bool,
    /// "Match & folders" (see `screens::fix`), open over the details page.
    pub fix: Option<crate::screens::fix::Fix>,
    /// The panel's AniList search field.
    pub fix_query: TextEdit,
    /// The panel's small AniList covers, by AniList id.
    pub match_thumbs: HashMap<i64, (String, Image)>,
    /// Scroll the chosen season tab into view on the next poll (it may sit off the strip).
    pub reveal_tab: bool,
    /// The season tab strip (Details).
    pub tabs: crate::components::strip::Strip,
    /// Home's Continue Watching row.
    pub cont_strip: crate::components::strip::Strip,
    /// The open Continue dock's row.
    pub dock_strip: crate::components::strip::Strip,
    /// Home has scrolled past the hero: the Continue dock shows (when the setting is on).
    pub sticky_shown: bool,
    /// The Continue dock is open on every episode in progress.
    pub dock_open: bool,
    /// The Home Continue carousel's height (0 until laid out): the dock waits until it has gone.
    pub cont_h: f32,
    pub origin: Origin,

    pub search: TextEdit,
    pub last_query: String,

    pub cache: Option<ImageCache>,
    /// Loaded pictures by owner id, with the key they came from (a new key reloads).
    pub posters: HashMap<i64, (String, Image)>,
    pub thumbs: HashMap<i64, (String, Image)>,
    pub ep_thumbs: HashMap<i64, (String, Image)>,
    /// Banner art by title id (the Home hero and its atmosphere).
    pub banners: HashMap<i64, (String, Image)>,
    /// A poster's hover lift, driven without re-running the view.
    pub lifts: HashMap<i64, Live<f32>>,
    /// A poster's light sweep: the band's offset, sent to the far side on each hover.
    pub sheens: HashMap<i64, Live<[f32; 2]>>,
    /// The Home hero's art: its parallax under the scroll, and its slow drift (scale).
    pub hero_par: Live<[f32; 2]>,
    pub hero_drift: Live<f32>,
    /// The hero's art has drifted in for this showing of Home.
    pub drift_on: bool,
    /// The way the season list slides on a tab change (+1: the new tab is to the right).
    pub tab_dir: f32,
    /// A pressed tab, applied a frame later, once the old list has learnt which way to leave.
    pub tab_next: Option<Tab>,
    /// The system asks for reduced motion (the view reads it; poll follows it here).
    pub reduced: Cell<bool>,
    /// Frames left in which wall posters carry no shared-element id (a wall-to-wall switch).
    pub wall_switch: u8,
    /// Tab to tab, the pages push past each other the way the nav pill moves: -1 left, 1 right,
    /// 0 a plain crossfade (anything else). The press sets it and `nav_next`; the next poll lands
    /// the screen, once the old page has re-rendered with the way it leaves.
    pub nav_dir: f32,
    pub nav_next: Option<Screen>,
    /// Polls until `nav_dir` falls back to 0, after a push has started.
    pub nav_settle: u8,

    /// Saved scroll offsets of Home, Watched, Favorites and Missing, followed live while they
    /// scroll.
    pub scrolls: [Rc<Cell<f32>>; 4],
    pub toasts: Vec<Toast>,
    pub toast_seq: u64,
    pub pending_copy: Option<String>,

    pub boot: Boot,
    pub glance: Glance,
    /// The title whose episodes were last played: when it turns fully watched, its finale plays.
    pub watching: Option<i64>,
    pub finale: Option<Finale>,
    /// Scenes only: draw this poster as hovered.
    pub preview_hover: Option<i64>,
    pub force_empty: bool,
}

pub fn state() -> App {
    let search = TextEdit::new("");
    App {
        store: None,
        ready: false,
        error: None,
        titles: Vec::new(),
        titles_rev: 0,
        cont: Vec::new(),
        cont_loaded: false,
        scan: None,
        scan_base: 0,
        settings: None,
        info: None,
        screen: Screen::Home,
        back: Screen::Home,
        overlay: None,
        fatal: None,
        engine: Engine::new(),
        play: Play::new(),
        warm: Warm::default(),
        stills: HashMap::new(),
        volume: None,
        down: false,
        waker: None,
        detail: None,
        tab: None,
        fav_only: false,
        menu_open: false,
        about_open: false,
        fix: None,
        fix_query: TextEdit::new(""),
        match_thumbs: HashMap::new(),
        reveal_tab: false,
        tabs: Default::default(),
        cont_strip: Default::default(),
        dock_strip: Default::default(),
        sticky_shown: false,
        dock_open: false,
        cont_h: 0.0,
        origin: Origin::Wall,
        search,
        last_query: String::new(),
        cache: None,
        posters: HashMap::new(),
        thumbs: HashMap::new(),
        ep_thumbs: HashMap::new(),
        banners: HashMap::new(),
        lifts: HashMap::new(),
        sheens: HashMap::new(),
        hero_par: Live::new([0.0, 0.0]),
        hero_drift: Live::new(1.0),
        drift_on: false,
        tab_dir: 1.0,
        tab_next: None,
        reduced: Cell::new(false),
        wall_switch: 0,
        nav_dir: 0.0,
        nav_next: None,
        nav_settle: 0,
        scrolls: Default::default(),
        toasts: Vec::new(),
        toast_seq: 0,
        pending_copy: None,
        boot: Boot::None,
        glance: Glance::default(),
        watching: None,
        finale: None,
        preview_hover: None,
        force_empty: false,
    }
}

impl App {
    pub fn send(&self, r: Req) {
        if let Some(st) = &self.store {
            st.send(r);
        }
    }
    pub fn toast(&mut self, text: impl Into<String>) {
        self.push_toast(text.into(), false);
    }
    pub fn toast_error(&mut self, text: impl Into<String>) {
        self.push_toast(text.into(), true);
    }
    /// A toast with an Undo button that puts `snap` back.
    pub fn toast_undo(&mut self, text: String, snap: anime_core::WatchSnapshot) {
        self.push_toast(text, false);
        if let Some(t) = self.toasts.last_mut() {
            t.undo = Some(snap);
        }
    }
    /// The Undo button of toast `id`: its change is put back, and the toast goes.
    pub fn undo_toast(&mut self, id: u64) {
        if let Some(i) = self.toasts.iter().position(|t| t.id == id)
            && let Some(snap) = self.toasts.remove(i).undo
        {
            // putting a finished show back finishes nothing: no finale for it
            if self.watching == Some(snap.title_id) {
                self.watching = None;
            }
            self.send(Req::RestoreWatch(snap));
        }
    }
    fn push_toast(&mut self, text: String, error: bool) {
        self.toast_seq += 1;
        self.toasts.push(Toast { id: self.toast_seq, text, error, due: None, undo: None });
        // at most three on screen; the oldest leaves first
        while self.toasts.len() > 3 {
            self.toasts.remove(0);
        }
    }
    pub fn query(&self) -> String {
        self.search.text.trim().to_lowercase()
    }
    pub fn title(&self, id: i64) -> Option<&Title> {
        self.titles.iter().find(|t| t.id == id)
    }
    /// The hero poster carries the matched id only when the details page was opened from it.
    pub fn hero_owns(&self, id: i64) -> bool {
        self.origin == Origin::Hero && self.query().is_empty() && self.cont.first().is_some_and(|c| c.title == id)
    }
    /// The wall's titles for a screen, filtered by the search, as indices into `titles`.
    pub fn wall_ids(&self, screen: Screen) -> Vec<usize> {
        if self.force_empty && screen != Screen::Home {
            return Vec::new();
        }
        let q = self.query();
        let mut ids: Vec<usize> = (0..self.titles.len())
            .filter(|&i| {
                let t = &self.titles[i];
                let keep = match screen {
                    Screen::Watched => t.watched,
                    Screen::Favorites => t.favorites > 0,
                    Screen::Missing => t.listed_missing(),
                    _ => true,
                };
                keep && (q.is_empty() || t.lower.contains(&q))
            })
            .collect();
        if screen == Screen::Favorites {
            // the old app's order: most-loved first
            ids.sort_by(|a, b| self.titles[*b].favorites.cmp(&self.titles[*a].favorites));
        }
        if screen == Screen::Missing {
            // as Favorites: the biggest gaps first (a stable sort: by name within a count)
            ids.sort_by(|a, b| self.titles[*b].missing.cmp(&self.titles[*a].missing));
        }
        ids
    }
    pub fn save(&mut self, patch: SettingsPatch, msg: &str) {
        self.send(Req::SaveSettings(patch, msg.to_string()));
    }
}

// ------------------------------------------------------------------------------- navigation --

/// Moves to a top-level screen, restoring a wall's scroll position.
pub fn go(s: &mut App, to: Screen, tx: &mut Tx) {
    if s.screen == to {
        // a second press on the current tab glides back to the top
        if to.is_wall() {
            tx.scroll_to_with(to.scroll_key(), 0.0, 0.0, rune::tok::motion::GLIDE);
        }
        return;
    }
    if matches!(s.screen, Screen::Details(_)) {
        s.send(Req::CloseTitle);
    }
    s.menu_open = false;
    s.glance.shown = None;
    for l in &mut s.glance.lit {
        l.fade.set(0.0);
        l.size.set(LIT_DARK_SIZE);
        l.off.get_or_insert_with(Instant::now);
    }
    crate::screens::fix::close(s);
    if let (Some(a), Some(b)) = (s.screen.tab_order(), to.tab_order())
        && !s.reduced.get()
    {
        // tab to tab: the page follows the pill, landing on the next poll (see `nav_dir`)
        s.nav_dir = if b > a { 1.0 } else { -1.0 };
        s.nav_next = Some(to);
        return;
    }
    arrive(s, to, tx);
}

/// The second half of `go`: the screen changes.
fn arrive(s: &mut App, to: Screen, tx: &mut Tx) {
    if to.is_wall() && s.screen.tab_order().is_some() {
        // wall to wall: the new wall cascades in on its own; its posters fly only to and from
        // the details page (a poster on both walls would fly across the window)
        s.wall_switch = 2;
    }
    s.screen = to;
    if to == Screen::Settings {
        s.send(Req::Settings);
        s.send(Req::AppInfo);
    }
    restore_scroll(s, to, tx);
}

pub fn restore_scroll(s: &App, to: Screen, tx: &mut Tx) {
    if let Some(i) = to.wall_index() {
        let y = s.scrolls[i].get();
        if y > 0.0 {
            tx.scroll_to_instant(to.scroll_key(), 0.0, y);
        }
    }
}

/// Opens a title's details; the poster flies there from `origin`.
pub fn open_title(s: &mut App, id: i64, origin: Origin, tx: &mut Tx) {
    if !matches!(s.screen, Screen::Details(_)) {
        s.back = s.screen;
    }
    s.origin = origin;
    s.fav_only = s.back == Screen::Favorites;
    s.menu_open = false;
    if s.detail.as_ref().is_none_or(|d| d.t.id != id) {
        s.detail = None;
        s.tab = None;
        s.about_open = false;
    }
    // the details hero shows this poster at once, whether or not the wall had loaded it
    if let (Some(cache), Some(t)) = (&s.cache, s.titles.iter().find(|t| t.id == id)) {
        load_poster(cache, &mut s.posters, t);
    }
    s.screen = Screen::Details(id);
    s.send(Req::Title(id));
    // the pressed card is about to unmount; don't let focus wander into the search field
    if !tx.by_keys() {
        tx.blur();
    }
}

/// Back from Details to where it was opened (the poster flies home).
pub fn back(s: &mut App, tx: &mut Tx) {
    let to = s.back;
    go(s, to, tx);
    if !tx.by_keys() {
        tx.blur();
    }
}

/// Every Play / Resume in the app lands here: the player screen opens at once (the episode's
/// picture flies into it), mpv starts opening the file on this very press when the screen knows
/// it, and the store starts the session in parallel.
pub fn play_episode(s: &mut App, episode_id: i64, tx: &mut Tx) {
    let hint = play_hint(s, episode_id);
    s.watching = s.cont.iter().find(|c| c.episode == episode_id).map(|c| c.title).or_else(|| {
        s.detail.as_ref().filter(|d| d.t.episodes.iter().any(|e| e.id == episode_id)).map(|d| d.t.id)
    });
    playback::start(s, episode_id, hint);
    if s.play.warm {
        // the episode is already playing on the surface: cut straight to it. A crossfade drew the
        // page fading out over the video, a dark dip then a slow reveal of what was already there
        tx.instant();
    }
}

/// The file and resume point the press already knows (from the open title or Continue), so mpv
/// needn't wait for the store. The store's answer still decides: a different file or resume point
/// loads again.
pub fn play_hint(s: &App, episode_id: i64) -> Option<(String, i64)> {
    let trigger = s.settings.as_ref().map_or(30, |x| x.resume_trigger_sec).max(0) * 1000;
    // the open Details page is fresh; a Details page left behind isn't refetched (Continue is),
    // so off its own screen the Continue entry wins and a stale detail is only the fallback
    let from_detail = || {
        s.detail
            .as_ref()
            .and_then(|d| d.t.episodes.iter().find(|e| e.id == episode_id))
            .filter(|e| !e.missing)
            .map(|e| (e.file_path.clone(), if e.watched { 0 } else { e.position_ms }))
    };
    let from_cont = || s.cont.iter().find(|c| c.episode == episode_id).map(|c| (c.path.clone(), c.position_ms));
    let on_detail = s.detail.as_ref().is_some_and(|d| s.screen == Screen::Details(d.t.id));
    let found = if on_detail { from_detail().or_else(from_cont) } else { from_cont().or_else(from_detail) }?;
    let (path, pos) = found;
    if path.is_empty() {
        return None;
    }
    Some((path, if pos >= trigger && pos > 0 { pos } else { 0 }))
}

/// The best picture already loaded for an episode (the player's still while it loads).
/// The sharpest one that has decoded wins, so a still never shows black while a bigger copy loads.
pub fn episode_picture(s: &App, episode_id: i64) -> Option<&Image> {
    let all = [s.stills.get(&episode_id), s.thumbs.get(&episode_id), s.ep_thumbs.get(&episode_id)];
    let mut any = all.iter().flatten().map(|(_, i)| i);
    all.iter().flatten().map(|(_, i)| i).find(|i| i.is_ready() && i.error().is_none()).or_else(|| any.next())
}

// ------------------------------------------------------------------------------ episodes --

pub fn is_oped(e: &Episode) -> bool {
    e.kind.as_deref() == Some("oped")
}

/// The "Skip filler and recap episodes" setting (off until the settings load).
pub fn skips_filler(s: &App) -> bool {
    s.settings.as_ref().is_some_and(|st| st.skip_filler)
}

pub fn num(n: f64) -> String {
    anime_core::format_episode_number(n)
}

/// "S3 · E12" when a title has several seasons, else the plain label.
pub fn ep_label_long(e: &Episode, seasons: bool) -> String {
    if seasons && e.season > 0 && !is_oped(e) { format!("S{} · {}", e.season, ep_label(e)) } else { ep_label(e) }
}

/// "E12", "E21–22", "SP 3", "OP/ED".
pub fn ep_label(e: &Episode) -> String {
    if is_oped(e) {
        return "OP/ED".into();
    }
    let n = match e.episode_end {
        Some(end) if end > e.episode_number => format!("{}–{}", num(e.episode_number), num(end)),
        _ => num(e.episode_number),
    };
    if e.season == 0 { format!("SP {n}") } else { format!("E{n}") }
}

/// Missing episode numbers named compactly: runs joined ("E9, E12–13"), cut off with "…" past
/// `max` entries.
pub fn missing_label(numbers: &[i64], max: usize) -> String {
    let mut runs: Vec<(i64, i64)> = Vec::new();
    for &n in numbers {
        match runs.last_mut() {
            Some((_, hi)) if n == *hi + 1 => *hi = n,
            _ => runs.push((n, n)),
        }
    }
    let mut parts: Vec<String> = runs
        .iter()
        .take(max)
        .map(|&(lo, hi)| if lo == hi { format!("E{lo}") } else { format!("E{lo}–{hi}") })
        .collect();
    if runs.len() > max {
        parts.push("…".into());
    }
    parts.join(", ")
}

/// The episode's title for display (anime-core's `display_title`: no series, number or release
/// tags; "Episode N" when the file name carries no title).
pub fn ep_title(e: &Episode) -> String {
    e.display_title.clone()
}

/// Whether a display title is the episode's own, not a fallback ("Episode N", "Episodes 21–22",
/// "Special N", "Opening / Ending"). `end` is the episode's `episode_end`.
pub fn is_titled(display: &str, season: i64, number: f64, end: Option<f64>) -> bool {
    display != anime_core::fallback_title(season, number, end, None) && display != anime_core::fallback_title(season, number, end, Some("oped"))
}

/// Season tabs: each regular season in order, then OVA / Specials, then extras folders that have
/// tabs of their own (Other, Trailers…), then OP/ED when there are any.
pub fn tabs_of(t: &TitleDetail) -> Vec<Tab> {
    let mut seasons: Vec<i64> = t.episodes.iter().filter(|e| !is_oped(e)).map(|e| e.season).collect();
    seasons.sort_by_key(|&n| (season_rank(t, n), n));
    seasons.dedup();
    let mut tabs: Vec<Tab> = seasons.into_iter().map(Tab::Season).collect();
    if t.episodes.iter().any(is_oped) {
        tabs.push(Tab::OpEd);
    }
    tabs
}

/// Where a season's tab sorts: 0 a real season, 1 OVA / Specials, 2 an extras folder the scanner
/// gave a slot of its own because Specials already held slot 0 (its label is the folder's name).
fn season_rank(t: &TitleDetail, n: i64) -> u8 {
    if n == 0 {
        return 1;
    }
    match t.season_labels.get(&n.to_string()) {
        Some(l) if anime_core::scanner::is_extras_name(l) => 2,
        _ => 0,
    }
}

/// Whether a season tab is one of the show's real seasons (not Specials, not an extras folder).
pub fn is_real_season(t: &TitleDetail, n: i64) -> bool {
    season_rank(t, n) == 0
}

pub fn tab_label(t: &TitleDetail, tab: Tab) -> String {
    match tab {
        Tab::OpEd => "OP / ED".into(),
        Tab::Season(n) => t
            .season_labels
            .get(&n.to_string())
            .map(|l| anime_core::parser::clean_season_label(l))
            .unwrap_or_else(|| if n == 0 { "OVA / Specials".into() } else { format!("Season {n}") }),
    }
}

/// The tab to open on: where you'd carry on watching, else the first real season.
pub fn default_tab(t: &TitleDetail, tabs: &[Tab]) -> Option<Tab> {
    let live = |e: &&Episode| !e.missing && !is_oped(e);
    let next = t.episodes.iter().filter(live).find(|e| !e.watched && e.position_ms > 0)
        .or_else(|| t.episodes.iter().filter(live).find(|e| !e.watched && e.season > 0));
    next.map(|e| Tab::Season(e.season))
        .filter(|x| tabs.contains(x))
        .or_else(|| tabs.iter().copied().find(|x| matches!(x, Tab::Season(n) if is_real_season(t, *n))))
        .or_else(|| tabs.first().copied())
}

/// The episodes the list shows: the favorites view, the chosen tab, or all of a one-tab title.
pub fn visible_episodes(s: &App) -> Vec<&Episode> {
    let Some(d) = &s.detail else { return Vec::new() };
    if s.fav_only {
        return d.t.episodes.iter().filter(|e| e.favorite).collect();
    }
    if d.tabs.len() <= 1 {
        return d.t.episodes.iter().collect();
    }
    match s.tab {
        Some(Tab::OpEd) => d.t.episodes.iter().filter(|e| is_oped(e)).collect(),
        Some(Tab::Season(n)) => d.t.episodes.iter().filter(|e| !is_oped(e) && e.season == n).collect(),
        None => d.t.episodes.iter().collect(),
    }
}

// ---------------------------------------------------------------------------------- images --

/// Loads (or reloads, when `key` changed) one picture into a slot.
/// An image file into `slot`, reloaded when the file changes. The key carries the file's
/// modified time, and the cache (which shares handles by path and size) gets a size nudged by
/// it: a thumbnail read while it was still being written, or rewritten later, would otherwise
/// keep its first (blank) load for as long as the app ran (a Continue card's still did).
/// Loads `path` into `slot[id]` unless it holds this file at this modification time already;
/// true when it loaded.
pub fn load_into(cache: &ImageCache, slot: &mut HashMap<i64, (String, Image)>, id: i64, path: &str, key: &str, size: f32) -> bool {
    let stamp = std::fs::metadata(path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_millis());
    let key = format!("{key}@{stamp}");
    if slot.get(&id).is_some_and(|(k, _)| *k == key) {
        return false;
    }
    let bump = (stamp % 997) as f32 * 0.001;
    slot.insert(id, (key, cache.file(path, size + bump, 2.0)));
    true
}

/// A poster, reloaded whenever the engine's art version changes. The cache shares handles by
/// path and size, and a cover swap rewrites the same file, so the version nudges the size key.
pub fn load_poster(cache: &ImageCache, slot: &mut HashMap<i64, (String, Image)>, t: &Title) -> bool {
    let Some(path) = &t.art else { return false };
    if slot.get(&t.id).is_some_and(|(k, _)| *k == t.art_ver) {
        return false;
    }
    let bump = t.art_ver.bytes().fold(0u32, |h, b| h.wrapping_mul(31).wrapping_add(b as u32)) % 997;
    slot.insert(t.id, (t.art_ver.clone(), cache.file(path, 240.0 + bump as f32 * 0.001, 2.0)));
    true
}

/// A title's banner (full resolution: banners are wide key art), reloaded when its version changes.
pub fn load_banner(cache: &ImageCache, slot: &mut HashMap<i64, (String, Image)>, t: &Title) -> bool {
    let Some(path) = &t.banner else { return false };
    if slot.get(&t.id).is_some_and(|(k, _)| *k == t.banner_ver) {
        return false;
    }
    let bump = t.banner_ver.bytes().fold(0u32, |h, b| h.wrapping_mul(31).wrapping_add(b as u32)) % 997;
    slot.insert(t.id, (t.banner_ver.clone(), cache.file(path, 1600.0 + bump as f32 * 0.001, 2.0)));
    true
}

/// The Home hero's art: the first Continue title's banner and poster.
pub fn load_hero_art(s: &mut App) {
    let Some(cache) = &s.cache else { return };
    let Some(id) = s.cont.first().map(|c| c.title) else { return };
    if let Some(t) = s.titles.iter().find(|t| t.id == id) {
        load_banner(cache, &mut s.banners, t);
        load_poster(cache, &mut s.posters, t);
    }
}

/// Loads the posters of titles `idx` (wall rows coming into view).
pub fn load_posters(s: &mut App, idx: impl IntoIterator<Item = usize>) -> bool {
    let Some(cache) = &s.cache else { return false };
    let mut any = false;
    for i in idx {
        if let Some(t) = s.titles.get(i) {
            any |= load_poster(cache, &mut s.posters, t);
        }
    }
    any
}

pub fn load_ep_thumbs(s: &mut App, ids: &[(i64, Option<String>)]) -> bool {
    let Some(cache) = &s.cache else { return false };
    let mut any = false;
    for (id, path) in ids {
        if let Some(p) = path {
            any |= load_into(cache, &mut s.ep_thumbs, *id, p, p, 320.0);
        }
    }
    any
}

// ----------------------------------------------------------------------------- store glue --

/// Applies the store's results to the state; true when something changed.
pub fn apply(s: &mut App, results: Vec<Resp>) -> bool {
    let changed = !results.is_empty();
    for r in results {
        match r {
            Resp::Ready => {
                s.ready = true;
                for r in [Req::Library, Req::Continue, Req::Settings, Req::AppInfo] {
                    s.send(r);
                }
            }
            Resp::Library(v) => {
                let was_done = s.watching.and_then(|w| s.title(w)).map(Title::finished);
                s.titles = v
                    .titles
                    .into_iter()
                    .map(|t| Title {
                        id: t.id,
                        lower: t.name.to_lowercase(),
                        name: t.name,
                        art: t.art_path,
                        art_ver: t.art_url,
                        banner: t.banner_path,
                        banner_ver: t.banner_url,
                        episodes: t.episodes_total,
                        watched_n: t.episodes_watched,
                        main_n: t.main_total,
                        main_watched: t.main_watched,
                        watched: t.watched,
                        favorites: t.favorite_count,
                        airing: t.airing,
                        celebrated_at: t.celebrated_at,
                        missing: t.missing,
                        missing_hidden: t.missing_hidden,
                    })
                    .collect();
                s.titles_rev += 1;
                // the show being watched just turned fully watched: its finale
                let finished = s.watching.and_then(|w| s.title(w)).filter(|t| t.celebration_due()).cloned();
                if was_done == Some(false)
                    && let Some(t) = finished
                {
                    celebrate(s, &t);
                }
                for t in &s.titles {
                    s.lifts.entry(t.id).or_insert_with(|| Live::new(1.0));
                    s.sheens.entry(t.id).or_insert_with(|| Live::new([0.0, 0.0]));
                }
                // posters already on screen follow cover swaps; the rest load as rows show
                if let Some(cache) = &s.cache {
                    for t in &s.titles {
                        // the open page's poster too: a title that had none (a placeholder) gets
                        // its first one from a pin or the art queue while it is on screen
                        if s.posters.contains_key(&t.id) || s.screen == Screen::Details(t.id) {
                            load_poster(cache, &mut s.posters, t);
                        }
                        if s.banners.contains_key(&t.id) {
                            load_banner(cache, &mut s.banners, t);
                        }
                    }
                }
                load_hero_art(s);
            }
            Resp::Continue(items) => {
                s.cont = items
                    .into_iter()
                    .map(|c| ContinueItem {
                        episode: c.episode_id,
                        title: c.title_id,
                        ep_title: is_titled(&c.display_title, c.season, c.episode_number, c.episode_end).then_some(c.display_title),
                        name: c.title_name,
                        season: c.season,
                        number: num(c.episode_number),
                        position_ms: c.position_ms,
                        duration_ms: c.duration_ms,
                        thumb: c.thumb_path,
                        path: c.file_path,
                    })
                    .collect();
                s.cont_loaded = true;
                if let Some(cache) = &s.cache {
                    for c in &s.cont {
                        if let Some(p) = &c.thumb {
                            load_into(cache, &mut s.thumbs, c.episode, p, p, 640.0);
                        }
                    }
                    let ids: Vec<i64> = s.cont.iter().map(|c| c.title).collect();
                    for id in ids {
                        if let Some(t) = s.titles.iter().find(|t| t.id == id) {
                            load_poster(cache, &mut s.posters, t);
                        }
                    }
                }
                load_hero_art(s);
            }
            Resp::Title(t) => {
                if s.screen == Screen::Details(t.id) {
                    let tabs = tabs_of(&t);
                    if !s.tab.is_some_and(|x| tabs.contains(&x)) {
                        s.tab = default_tab(&t, &tabs);
                        s.reveal_tab = true;
                    }
                    if s.fav_only && !t.episodes.iter().any(|e| e.favorite) {
                        s.fav_only = false;
                    }
                    s.detail = Some(Detail { t, tabs });
                    if s.ep_thumbs.len() > 600 {
                        s.ep_thumbs.clear();
                    }
                }
            }
            Resp::Settings(v) => {
                decide_intro(s, v.intro_enabled == "on");
                s.settings = Some(v);
            }
            Resp::Volume(v) => {
                s.volume = Some(v);
                if !s.play.active {
                    s.play.volume = (v as f64).min(100.0);
                }
            }
            Resp::Fatal(e) => {
                s.fatal = Some(e);
                s.overlay = None;
            }
            Resp::PlayLoad(l) => playback::on_load(s, l),
            Resp::Intro { serial, episode, intro } => playback::on_intro(s, serial, episode, intro),
            Resp::PlayFailed { serial, msg } => playback::on_failed(s, serial, msg),
            Resp::PlayEnd { serial } => playback::on_end(s, serial),
            Resp::PlayKept { serial } => playback::on_kept(s, serial),
            Resp::PlayClosed => {}
            Resp::Scan(v) => {
                let was = s.scan.as_ref().is_some_and(|x| x.running);
                if v.running && !was {
                    s.scan_base = s.titles.len() as i64;
                }
                s.scan = Some(v);
            }
            Resp::FixCurrent(id, res) => crate::screens::fix::on_current(s, id, res),
            Resp::FixFolders(id, res) => crate::screens::fix::on_folders(s, id, res),
            Resp::MatchResults { title, seq, res } => crate::screens::fix::on_results(s, title, seq, res),
            Resp::Pinned(id, res) => crate::screens::fix::on_pinned(s, id, res),
            Resp::AppInfo(i) => s.info = Some(i),
            Resp::Diagnostics(blob) => s.pending_copy = Some(blob),
            Resp::Done(msg) => s.toast(msg),
            Resp::Undoable { text, snap } => s.toast_undo(text, snap),
            Resp::Error(e) => {
                s.toast_error(e.clone());
                s.error = Some(e);
            }
        }
    }
    changed
}

/// A click or a key on the intro: fade it out now (or step aside if it hasn't begun).
pub fn skip_intro(s: &mut App) {
    if let Some(Overlay::Intro(layer)) = &mut s.overlay {
        if layer.armed {
            layer.intro.skip();
        } else {
            s.overlay = None;
        }
    }
}

/// The intro plays only when the setting says so; otherwise its black layer fades away.
fn decide_intro(s: &mut App, on: bool) {
    if let Some(Overlay::Intro(layer)) = &mut s.overlay
        && !layer.armed
    {
        if on {
            layer.wanted = true;
        } else {
            s.overlay = None;
        }
    }
}

pub fn setup(s: &mut App, waker: Waker) {
    s.cache = Some(ImageCache::new(waker.clone()));
    s.waker = Some(waker.clone());
    let headless = rune::is_headless();
    if !headless {
        s.engine.start(waker.clone());
        s.overlay = Some(Overlay::Intro(Box::new(IntroLayer {
            intro: anime_intro::Intro::with_score(score_path()),
            armed: false,
            wanted: false,
            born: None,
        })));
    }
    // a headless snapshot reads the library as it is, without starting scans or workers
    s.store = Some(Store::start(anime_core::default_data_dir(), !headless, waker));
    if headless {
        boot_headless(s);
    }
}

/// Headless only: wait for the data a scene shows, then every picture in it.
fn boot_headless(s: &mut App) {
    let deadline = Instant::now() + Duration::from_secs(40);
    let pump = |s: &mut App| {
        let r = s.store.as_ref().map(|st| st.drain()).unwrap_or_default();
        if r.is_empty() {
            std::thread::sleep(Duration::from_millis(15));
        }
        apply(s, r);
    };
    while (s.titles.is_empty() || !s.cont_loaded || s.settings.is_none() || s.info.is_none()) && Instant::now() < deadline {
        pump(s);
    }
    // ANIMERUNE_SCENE_HERO=<title id>: that title in the Home spotlight (its own Continue item,
    // or a stand-in), to look at any title's hero art
    if let Some(id) = std::env::var("ANIMERUNE_SCENE_HERO").ok().and_then(|v| v.parse::<i64>().ok()) {
        match s.cont.iter().position(|c| c.title == id) {
            Some(i) => {
                let c = s.cont.remove(i);
                s.cont.insert(0, c);
            }
            None => {
                if let Some(t) = s.title(id) {
                    let name = t.name.clone();
                    s.cont.insert(0, ContinueItem {
                        episode: 0, title: id, name, season: 1, number: "1".into(), position_ms: 600_000, duration_ms: 1_440_000,
                        thumb: None, path: String::new(), ep_title: None,
                    });
                }
            }
        }
    }
    match s.boot {
        Boot::Hover => {
            s.preview_hover = s.titles.get(2).map(|t| t.id);
            // ANIMERUNE_SCENE_GLANCE=<title id>: the room in that poster's light
            if let Some(id) = std::env::var("ANIMERUNE_SCENE_GLANCE").ok().and_then(|v| v.parse::<i64>().ok()) {
                // ANIMERUNE_SCENE_SHELF=continue: the card in Continue Watching, not the wall's
                let shelf = if std::env::var("ANIMERUNE_SCENE_SHELF").is_ok_and(|v| v == "continue") { Shelf::Continue } else { Shelf::Wall };
                s.glance.hover.set(Some((Spot { title: id, shelf }, Instant::now() - Duration::from_secs(2))));
                if let Some(t) = s.title(id).cloned()
                    && let Some(cache) = &s.cache
                {
                    load_poster(cache, &mut s.posters, &t);
                }
            }
        }
        Boot::Details | Boot::Menu | Boot::Fix => {
            // the title `ANIMERUNE_SCENE_TITLE` names (a long, multi-season show reads best), else the hero's
            let pick = std::env::var("ANIMERUNE_SCENE_TITLE").ok().and_then(|n| n.parse::<i64>().ok())
                .or_else(|| s.cont.first().map(|c| c.title));
            if let Some(id) = pick {
                s.back = Screen::Home;
                s.screen = Screen::Details(id);
                s.send(Req::Title(id));
                while s.detail.is_none() && Instant::now() < deadline {
                    pump(s);
                }
                // ANIMERUNE_SCENE_SEASON=<n>: that season's tab
                if let Some(n) = std::env::var("ANIMERUNE_SCENE_SEASON").ok().and_then(|n| n.parse::<i64>().ok())
                    && s.detail.as_ref().is_some_and(|d| d.tabs.contains(&Tab::Season(n)))
                {
                    s.tab = Some(Tab::Season(n));
                }
                if s.boot == Boot::Menu {
                    s.menu_open = true;
                }
                if s.boot == Boot::Fix {
                    crate::screens::fix::open(s, id);
                    // ANIMERUNE_SCENE_QUERY=<text>: search that instead of the folder name
                    if let Ok(q) = std::env::var("ANIMERUNE_SCENE_QUERY") {
                        s.fix_query.replace_text(q);
                        crate::screens::fix::search_now(s);
                    }
                    let ready = |s: &App| {
                        s.fix.as_ref().is_some_and(|f| !f.current_loading && !f.searching && f.folders.is_some())
                    };
                    let fix_deadline = Instant::now() + Duration::from_secs(60);
                    while !ready(s) && Instant::now() < fix_deadline {
                        pump(s);
                    }
                    // ANIMERUNE_SCENE_PICK=<n>: the n-th result picked (1-based), waiting for the confirm
                    if let Some(n) = std::env::var("ANIMERUNE_SCENE_PICK").ok().and_then(|n| n.parse::<usize>().ok())
                        && let Some(f) = &mut s.fix
                    {
                        f.picked = f.results.get(n.saturating_sub(1)).map(|m| m.anilist_id);
                    }
                }
            }
        }
        Boot::Search => s.search.replace_text("the"),
        Boot::Toast => {
            s.toast("Marked as watched");
            s.toast_error("Couldn't reach AniList — try again");
        }
        Boot::EmptyWatched => s.force_empty = true,
        Boot::Finale => {
            let pick = std::env::var("ANIMERUNE_SCENE_TITLE").ok().and_then(|n| n.parse::<i64>().ok())
                .or_else(|| s.cont.first().map(|c| c.title));
            if let Some(t) = pick.and_then(|id| s.title(id)).cloned() {
                start_finale(s, &t, Some(0.0));
            }
        }
        Boot::None => {}
    }
    s.last_query = s.search.text.clone();
    let all: Vec<usize> = (0..s.titles.len()).collect();
    load_posters(s, all);
    let eps: Vec<(i64, Option<String>)> = visible_episodes(s).iter().take(30).map(|e| (e.id, e.thumb_path.clone())).collect();
    load_ep_thumbs(s, &eps);
    load_hero_art(s);
    for (_, i) in s.posters.values().chain(s.thumbs.values()).chain(s.ep_thumbs.values()).chain(s.banners.values()).chain(s.match_thumbs.values()) {
        let _ = i.wait();
    }
}

pub fn poll(s: &mut App, clock: f64, tx: &mut Tx) -> bool {
    crate::timing::launch_marks_once();
    let r = s.store.as_ref().map(|st| st.drain()).unwrap_or_default();
    let mut changed = apply(s, r);
    changed |= playback::poll(s, tx);
    let waker = s.waker.clone();
    if let Some(Overlay::Intro(layer)) = &mut s.overlay {
        if !layer.armed {
            let born = *layer.born.get_or_insert_with(Instant::now);
            if layer.wanted {
                if GPU_DREW.load(std::sync::atomic::Ordering::Relaxed) || born.elapsed() > INTRO_GPU_WAIT {
                    crate::timing::note("intro starts");
                    layer.intro.start(waker);
                    layer.armed = true;
                    changed = true;
                    changed |= layer.intro.tick(clock, tx);
                } else {
                    tx.wake_after(Duration::from_millis(8));
                }
            } else if born.elapsed() > INTRO_DECIDE {
                s.overlay = None;
                changed = true;
            } else {
                tx.wake_after(INTRO_DECIDE.saturating_sub(born.elapsed()));
            }
        } else if layer.intro.is_finished() {
            // the frame that finished asked for instant changes; this one hands off on a spring
            s.overlay = None;
            changed = true;
        } else {
            changed |= layer.intro.tick(clock, tx);
            if layer.intro.is_finished() {
                tx.wake_after(Duration::ZERO);
            }
        }
    }
    changed |= glance_poll(s, tx);
    // "Finish series" in the player: shown a while, then tucked away until the pointer moves
    if s.screen == Screen::Player
        && s.play.end.is_none()
        && let Some(f) = &mut s.finale
    {
        let age = f.offered.get_or_insert_with(Instant::now).elapsed();
        if age < FINISH_SHOWN {
            tx.wake_after(FINISH_SHOWN - age + Duration::from_millis(50));
        } else if !f.tucked {
            f.tucked = true;
            tx.animated();
            changed = true;
        }
    }
    // the series' last episode played to its very end: its finale, not the end card. A first
    // finish queued it already (above); a series finished before but never celebrated (one
    // marked watched by hand) gets it now. Once per show: a rewatch ends on the end card
    if s.screen == Screen::Player && s.finale.is_none() && s.play.end == Some(playback::End::Last) && s.play.failed.is_none() {
        let from = match s.play.from {
            Screen::Details(id) => Some(id),
            _ => None,
        };
        if let Some(t) = s.watching.or(from).and_then(|id| s.title(id)).filter(|t| t.celebration_due()).cloned() {
            celebrate(s, &t);
        }
    }
    if s.screen == Screen::Player && s.finale.is_some() && s.play.end == Some(playback::End::Last) {
        playback::leave(s, tx);
        changed = true;
    }
    if s.screen != Screen::Player
        && let Some(f) = &mut s.finale
    {
        let start = *f.start.get_or_insert(clock + FINALE_DELAY);
        f.t = (clock - start) as f32;
        if f.t >= crate::components::finale::DURATION {
            s.finale = None;
            changed = true;
        } else if f.t < 0.0 {
            tx.wake_after(Duration::from_secs_f64(-f.t as f64));
        } else {
            // drawn from the clock each frame, as the intro is
            tx.instant();
            tx.wake_after(Duration::ZERO);
            changed = true;
        }
    }
    // typing in the search from a non-wall screen takes you to the library
    if s.search.text != s.last_query {
        s.last_query = s.search.text.clone();
        if !s.screen.is_wall() {
            go(s, Screen::Home, tx);
        }
        changed = true;
    }
    // the Fix panel counts down a pause AniList asked for, a second at a time
    if crate::screens::fix::tick(s) {
        changed = true;
    }
    if s.fix.as_ref().is_some_and(|f| f.wait_s.is_some()) {
        tx.wake_after(Duration::from_secs(1));
    }
    // toasts: stamp new ones, retire old ones, and wake for the next to leave
    let headless = rune::is_headless();
    for t in s.toasts.iter_mut().filter(|t| t.due.is_none()) {
        // an Undo stays long enough to reach for
        t.due = Some(clock + if t.undo.is_some() { 8.0 } else if t.error { 4.6 } else { 3.2 });
        changed = true;
    }
    let before = s.toasts.len();
    if !headless {
        s.toasts.retain(|t| t.due.is_none_or(|d| d > clock));
    }
    changed |= s.toasts.len() != before;
    if let Some(next) = s.toasts.iter().filter_map(|t| t.due).reduce(f64::min) {
        tx.wake_at(next);
    }
    // the strips' arrows show only where each has more to show
    let strips: &mut [&mut crate::components::strip::Strip] = match s.screen {
        Screen::Details(_) => &mut [&mut s.tabs],
        Screen::Home => &mut [&mut s.cont_strip, &mut s.dock_strip],
        _ => &mut [],
    };
    if strips.iter_mut().fold(false, |any, st| st.edges_changed() | any) {
        changed = true;
        tx.animated();
    }
    // the Continue dock: past all of Continue Watching, while the setting is on
    let sticky = s.screen == Screen::Home && s.scrolls[0].get() > crate::screens::home::dock_after(s);
    if sticky != s.sticky_shown {
        s.sticky_shown = sticky;
        // the dock always comes back closed
        s.dock_open &= sticky;
        changed = true;
        // a commit no input caused mounts at once unless asked: the bar springs in and away
        tx.animated();
    }
    if s.wall_switch > 0 {
        s.wall_switch -= 1;
        changed |= s.wall_switch == 0;
    }
    // a pressed season tab lands a frame after the press: the old list has re-rendered with
    // the way it leaves, so the two lists push past each other
    if let Some(to) = s.nav_next.take() {
        arrive(s, to, tx);
        s.nav_settle = 3;
        changed = true;
        tx.animated();
    } else if s.nav_settle > 0 {
        // the push has begun; later screen changes (a title's details, back) crossfade
        s.nav_settle -= 1;
        if s.nav_settle == 0 {
            s.nav_dir = 0.0;
            changed = true;
        }
    }
    if let Some(t) = s.tab_next.take() {
        s.tab = Some(t);
        changed = true;
        tx.animated();
    }
    // each time Home shows its hero, the art drifts slowly in, once, and comes to rest: motion
    // with a cause, and nothing redrawing while you sit on Home (a looping drift cost a sixth of
    // a core for as long as the hero was on screen)
    if s.screen == Screen::Home && s.overlay.is_none() && !s.sticky_shown && !s.reduced.get() {
        if !s.drift_on {
            s.drift_on = true;
            s.hero_drift.set(crate::screens::home::DRIFT_SCALE);
        }
    } else if std::mem::take(&mut s.drift_on) {
        // out of sight: back to rest, ready to drift in again when the hero returns
        s.hero_drift.snap(1.0);
    }
    if std::mem::take(&mut s.reveal_tab) {
        match s.tab {
            Some(Tab::Season(n)) => tx.scroll_into_view_in("tabs-scroll", format!("tab-s{n}")),
            Some(Tab::OpEd) => tx.scroll_into_view_in("tabs-scroll", "tab-oped"),
            None => {}
        }
    }
    if let Some(blob) = s.pending_copy.take() {
        tx.copy(blob);
        s.toast("Diagnostics copied to the clipboard");
        changed = true;
    }
    changed
}

#[cfg(test)]
mod tests {
    use super::missing_label;

    #[test]
    fn missing_numbers_read_as_runs_and_stop_after_a_few() {
        assert_eq!(missing_label(&[9, 12, 13], 6), "E9, E12–13");
        assert_eq!(missing_label(&[5], 6), "E5");
        assert_eq!(missing_label(&[4, 5, 6, 7, 8, 9], 6), "E4–9");
        assert_eq!(missing_label(&[1, 3, 5, 7, 9, 11], 6), "E1, E3, E5, E7, E9, E11");
        assert_eq!(missing_label(&[1, 3, 5, 7, 9, 11, 13, 14], 6), "E1, E3, E5, E7, E9, E11, …");
        assert_eq!(missing_label(&[], 6), "");
    }
}
