//! Settings: library folders (native folder picker), rescan with live progress on an eclipse
//! ring, watcher and background cadence, watching rules, artwork, diagnostics and About. Every
//! change saves at once through the store and confirms with a toast.

use crate::app::{App, Screen};
use crate::components::eclipse::{eclipse_mark, eclipse_ring, screen_head};
use crate::components::poster::PAD;
use crate::components::widgets::{card, divider, glass_button_h, primary_button, segmented, setting_row, stepper, switch};
use crate::data::Req;
use crate::theme as th;
use anime_core::SettingsPatch;
use rune::tok::motion;
use rune::{Color, Cursor, El, FileDialogOptions, ScrollSpec, Transition, Tx, col, el, row, text};

fn patch() -> SettingsPatch {
    SettingsPatch::default()
}

fn set_roots(s: &mut App, roots: Vec<String>, msg: &str) {
    if let Some(st) = &mut s.settings {
        st.library_roots = roots.clone();
    }
    s.save(SettingsPatch { library_roots: Some(roots), ..patch() }, msg);
}

fn folders(s: &App) -> El {
    let roots = s.settings.as_ref().map(|x| x.library_roots.clone()).unwrap_or_default();
    let mut c = card("card-folders", "Library folders", "LIBRARY");
    if roots.is_empty() {
        c = c.child(text("No folders yet — add the folders that hold your anime.").font(th::ui(13.5, 400.0)).color(th::text_3()).py(8.0));
    }
    for (i, r) in roots.iter().enumerate() {
        let path = r.clone();
        c = c.child(row().key(format!("root-{i}")).w_full().h(52.0).px(16.0).gap(14.0).items_center().radius(14.0)
            .fill(Color::WHITE.alpha(0.035)).border(1.0, th::line()).transition(Transition::opacity()).mb(8.0)
            .child(el().size(12.0, 12.0).radius(6.0).border(2.0, th::violet_hi()).shadow(0.0, 10.0, th::violet().alpha(0.6)))
            .child(text(r.clone()).font(th::ui(13.5, 600.0)).color(th::text()).truncate_middle().grow(1.0).min_w(0.0))
            .child(th::ring(el().key(format!("root-x-{i}")).size(30.0, 30.0).radius(15.0).center().cursor(Cursor::Pointer)
                .fill(Color::WHITE.alpha(0.05)).hover(th::rose().alpha(0.18)).press_scale(0.9).motion(motion::SNAPPY)
                .focusable(true).role("button").label(format!("Remove {r}")).help("Remove this folder")
                .on_press(move |s: &mut App| {
                    let mut roots = s.settings.as_ref().map(|x| x.library_roots.clone()).unwrap_or_default();
                    roots.retain(|x| *x != path);
                    set_roots(s, roots, "Folder removed — Rescan to update the library");
                })
                .child(text("✕").font(th::ui(11.0, 700.0)).color(th::text_2())), 2.0)));
    }
    c.child(row().gap(14.0).items_center().pt(6.0)
        .child(glass_button_h("add-folder", "＋  Add folder…", 40.0).on_press_tx(|_: &mut App, tx: &mut Tx| {
            let options = FileDialogOptions { title: "Add a library folder".into(), ..Default::default() };
            tx.open_folder(options, |s: &mut App, result, _tx| match result {
                Ok(Some(path)) => {
                    let p = path.to_string_lossy().into_owned();
                    let mut roots = s.settings.as_ref().map(|x| x.library_roots.clone()).unwrap_or_default();
                    if roots.iter().any(|r| r.eq_ignore_ascii_case(&p)) {
                        s.toast("That folder is already in the list");
                    } else {
                        roots.push(p);
                        set_roots(s, roots, "Folder added — Rescan to index it");
                    }
                }
                Ok(None) => {}
                Err(e) => s.toast_error(format!("Folder picker unavailable: {e}")),
            });
        }))
        .child(text("The picker is the only way in — no typos possible.").font(th::ui(12.5, 400.0)).color(th::text_3())))
}

