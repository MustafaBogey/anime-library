//! AnimeRune: the Anime Library, rebuilt natively in Rune.
//!
//! This file is the shell and the router: the window, the atmosphere, the topbar, the current
//! screen, the toast layer and the overlay slot (the launch intro), plus the keys that work
//! everywhere, the tray, single-instance and the graceful shutdown.
//!
//! ```sh
//! cargo run                                                   # the app
//! target/debug/animerune --snap home.png --size 1600x1000     # headless, live library
//! target/debug/animerune --snap d.png --scene details         # scenes: --list-scenes
//! ```

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod components;
mod data;
mod icon_art;
mod listen;
mod playback;
mod screens;
mod theme;
mod timing;

use app::{App, Boot, Overlay, Screen};
use components::ambient::{ambient, toasts};
use components::chrome::topbar;
use components::eclipse::empty_state;
use components::widgets::primary_button;
use rune::tok::motion;
use rune::{AppSpec, Color, Cx, El, Key, KeyEvent, Transition, Tx, col, el};
use theme as th;

/// The single-instance id and the tray's id.
const APP_ID: &str = "app.animerune.desktop";

/// The window's Wayland app_id (X11 WM_CLASS) on Linux: the installed `animerune.desktop` has
/// the same name, which is how the desktop finds the window's icon and name.
#[cfg(target_os = "linux")]
const DESKTOP_ID: &str = "animerune";

/// How far a page travels as the tabs push past each other.
const PUSH: f32 = 140.0;

/// The window's own title bar band, in points: the minimize, maximize and close buttons' height.
const TITLEBAR_H: f32 = 76.0;

fn view(s: &App, cx: &mut Cx<App>) -> El {
    let rect = cx.layout("root");
    let width = rect.map(|r| r[2]).unwrap_or(1600.0);
    let height = rect.map(|r| r[3]).unwrap_or(1000.0);
    let scale = cx.env().scale;
    let reduced = cx.system_reduced_motion();
    s.reduced.set(reduced);
    cx.help_look(th::help_look());
    let player = s.screen == Screen::Player;
    // the window's minimize, maximize and close (`App::titlebar`) in the app's own ink; they
    // keep out of the intro, and in the player they come and go with its controls (the close
    // still turns red under the pointer)
    let intro = matches!(s.overlay, Some(Overlay::Intro(_)));
    let quiet = intro || (player && !screens::player::top_visible(s));
    cx.caption_color(if quiet { Color::TRANSPARENT } else { th::text_2() });
    let insets = cx.chrome_insets();

    let mut root = el().key("root").w_full().h_full().fill(if player { Color::BLACK } else { th::bg() })
        .hover_motion_within(rune::tok::motion::SNAPPY, rune::tok::motion::SETTLE);
    if let Some(Overlay::Intro(layer)) = &s.overlay
        && !layer.armed
    {
        // Launch, before the settings say whether the intro plays (a few ms): midnight and the
        // intro's black only. Rune paints a window's first frame on the CPU when it can, and
        // shows the window with it; the page's blur and glass need the GPU, which a cold start
        // takes seconds to bring up, and until then Windows showed the window white.
        return root.child(el().key("intro-layer").absolute(0.0, 0.0).w_full().h_full().fill(Color::BLACK)
            .transition(Transition::opacity()).motion(motion::CALM));
    }
    if let Some(msg) = &s.fatal {
        // the library is locked by another instance (or unusable): nothing else can work
        let quit = primary_button("fatal-quit", "Quit", None).on_press_tx(|_: &mut App, tx: &mut Tx| tx.quit());
        return root.child(ambient(s, width, height, &[])).child(col().key("fatal").w_full().h_full().center()
            .child(empty_state("Your library is busy", msg, Some(quit))));
    }

    let screen = match s.screen {
        Screen::Home => screens::home::view(s, width, reduced),
        Screen::Watched | Screen::Favorites | Screen::Missing => screens::walls::view(s, s.screen, width, reduced),
        Screen::Settings => screens::settings::view(s, width),
        Screen::Details(id) => screens::details::view(s, id, width, reduced),
        Screen::Player => screens::player::view(s, width, height, scale),
    };
    // each screen crossfades in; matched posters, stills and the nav pill fly above the fade
    let tag = match s.screen {
        Screen::Details(id) => format!("screen-d{id}"),
        other => format!("screen-{other:?}"),
    };
    // tab to tab the pages push past each other the way the nav pill moves; anything else fades
    let d = PUSH * s.nav_dir;
    let stage = col().key(tag).grow(1.0).min_h(0.0).w_full()
        .transition(if d == 0.0 {
            Transition::opacity()
        } else {
            // the old page clears out quickly, so the two barely overlap, and the new one glides
            Transition::asymmetric(
                Transition::offset(d, 0.0).combined(Transition::opacity()),
                Transition::offset(-d, 0.0).combined(Transition::opacity()),
            )
            .springs(rune::SpringPair::new(rune::Spring::new(0.42, 0.0), rune::Spring::new(0.16, 0.0)))
        })
        .child(screen);

    root = if player {
        root.child(col().key("frame").w_full().h_full().child(stage))
    } else {
        if s.warm.primed() {
            // A native surface draws nothing on the frame its element first mounts, so a warm
            // press cut to one black frame before the video. Two pixels of the warm file, under
            // the atmosphere, keep the surface drawing: the player's frame is ready on the press.
            root = root.child(el().key("surface-primer").absolute(0.0, 0.0).size(2.0, 2.0).inert()
                .native_surface(&s.engine.surface, rune::SurfaceFit::Fill));
        }
        // the Ambilight sits behind the rested-on card's picture (snapped to 8 pt, so a scroll
        // re-runs the view only as it moves on)
        let snap = |r: [f32; 4]| r.map(|v| (v / 8.0).round() * 8.0);
        let cards: Vec<(app::Spot, Option<[f32; 4]>)> = s.glance.lit.iter().map(|l| {
            let id = l.spot.title;
            let ep = || s.cont.iter().find(|c| c.title == id).map(|c| c.episode);
            let key = match l.spot.shelf {
                app::Shelf::Wall => Some(format!("poster-{id}")),
                app::Shelf::Continue => ep().map(|e| format!("cont-pic-{e}")),
                app::Shelf::Dock => ep().map(|e| format!("dock-pic-{e}")),
            };
            (l.spot, key.and_then(|k| cx.window_layout_with(&k, snap)))
        }).collect();
        root.child(ambient(s, width, height, &cards)).child(col().key("frame").w_full().h_full().child(topbar(s, insets)).child(stage))
    };
    if s.fix.is_some() && matches!(s.screen, Screen::Details(_)) {
        // "Match & folders": over the whole window, the page dimmed behind it
        root = root.child(screens::fix::layer(s, width, height, reduced));
    }
    root = root.child(toasts(s));
    // a series just finished: its finale, over everything but the intro
    if let Some(f) = s.finale.as_ref().filter(|f| !player && f.t >= 0.0) {
        root = root.child(components::finale::layer(s, f, width, height));
    }
    // the overlay slot: the launch intro, above everything, fading out to hand off
    if let Some(Overlay::Intro(layer)) = &s.overlay {
        root = root.child(el().key("intro-layer").absolute(0.0, 0.0).w_full().h_full().fill(Color::BLACK)
            .transition(Transition::opacity()).motion(motion::CALM)
            .role("button").label("Skip intro")
            .on_press(|s: &mut App| app::skip_intro(s))
            .child(layer.intro.view()));
    }
    root
}