fn scanning(s: &App) -> El {
    let scan = s.scan.as_ref();
    let running = scan.is_some_and(|x| x.running);
    let found = scan.map(|x| x.titles_found).unwrap_or(0);
    // the scanner counts only what its last run saw; at rest, the library's own count is truer
    let eps = scan.map(|x| x.episodes_indexed).filter(|n| *n > 0 || running)
        .unwrap_or_else(|| s.titles.iter().map(|t| t.episodes).sum());
    // a scan has no total; the library's size before it started is the honest 100 %
    let frac = if running {
        (found as f32 / s.scan_base.max(s.titles.len() as i64).max(1) as f32).min(0.97)
    } else if found > 0 || !s.titles.is_empty() {
        1.0
    } else {
        0.0
    };
    let body = col().items_center().gap(2.0)
        .child(text(if running { found.to_string() } else { s.titles.len().to_string() }).font(th::ui(30.0, 600.0).features("'tnum' 1")).color(th::text()))
        .child(text(if running { "titles found" } else { "titles" }).font(th::ui(11.5, 600.0).tracking(1.2)).color(th::text_3()));
    let status = if running {
        "Scanning your folders…".to_string()
    } else if let Some(e) = scan.and_then(|x| x.last_error.clone()) {
        format!("Last scan: {e}")
    } else {
        "Up to date".to_string()
    };
    let mut detail = col().grow(1.0).min_w(0.0).gap(8.0)
        .child(text(status).font(th::ui(17.0, 600.0)).color(if running { th::violet_hi() } else { th::text() }))
        .child(text(format!("{} titles  ·  {} episodes indexed", if running { found } else { s.titles.len() as i64 }, eps)).font(th::ui(13.0, 400.0)).color(th::text_2()));
    if let Some(p) = scan.and_then(|x| x.current_path.clone()).filter(|_| running) {
        detail = detail.child(text(p).font(th::ui(12.0, 400.0)).color(th::text_3()).truncate_middle());
    }
    detail = detail.child(el().h(6.0)).child(row().child(
        primary_button("rescan", if running { "Scanning…" } else { "Rescan now" }, Some("⟳")).on_press(|s: &mut App| {
            if s.scan.as_ref().is_some_and(|x| x.running) {
                s.toast("A scan is already running");
                return;
            }
            s.send(Req::Rescan);
            s.toast("Rescan queued");
        })));
    let react = s.settings.as_ref().map(|x| x.watch_react.clone()).unwrap_or_else(|| "quiet30m".into());
    let cadence = s.settings.as_ref().map(|x| x.reconcile_cadence.clone()).unwrap_or_else(|| "24h".into());
    card("card-scan", "Scanning", "WATCHER")
        .child(row().w_full().gap(28.0).items_center().py(6.0)
            .child(eclipse_ring(176.0, frac, running, body))
            .child(detail))
        .child(el().h(10.0))
        .child(divider())
        .child(setting_row("React to file changes", "When new episodes land in a watched folder.",
            segmented("react", &[("quiet30m", "After 30 min quiet"), ("instant", "Instantly"), ("manual", "Never")], &react,
                |s: &mut App, v, _| {
                    if let Some(st) = &mut s.settings { st.watch_react = v.into(); }
                    s.save(SettingsPatch { watch_react: Some(v.into()), ..patch() }, "Watcher updated");
                })))
        .child(divider())
        .child(setting_row("Background rescan", "A full pass that catches anything the watcher missed.",
            segmented("cadence", &[("off", "Off"), ("24h", "Daily"), ("6h", "6 h"), ("1h", "Hourly")], &cadence,
                |s: &mut App, v, _| {
                    if let Some(st) = &mut s.settings { st.reconcile_cadence = v.into(); }
                    s.save(SettingsPatch { reconcile_cadence: Some(v.into()), ..patch() }, "Background rescan updated");
                })))
}

fn watching(s: &App) -> El {
    let Some(st) = &s.settings else { return card("card-watch", "Watching", "PLAYBACK") };
    let (thr, trig, sticky, intro, skip) = (st.watched_threshold_pct, st.resume_trigger_sec, st.sticky_continue, st.intro_enabled == "on", st.skip_filler);
    card("card-watch", "Watching", "PLAYBACK")
        .child(setting_row("Watched threshold", "How far into an episode counts as watched.",
            stepper("thr", format!("{thr}%"), move |s: &mut App, d| {
                let v = (thr + d * 5).clamp(50, 100);
                if let Some(st) = &mut s.settings { st.watched_threshold_pct = v; }
                s.save(SettingsPatch { watched_threshold_pct: Some(v), ..patch() }, &format!("Watched at {v}%"));
            })))
        .child(divider())
        .child(setting_row("Resume after", "Episodes played longer than this join Continue Watching.",
            stepper("trig", format!("{trig} s"), move |s: &mut App, d| {
                let v = (trig + d * 5).clamp(0, 600);
                if let Some(st) = &mut s.settings { st.resume_trigger_sec = v; }
                s.save(SettingsPatch { resume_trigger_sec: Some(v), ..patch() }, &format!("Resume after {v} s"));
            })))
        .child(divider())
        .child(setting_row("Skip filler and recap episodes", "Up next goes on to the next story episode. One you pick from the list still plays.",
            switch("skip-filler", skip, "Skip filler and recap episodes").on_press(move |s: &mut App| {
                if let Some(st) = &mut s.settings { st.skip_filler = !skip; }
                s.save(SettingsPatch { skip_filler: Some(!skip), ..patch() }, if skip { "Filler and recaps play in order" } else { "Skipping filler and recaps" });
            })))
        .child(divider())
        .child(setting_row("Sticky Continue Watching", "Keep a compact Continue bar visible while browsing.",
            switch("sticky", sticky, "Sticky Continue Watching").on_press(move |s: &mut App| {
                if let Some(st) = &mut s.settings { st.sticky_continue = !sticky; }
                s.save(SettingsPatch { sticky_continue: Some(!sticky), ..patch() }, if sticky { "Sticky Continue off" } else { "Sticky Continue on" });
            })))
        .child(divider())
        .child(setting_row("Startup intro · Violet Eclipse", "The cinematic entrance at launch. A click or any key skips it. Takes effect the next time you open Anime Library.",
            switch("intro", intro, "Startup intro").on_press(move |s: &mut App| {
                let v = if intro { "off" } else { "on" };
                if let Some(st) = &mut s.settings { st.intro_enabled = v.into(); }
                s.save(SettingsPatch { intro_enabled: Some(v.into()), ..patch() }, if intro { "Intro off — straight to the library" } else { "Intro on — Violet returns" });
            })))
        .child(divider())
        .child(setting_row("Volume", "Where every episode starts. Changing it in the player saves here too.", volume_slider(s)))
}