/// Keys that work everywhere (a focused field and focus navigation see them first).
fn on_key(s: &mut App, e: &KeyEvent, tx: &mut Tx) -> bool {
    if matches!(s.overlay, Some(Overlay::Intro(_))) {
        // any key skips the intro
        app::skip_intro(s);
        return true;
    }
    if s.fatal.is_some() {
        return false;
    }
    if s.finale.as_ref().is_some_and(|f| f.t >= 0.0) && s.screen != Screen::Player {
        // any key ends the finale
        s.finale = None;
        return true;
    }
    if s.screen == Screen::Player {
        return playback::on_key(s, e, tx);
    }
    match &e.key {
        Key::Escape => {
            if s.fix.is_some() {
                screens::fix::close(s);
            } else if s.menu_open {
                s.menu_open = false;
            } else if s.dock_open && s.screen == Screen::Home {
                s.dock_open = false;
            } else if !s.search.text.is_empty() {
                s.search.clear();
            } else if matches!(s.screen, Screen::Details(_)) {
                app::back(s, tx);
            } else if s.screen != Screen::Home {
                app::go(s, Screen::Home, tx);
            } else {
                return false;
            }
            true
        }
        Key::Text(t) if t == "/" && tx.focused().is_none() => {
            tx.focus("search-field", true);
            true
        }
        // Return on a focused play target plays it (Rune presses buttons with Space only, as
        // AppKit does)
        Key::Enter if e.mods == rune::Mods::default()
            && let Some(ep) = tx.focused().and_then(|k| playback::focus_target(s, k)) =>
        {
            app::play_episode(s, ep, tx);
            true
        }
        Key::Command('f') => {
            tx.focus("search-field", true);
            true
        }
        Key::Left if e.mods.alt => {
            if matches!(s.screen, Screen::Details(_)) {
                app::back(s, tx);
                return true;
            }
            false
        }
        _ => false,
    }
}

/// The app's faces plus the intro's, each once (the intro's three are the app's own files).
fn fonts() -> &'static [&'static [u8]] {
    let mut all: Vec<&'static [u8]> = th::FONTS.to_vec();
    for f in anime_intro::FONTS {
        if !all.iter().any(|g| g.len() == f.len() && *g == *f) {
            all.push(f);
        }
    }
    Box::leak(all.into_boxed_slice())
}

/// The tray: the eclipse mark, Open Library and Quit. A click on the icon opens the window too.
fn tray(handle: rune::AppHandle<App>) -> Option<rune::Tray> {
    let size = 32;
    let icon = rune::TrayIcon::rgba(size, size, icon_art::eclipse_icon(size));
    let spec = rune::TraySpec::new(APP_ID, "Anime Library", icon).tooltip("Anime Library").menu(vec![
        rune::TrayItem::action("open", "Open Library"),
        rune::TrayItem::Separator,
        rune::TrayItem::action("quit", "Quit"),
    ]);
    rune::Tray::new(spec, move |ev| match ev {
        rune::TrayEvent::Activate { .. } => handle.open(),
        rune::TrayEvent::Menu(id) if id == "open" => handle.open(),
        // on_quit runs the graceful shutdown before the loop ends
        rune::TrayEvent::Menu(id) if id == "quit" => handle.quit(),
        _ => {}
    })
    .map_err(|e| eprintln!("tray: {e}"))
    .ok()
}

/// Where the window opens: centred on the monitor under the pointer (the one whose taskbar
/// launched it), at 84 % of that monitor's work area in its own proportions, so it suits a
/// 1440p monitor and a 4K TV at 200 % alike. Physical pixels: (outer position, content size).
#[cfg(target_os = "windows")]
fn launch_frame() -> Option<((i32, i32), (u32, u32))> {
    use windows::Win32::Foundation::POINT;
    use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MONITOR_DEFAULTTOPRIMARY, MONITORINFO, MonitorFromPoint};
    use windows::Win32::UI::HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForMonitor, MDT_EFFECTIVE_DPI, SetProcessDpiAwarenessContext};
    use windows::Win32::UI::WindowsAndMessaging::GetCursorPos;
    // SAFETY: plain Win32 queries on stack values; the awareness call is the one the window
    // makes anyway (made first here so the monitor reports real pixels; a repeat is refused).
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let mut at = POINT::default();
        GetCursorPos(&mut at).ok()?;
        let monitor = MonitorFromPoint(at, MONITOR_DEFAULTTOPRIMARY);
        let mut info = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        if !GetMonitorInfoW(monitor, &mut info).as_bool() {
            return None;
        }
        let (mut dx, mut dy) = (96u32, 96u32);
        let _ = GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dx, &mut dy);
        let scale = dy.max(96) as f32 / 96.0;
        let work = info.rcWork;
        let (ww, wh) = ((work.right - work.left) as f32, (work.bottom - work.top) as f32);
        // the window at 84 %, no smaller than the app's minimum (its title bar is the topbar)
        let (cw, ch) = ((ww * 0.84).max(960.0 * scale).min(ww), (wh * 0.84).max(600.0 * scale).min(wh));
        let x = work.left as f32 + (ww - cw) / 2.0;
        let y = work.top as f32 + ((wh - ch) / 2.0).max(0.0);
        Some(((x.round() as i32, y.round() as i32), (cw.round() as u32, ch.round() as u32)))
    }
}

fn main() {
    let headless = rune::is_headless();
    // a second launch hands over to the first (which comes to the front) and exits here
    // one instance per library: another data folder (ANIMERUNE_DATA_DIR, a test copy) is its own
    let instance = match std::env::var("ANIMERUNE_DATA_DIR") {
        Ok(dir) if !dir.is_empty() => {
            use std::hash::{Hash, Hasher};
            let mut h = std::collections::hash_map::DefaultHasher::new();
            dir.to_lowercase().hash(&mut h);
            format!("{APP_ID}.{:016x}", h.finish())
        }
        _ => APP_ID.to_string(),
    };
    if !headless && !rune::single_instance(&instance) {
        return;
    }
    #[cfg(target_os = "windows")]
    if !headless {
        // the eclipse .ico that build.rs embedded: title bar, taskbar and Alt+Tab
        rune::set_app_icon_resource(1);
    }
    #[cfg(target_os = "linux")]
    rune::set_app_id(DESKTOP_ID);
    let spec = AppSpec {
        fonts: fonts(),
        families: th::FAMILIES,
        setup: Some(app::setup),
        poll: Some(app::poll),
        on_key: Some(on_key),
        min_size: Some((960.0, 600.0)),
        scenes: &[
            ("home", |_| {}),
            ("hover", |s| s.boot = Boot::Hover),
            ("details", |s| s.boot = Boot::Details),
            ("menu", |s| s.boot = Boot::Menu),
            // "Match & folders" open (ANIMERUNE_SCENE_TITLE, _QUERY, _PICK)
            ("fix", |s| s.boot = Boot::Fix),
            ("about", |s| {
                s.boot = Boot::Details;
                s.about_open = true;
            }),
            ("watched", |s| s.screen = Screen::Watched),
            ("favorites", |s| s.screen = Screen::Favorites),
            ("missing", |s| s.screen = Screen::Missing),
            ("empty", |s| {
                s.screen = Screen::Watched;
                s.boot = Boot::EmptyWatched;
            }),
            ("search", |s| s.boot = Boot::Search),
            ("settings", |s| s.screen = Screen::Settings),
            ("toast", |s| s.boot = Boot::Toast),
            ("finale", |s| s.boot = Boot::Finale),
        ],
        ..AppSpec::new("Anime Library", (1600.0, 1000.0), app::state, view)
    };
    // the intro waits for this: see app::GPU_DREW
    rune::on_gpu(|e| {
        if e == rune::GpuEvent::Drew {
            app::GPU_DREW.store(true, std::sync::atomic::Ordering::Relaxed);
        }
    });
    let app = rune::App::new(spec);
    #[cfg(target_os = "windows")]
    let app = if !headless && let Some((position, size)) = launch_frame() {
        app.window_options(rune::WindowOptions { position: Some(position), physical_size: Some(size), ..Default::default() })
    } else {
        app
    };
    let app = app
        // no Windows title bar: the topbar is the title bar, with the window's buttons at its
        // top-right, as tall as the bar so their symbols sit on its centre line
        .titlebar(rune::Titlebar::new(TITLEBAR_H))
        // ANIMERUNE_TIMING: the frame that first shows a play's video
        .on_frame_encoded(|f: &rune::FrameEncoded| {
            if f.outcome() == rune::FrameOutcome::Drawn {
                timing::presented();
            }
        })
        .on_close(|s: &mut App, _: &mut Tx| playback::shutdown(s))
        .on_quit(|s: &mut App, _: &mut Tx| playback::shutdown(s));
    let _tray = if headless { None } else { tray(app.handle()) };
    app.run();
}