/// The persisted player volume (0–100 here, as the player's slider): drag or wheel, saved on
/// release.
fn volume_slider(s: &App) -> El {
    let v = s.volume.unwrap_or(100).clamp(0, 100);
    let frac = v as f32 / 100.0;
    let w = 220.0;
    let save = |s: &mut App, v: i64| {
        s.volume = Some(v);
        if !s.play.active {
            s.play.volume = v as f64;
        }
    };
    let track = el().key("vol-slider").w(w).h(30.0).cursor(Cursor::Pointer).focusable(true).role("slider").label("Volume")
        .child(el().absolute(0.0, 13.0).w(w).h(4.0).radius(2.0).fill(Color::WHITE.alpha(0.12)))
        .child(el().absolute(0.0, 13.0).w((w * frac).max(4.0)).h(4.0).radius(2.0)
            .linear_gradient(std::f32::consts::FRAC_PI_2, [(0.0, th::violet()), (1.0, th::sakura())])
            .shadow(0.0, 12.0, th::violet().alpha(0.7)).motion(motion::SNAPPY))
        .child(el().absolute(w * frac - 8.0, 7.0).size(16.0, 16.0).radius(8.0).fill(Color::WHITE)
            .shadow(0.0, 12.0, th::violet_hi().alpha(0.9)).motion(motion::SNAPPY))
        .on_drag(move |s: &mut App, g: &mut rune::Drag, _tx: &mut Tx| {
            let v = ((g.x / g.w.max(1.0)).clamp(0.0, 1.0) * 100.0).round() as i64;
            save(s, v);
            if g.phase == rune::Phase::Up {
                s.send(Req::SetVolume(v));
                s.toast(format!("Volume {v}%"));
            }
        })
        .on_wheel(move |s: &mut App, e: rune::WheelEvent, _tx: &mut Tx| {
            if e.dy != 0.0 {
                let v = (s.volume.unwrap_or(100) + if e.dy > 0.0 { 5 } else { -5 }).clamp(0, 100);
                save(s, v);
                s.send(Req::SetVolume(v));
            }
            true
        });
    th::ring(row().gap(14.0).items_center()
        .child(track)
        .child(el().w(46.0).child(text(format!("{v}%")).font(th::ui(14.0, 600.0).features("'tnum' 1")).color(th::text()))), 4.0)
}

fn artwork(s: &App) -> El {
    let on = s.settings.as_ref().is_some_and(|x| x.art_fetch_enabled);
    let titles = s.settings.as_ref().is_some_and(|x| x.episode_titles_enabled);
    card("card-art", "Artwork", "COVERS")
        .child(setting_row("Fetch real cover art online", "Posters from AniList; off uses frame grabs only.",
            switch("art-fetch", on, "Fetch cover art online").on_press(move |s: &mut App| {
                if let Some(st) = &mut s.settings { st.art_fetch_enabled = !on; }
                s.save(SettingsPatch { art_fetch_enabled: Some(!on), ..patch() }, if on { "Online cover art off" } else { "Online cover art on" });
            })))
        .child(divider())
        .child(setting_row("Fetch episode titles online",
            if on { "Real names from AniList and Kitsu where the file name has none, only when the match is certain." }
            else { "Needs online cover art on: titles come through the same AniList match." },
            switch("episode-titles", titles, "Fetch episode titles online").on_press(move |s: &mut App| {
                if let Some(st) = &mut s.settings { st.episode_titles_enabled = !titles; }
                s.save(SettingsPatch { episode_titles_enabled: Some(!titles), ..patch() }, if titles { "Online episode titles off" } else { "Online episode titles on" });
            })))
        .child(divider())
        .child(setting_row("Fetch missing covers now", "Retries titles that had no match before.",
            glass_button_h("art-backfill", "Fetch covers", 38.0).on_press(|s: &mut App| s.send(Req::ArtBackfill))))
}

fn diagnostics(s: &App) -> El {
    let (unparsed, fails) = s.settings.as_ref().map(|x| (x.unparsed.clone(), x.thumb_failures.clone())).unwrap_or_default();
    let mut c = card("card-diag", "Diagnostics", "HEALTH")
        .child(setting_row("Copy diagnostics", "Scanner, artwork and thumbnail status as JSON, for a bug report.",
            glass_button_h("copy-diag", "Copy", 38.0).on_press(|s: &mut App| s.send(Req::Diagnostics))));
    c = c.child(divider()).child(setting_row("Unparsed files",
        "No episode number in the name, so the scanner guessed by folder order. Nothing is broken.",
        text(unparsed.len().to_string()).font(th::ui(20.0, 600.0)).color(if unparsed.is_empty() { th::text_3() } else { th::violet_hi() })));
    for u in unparsed.iter().take(5) {
        c = c.child(row().w_full().gap(10.0).py(3.0)
            .child(text(u.title.clone()).font(th::ui(12.0, 600.0)).color(th::text_2()).truncate().max_w(220.0))
            .child(text(u.file.clone()).font(th::ui(12.0, 400.0)).color(th::text_3()).truncate_middle().grow(1.0).min_w(0.0)));
    }
    if unparsed.len() > 5 {
        c = c.child(text(format!("… and {} more", unparsed.len() - 5)).font(th::ui(12.0, 400.0)).color(th::text_3()).py(3.0));
    }
    if !fails.is_empty() {
        c = c.child(divider()).child(setting_row("Thumbnail failures", "What the artwork pipeline choked on.",
            text(fails.len().to_string()).font(th::ui(20.0, 600.0)).color(th::rose())));
        for f in fails.iter().take(4) {
            c = c.child(row().w_full().gap(10.0).py(3.0)
                .child(text(f.target.clone()).font(th::ui(12.0, 600.0)).color(th::text_2()).truncate().max_w(260.0))
                .child(text(f.error.clone()).font(th::ui(12.0, 400.0)).color(th::text_3()).truncate().grow(1.0).min_w(0.0)));
        }
    }
    c
}

fn about(s: &App) -> El {
    let version = s.info.as_ref().map(|i| i.version.clone()).unwrap_or_else(|| env!("CARGO_PKG_VERSION").into());
    let data = s.info.as_ref().map(|i| i.data_dir.clone()).unwrap_or_default();
    let glow = el().size(150.0, 150.0).center()
        .child(el().absolute(0.0, 0.0).size(150.0, 150.0).radial_gradient([0.5, 0.5], 75.0, [
            (0.0, th::violet().alpha(0.35)), (0.6, th::indigo().alpha(0.2)), (1.0, Color::TRANSPARENT),
        ]))
        .child(eclipse_mark(78.0));
    card("card-about", "About", "VIOLET ECLIPSE")
        .child(row().w_full().gap(24.0).items_center()
            .child(glow)
            .child(col().grow(1.0).min_w(0.0).gap(8.0)
                .child(row().gap(9.0)
                    .child(text("Anime").font(th::display(22.0)).color(th::text()))
                    .child(text("Library").font(th::display(22.0)).color(th::violet_hi())))
                .child(text(format!("AnimeRune  ·  engine {version}  ·  built with Rune")).font(th::ui(13.0, 600.0)).color(th::text_2()))
                .child(text("Your library, lit like the night it was made in.").font(th::ui(13.0, 400.0)).color(th::text_3()))
                .child(text(data).font(th::ui(12.0, 400.0)).color(th::text_3()).truncate_middle())))
}

pub fn view(s: &App, width: f32) -> El {
    let two = width >= 1180.0;
    let left = col().grow(1.0).min_w(0.0).gap(24.0).child(folders(s)).child(scanning(s)).child(diagnostics(s));
    let right = col().grow(1.0).min_w(0.0).gap(24.0).child(watching(s)).child(artwork(s)).child(about(s));
    let grid = if two {
        row().w_full().gap(24.0).items_start().child(left).child(right)
    } else {
        col().w_full().gap(24.0).child(left).child(right)
    };
    let titles = s.titles.len();
    let content = col().w_full().px(PAD).pt(18.0).pb(110.0).gap(30.0)
        .child(screen_head("PREFERENCES", "Settings", format!("{titles} titles in your library  ·  changes save as you make them")))
        .child(grid);
    col().key(Screen::Settings.scroll_key()).grow(1.0).min_h(0.0).w_full()
        .scroll(ScrollSpec { stick_bottom: false })
        .child(content)
}
