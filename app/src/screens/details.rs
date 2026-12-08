//! Details (title/<id>): the poster flies in from the wall or the hero (`matched`), the page's
//! light becomes this series' art, and the episodes sit under season tabs (OP/ED included) with
//! a flying pill. The tabs stick to the top of the scroll view on a glass band as the list
//! scrolls under them. Rows carry a thumbnail, progress or a resume label, a watched toggle and a
//! heart. Bulk season actions live in a glass menu; the cover switcher cycles AniList art.
//!
//! The tab strip scrolls every way a hand expects: the trackpad and a tilt wheel natively, a
//! plain mouse wheel turned sideways (`strip`), and a click-and-drag with a fling
//! (on every tab, so a drag never presses one). Its edges fade only where more tabs
//! wait, and small glass arrows page it, shown only on the side that has more.

use crate::app::{self, App, Screen, Tab};
use crate::components::poster::{self, PAD};
use crate::components::widgets::{chip, glass_button_h, kicker, primary_button, progress, progress_h};
use crate::data::Req;
use crate::playback;
use crate::screens::home::clock;
use crate::theme as th;
use anime_core::{About, Episode};
use crate::components::strip::{self, Arrows, Strip};
use rune::tok::motion;
use rune::{Align, Color, Cursor, El, GrowthSpec, ScrollSpec, Side, SurfaceFit, Transition, Tx, col, el, row, text};
use std::rc::Rc;

/// The season strip's scroll viewport.
const TABS: &str = "tabs-scroll";

/// Which strip `strip::` handlers move: the season tabs.
fn tabs(s: &mut App) -> &mut Strip {
    &mut s.tabs
}

const POSTER_W: f32 = 270.0;
const POSTER_H: f32 = 405.0;

fn back_label(s: &App) -> &'static str {
    match s.back {
        Screen::Watched => "Watched",
        Screen::Favorites => "Favorites",
        Screen::Missing => "Missing",
        Screen::Settings => "Settings",
        _ => "Library",
    }
}

/// The next thing to play: an episode in progress, else the first unwatched one, else the first
/// story episode again (a regular one of a real season: `real_season`, see
/// [`app::is_real_season`]; no OP/ED, special or extra). With `skip_filler` the last two pass
/// over filler and recap (watching again starts at a filler only when the title has nothing else).
pub fn next_up(eps: &[Episode], real_season: &dyn Fn(i64) -> bool, seasons: bool, skip_filler: bool) -> Option<(i64, String)> {
    let live = |e: &&Episode| !e.missing && !app::is_oped(e);
    if let Some(e) = eps.iter().filter(live).find(|e| !e.watched && e.position_ms > 0) {
        let left = clock(e.duration_ms - e.position_ms);
        return Some((e.id, format!("Resume {}  ·  {left} left", app::ep_label_long(e, seasons))));
    }
    let canon = |e: &&Episode| !(skip_filler && matches!(e.episode_type.as_deref(), Some("filler" | "recap")));
    let fresh = |e: &&Episode| live(e) && !e.watched && canon(e);
    if let Some(e) = eps.iter().filter(fresh).find(|e| e.season > 0).or_else(|| eps.iter().find(fresh)) {
        return Some((e.id, format!("Play {}", app::ep_label_long(e, seasons))));
    }
    let story = |e: &&Episode| live(e) && e.season > 0 && real_season(e.season);
    eps.iter()
        .filter(story)
        .find(canon)
        .or_else(|| eps.iter().find(story))
        .or_else(|| eps.iter().find(live))
        .or_else(|| eps.iter().find(|e| !e.missing))
        .map(|e| (e.id, "Watch again".to_string()))
}

fn header(s: &App, id: i64, width: f32, reduced: bool) -> El {
    let card = s.title(id);
    let detail = s.detail.as_ref().filter(|d| d.t.id == id);
    let name = detail.map(|d| d.t.name.clone()).or_else(|| card.map(|t| t.name.clone())).unwrap_or_default();

    // the poster: the same matched picture that was on the wall, larger
    let mut frame = el().key("detail-poster-frame").w(POSTER_W).h(POSTER_H)
        .child(el().absolute(0.0, 0.0).w(POSTER_W).h(POSTER_H).radius(20.0).fill(th::surface())
            .shadow(30.0, 80.0, Color::BLACK.alpha(0.7))
            .box_shadow(rune::Shadow { blur: 110.0, color: th::violet().alpha(0.5), ..Default::default() }));
    if let Some(t) = card {
        frame = frame.child(poster::poster_pic(s, t, POSTER_W, POSTER_H, true, None).radius(20.0).clip_rounded(20.0)
            .border(1.0, th::violet_hi().alpha(0.45)));
    }
    // wrong cover, wrong show, wrong seasons: "Match & folders" (it took over the cover switcher)
    frame = frame.child(el().absolute(POSTER_W - 52.0, POSTER_H - 52.0).child(
        crate::components::widgets::icon_button("fix-open", "⟳", 40.0, "Wrong cover or show? Fix the match and seasons")
            .on_press(move |s: &mut App| crate::screens::fix::open(s, id))));

    // facts
    let (total, watched, seasons) = match detail {
        Some(d) => {
            let live: Vec<&Episode> = d.t.episodes.iter().filter(|e| !e.missing).collect();
            let seasons = d.tabs.iter().filter(|t| matches!(t, Tab::Season(n) if app::is_real_season(&d.t, *n))).count();
            (live.len() as i64, live.iter().filter(|e| e.watched).count() as i64, seasons)
        }
        None => card.map(|t| (t.episodes, t.watched_n, 0)).unwrap_or((0, 0, 0)),
    };
    let frac = watched as f32 / total.max(1) as f32;
    let mut facts = vec![format!("{total} episodes")];
    if seasons > 1 {
        facts.push(format!("{seasons} seasons"));
    }
    facts.push(if watched == total && total > 0 { "all watched".into() } else { format!("{watched} watched") });
    // the episode tracker: what the counted seasons (or an absolute title) lack
    let missing: i64 = detail
        .map(|d| d.t.season_mappings.iter().filter_map(|m| m.count.as_ref()).chain(d.t.title_count.as_ref()).map(|c| c.missing).sum())
        .unwrap_or(0);
    if missing > 0 {
        facts.push(format!("{missing} missing"));
    }
    // what AniList says: the selected season's own entry, else the title's
    let about = detail.and_then(|d| shown_about(s, d));
    let series = detail.and_then(|d| d.t.about.as_ref()).or(about);
    let mut kick = vec![if seasons > 1 { "SERIES".to_string() } else { "TITLE".to_string() }];
    kick.extend(series.and_then(|a| a.year).map(|y| y.to_string()));
    kick.extend(series.and_then(|a| a.studio.as_ref()).map(|st| st.to_uppercase()));
    let mut facts_line = row().items_center().child(text(facts.join("  ·  ")).font(th::ui(15.0, 400.0)).color(th::text_2()));
    if let Some(score) = about.and_then(|a| a.score) {
        facts_line = facts_line
            .child(text("  ·  ").font(th::ui(15.0, 400.0)).color(th::text_2()))
            .child(text(format!("★ {:.1}", score as f32 / 10.0)).font(th::ui(15.0, 600.0).features("'tnum' 1")).color(th::violet_hi())
                .help("AniList's average score"));
    }

    let flag = detail.map(|d| d.t.watched).or_else(|| card.map(|t| t.watched)).unwrap_or(false);
    let favs = detail.map(|d| d.t.episodes.iter().filter(|e| e.favorite).count()).unwrap_or(0);

    let mut actions = row().gap(12.0).items_center();
    if let Some((ep, label)) = detail.and_then(|d| next_up(&d.t.episodes, &|n| app::is_real_season(&d.t, n), d.tabs.len() > 1, app::skips_filler(s))) {
        actions = actions.child(primary_button("detail-play", label, Some("▶")).on_press_tx(move |s: &mut App, tx: &mut Tx| app::play_episode(s, ep, tx))
            .on_hover_change(move |s: &mut App, on: bool, tx: &mut Tx| playback::hover_intent(s, ep, on, tx)));
    }
    actions = actions.child(chip("flag", if flag { "★  Watched" } else { "☆  Mark as watched" }, flag)
        .help(if flag { "Mark the whole series unwatched, every episode with it" } else { "Mark the whole series watched, every episode with it" })
        .on_press(move |s: &mut App| {
            // the series and its episodes together, so a show marked watched reads watched on
            // every row (the store's refetch confirms it)
            let on = !flag;
            if let Some(d) = &mut s.detail {
                d.t.watched = on;
                for e in d.t.episodes.iter_mut() {
                    e.watched = on;
                }
            }
            if let Some(t) = s.titles.iter_mut().find(|t| t.id == id) {
                t.watched = on;
            }
            let text = if on { "★  Marked as watched, every episode with it" } else { "↺  Marked unwatched, every episode with it" };
            s.send(Req::BulkWatched { title: id, watched: on, season: None, text: text.into() });
        }));
    if favs > 0 {
        let on = s.fav_only;
        actions = actions.child(chip("fav-only", format!("♥  Favorites · {favs}"), on).on_press(move |s: &mut App| s.fav_only = !on));
    }
    actions = actions.child(glass_button_h("bulk-btn", "Season actions  ▾", 38.0).on_press(|s: &mut App| s.menu_open = !s.menu_open));

    // at least the poster's height, its content at the bottom: folded, the buttons line up with
    // the poster's foot; an open synopsis grows the column down while the poster stays put
    let mut info = col().grow(1.0).min_w(0.0).min_h(POSTER_H).justify_end().gap(14.0).pb(6.0)
        .child(kicker(kick.join(" · ")))
        .child(text(name.clone()).font(th::ui(46.0, 600.0).tracking(-0.6)).color(th::text()).max_lines(3).help_when_truncated(name))
        .child(facts_line);
    // the column's width: the page less its padding, the poster and the gap beside it
    let about_w = (width - 2.0 * PAD - POSTER_W - 48.0).clamp(280.0, ABOUT_MAX_W);
    if let Some(block) = about.and_then(|a| synopsis(s, a, about_w, reduced)) {
        info = info.child(block);
    }
    info = info
        .child(row().gap(14.0).items_center().pt(4.0)
            .child(progress(frac, 420.0))
            .child(text(format!("{}%", (frac * 100.0).round() as i64)).font(th::ui(13.0, 600.0).features("'tnum' 1")).color(th::violet_hi())))
        .child(el().h(8.0))
        .child(actions);
    if let Some(d) = detail {
        // the folder, and beside it the quiet way to correct what was guessed from it
        let fix = th::ring(row().key("fix-link").h(24.0).px(8.0).gap(6.0).items_center().radius(12.0).cursor(Cursor::Pointer)
            .hover(th::violet().alpha(0.16)).press_scale(0.95).motion(motion::SNAPPY)
            .focusable(true).role("button").label("Match & folders").help("The AniList entry and folder seasons this show uses: change them if the cover, titles or seasons look wrong")
            .on_press(move |s: &mut App| crate::screens::fix::open(s, id))
            .child(text("Match & folders").font(th::ui(12.0, 600.0)).color(th::violet_hi())), 2.0);
        info = info.child(row().gap(10.0).items_center().pt(6.0)
            .child(text(d.t.folder_path.clone()).font(th::ui(12.0, 400.0)).color(th::text_3()).truncate_middle().help_when_truncated(d.t.folder_path.clone()).max_w(680.0).min_w(0.0))
            .child(text("·").font(th::ui(12.0, 400.0)).color(th::text_3()))
            .child(fix));
    }
    row().key("detail-head").w_full().gap(48.0).items_start().child(frame).child(info)
}

/// The synopsis' type: 15 pt on a 24 pt line, three lines while folded.
const ABOUT_LH: f32 = 24.0;
const ABOUT_LINES: f32 = 3.0;
const ABOUT_MAX_W: f32 = 760.0;
/// Between the paragraphs of the unfolded synopsis.
const PARA_GAP: f32 = 10.0;
/// Room "More" takes at the end of the third line, and the fade the line ends in before it.
const MORE_W: f32 = 56.0;
const ABOUT_FADE: f32 = 150.0;
/// The unfolded synopsis' foot: genres, and "Less".
const FOOT_H: f32 = 24.0;
const FOOT_GAP: f32 = 16.0;
/// How the synopsis folds open and shut.
const ABOUT_SPRING: rune::Spring = rune::Spring::new(0.42, 0.0);

fn about_face() -> rune::tok::TextStyle {
    th::ui(15.0, 400.0).lh(ABOUT_LH)
}

/// What the page says the show is about: the selected season's own AniList entry's, when it
/// has words of its own, else the title's.
fn shown_about<'a>(s: &App, d: &'a app::Detail) -> Option<&'a About> {
    let season = match s.tab {
        Some(Tab::Season(n)) => Some(n),
        _ => None,
    };
    season
        .and_then(|n| d.t.season_mappings.iter().find(|m| m.season == n))
        .and_then(|m| m.about.as_ref())
        .filter(|a| a.description.is_some())
        .or(d.t.about.as_ref())
}

/// "More" / "Less": a quiet violet word.
fn about_toggle(key: &str, open: bool) -> El {
    let label = if open { "Less" } else { "More" };
    th::ring(row().key(key).h(FOOT_H).px(8.0).items_center().radius(FOOT_H / 2.0).cursor(Cursor::Pointer)
        .hover(th::violet().alpha(0.16)).press_scale(0.95).motion(motion::SNAPPY)
        .focusable(true).role("button").label(if open { "Show less of the synopsis" } else { "Show the whole synopsis" })
        .on_press_tx(move |s: &mut App, tx: &mut Tx| {
            if s.reduced.get() {
                tx.instant();
            }
            s.about_open = !open;
        })
        .child(text(label).font(th::ui(13.0, 600.0)).color(th::violet_hi())), 2.0)
}

/// The synopsis under the facts. Folded, its first three lines (the paragraphs run together),
/// the third fading out before a violet "More"; unfolded, every paragraph, and a foot of genre
/// pills and "Less". The block's height springs between the two, and a season with words of
/// its own crossfades in. Nothing at all without a synopsis.
fn synopsis(s: &App, a: &About, w: f32, reduced: bool) -> Option<El> {
    let full = a.description.as_deref()?;
    let face = about_face();
    let paras: Vec<&str> = full.split("\n\n").map(str::trim).filter(|p| !p.is_empty()).collect();
    if paras.is_empty() {
        return None;
    }
    let body = |t: &str| text(t.to_string()).font(face).color(th::text_2()).wrap().w(w);
    let heights: Vec<f32> = paras.iter().map(|p| rune::text::measure(p, &[], face, Some(w)).1).collect();
    let paras_h = heights.iter().sum::<f32>() + PARA_GAP * (paras.len() - 1) as f32;
    let clamp = ABOUT_LH * ABOUT_LINES;
    let long = paras_h > clamp + 0.5;
    let open = long && s.about_open;
    let fade = || if reduced { Transition::none() } else { Transition::opacity() };
    let all = || col().gap(PARA_GAP).w(w).children(paras.iter().map(|p| body(p)));
    // one face per entry and fold: a season's own words, or the other fold, crossfade in
    let face_key = format!("about-{}-{}", a.anilist_id, if open { "open" } else { "folded" });
    let (h, content) = if !long {
        (paras_h, el().key(face_key).absolute(0.0, 0.0).w(w).transition(fade()).child(all()))
    } else if open {
        (paras_h + FOOT_GAP + FOOT_H, el().key(face_key).absolute(0.0, 0.0).w(w).transition(fade()).child(all()))
    } else {
        // the paragraphs run together; the first two lines whole, the third fading out before "More"
        let teaser = paras.join(" ");
        let top = ABOUT_LH * (ABOUT_LINES - 1.0);
        let lines = el().absolute(0.0, 0.0).w(w).h(top).clip_soft(0.0).child(body(&teaser));
        let last = el().absolute(0.0, top).w(w - MORE_W).h(ABOUT_LH)
            .clip_fade_linear(0.0, 0.0, ABOUT_FADE, 0.0)
            .child(el().absolute(0.0, -top).child(body(&teaser).inert()));
        (clamp, el().key(face_key).absolute(0.0, 0.0).w(w).h(clamp).transition(fade()).child(lines).child(last))
    };
    // the words clip to the block as it springs open or shut; the controls sit outside the clip
    // (their focus rings with them)
    let clip = el().key("about-clip").absolute(0.0, 0.0).w(w).h(h).clip_soft(0.0).child(content);
    let mut block = el().key("about").w(w).h(h).mt(2.0).mb(6.0).motion(if reduced { rune::Spring::NONE } else { ABOUT_SPRING }).child(clip);
    if long && !open {
        // "More" ends where "Less" will: the word's end on the block's edge
        block = block.child(el().key("about-more-at").pin(None, Some(ABOUT_LH * (ABOUT_LINES - 1.0)), Some(-8.0), None).h(ABOUT_LH).center_y()
            .transition(fade()).child(about_toggle("about-more", false)));
    }
    if open {
        let mut pills = row().gap(6.0).items_center();
        for g in a.genres.iter().take(4) {
            pills = pills.child(el().h(22.0).px(10.0).center().radius(11.0)
                .fill(th::violet().alpha(0.06)).border(1.0, th::violet_hi().alpha(0.22))
                .child(text(g.clone()).font(th::ui(11.5, 600.0).tracking(0.3)).color(th::text_2())));
        }
        // the foot arrives once the words have unfolded above it
        let foot = row().key("about-foot").absolute(0.0, h - FOOT_H).w(w).h(FOOT_H).items_center().justify_between()
            .transition(fade()).enter_delay(if reduced { 0.0 } else { 0.22 })
            .child(pills)
            .child(about_toggle("about-less", true).mr(-8.0));
        block = block.child(foot);
    }
    Some(block)
}

fn tabs_bar(s: &App) -> El {
    let Some(d) = &s.detail else { return el() };
    let shown = app::visible_episodes(s).len();
    let mut left = row().grow(1.0).min_w(0.0).gap(4.0).items_center();
    if s.fav_only {
        left = left.child(text("♥  Your favorite episodes").font(th::ui(15.0, 600.0)).color(th::text()));
    } else if d.tabs.len() > 1 {
        let mut strip = th::glass(row().key("season-tabs").gap(4.0).padding(4.0).radius(22.0).focus_group().role("tablist"), 0.45);
        for tab in d.tabs.iter().copied() {
            let on = s.tab == Some(tab);
            let key = match tab { Tab::Season(n) => format!("tab-s{n}"), Tab::OpEd => "tab-oped".into() };
            let label = app::tab_label(&d.t, tab);
            let k2 = key.clone();
            let mut t = el().key(key).h(36.0).px(16.0).center().radius(18.0).cursor(Cursor::Pointer)
                .focusable(true).role("tab").label(label.clone()).focus_selected(on).hover(Color::WHITE.alpha(0.05))
                .on_drag(strip::on_drag(tabs, TABS))
                .on_press_tx(move |s: &mut App, tx: &mut Tx| {
                    s.menu_open = false;
                    tx.scroll_into_view_in(TABS, k2.clone());
                    if s.tab == Some(tab) {
                        return;
                    }
                    if s.reduced.get() {
                        s.tab = Some(tab);
                        return;
                    }
                    // the lists push past each other the way the strip reads: this commit tells
                    // the old list which way to leave, the next frame swaps it (app::poll)
                    let order = |t: Option<Tab>| s.detail.as_ref().and_then(|d| d.tabs.iter().position(|x| Some(*x) == t));
                    s.tab_dir = if order(Some(tab)) >= order(s.tab) { 1.0 } else { -1.0 };
                    s.tab_next = Some(tab);
                });
            if on {
                t = t.child(el().key("season-pill").matched("season-pill").absolute(0.0, 0.0).w_full().h_full().radius(18.0)
                    .fill(th::violet().alpha(0.26)).border(1.0, th::violet_hi().alpha(0.42)).shadow(0.0, 16.0, th::violet().alpha(0.3)));
            }
            strip = strip.child(th::ring(t.child(text(label).font(th::ui(13.0, 600.0)).color(if on { th::text() } else { th::text_2() })), 2.0));
        }
        // the mouse wheel scrolls the page past the tabs (arrows, drag and keys move them), as on Home
        let scroller = strip::page_scroller(&s.tabs, TABS, 56.0).grow(1.0).min_w(0.0)
            .child(row().on_drag(strip::on_drag(tabs, TABS)).child(strip));
        let arrows = Arrows { size: 30.0, top: 8.0, inset: 2.0, labels: ("Earlier seasons", "More seasons") };
        left = left.child(strip::frame(&s.tabs, tabs, TABS, scroller, arrows, Some(84.0)).grow(1.0).min_w(0.0));
    } else {
        left = left.child(text("Episodes").font(th::ui(21.0, 600.0)).color(th::text()));
    }
    row().key("tabs-bar").w_full().items_center().justify_between().gap(20.0)
        .child(left)
        .child(episode_count(s, d, shown))
}

/// The tabs bar's right-hand count: "{owned} of {official} episodes", the missing ones named in
/// violet ("missing E9, E12–13", the rest in its tooltip past six) and "airing" while it airs,
/// for a season the episode tracker counts; else the episodes shown.
fn episode_count(s: &App, d: &app::Detail, shown: usize) -> El {
    let quiet = |t: String| text(t).font(th::ui(13.0, 400.0)).color(th::text_3());
    let season = match s.tab {
        Some(Tab::Season(n)) => Some(n),
        Some(Tab::OpEd) => None,
        None => d.tabs.first().and_then(|t| match t { Tab::Season(n) => Some(*n), Tab::OpEd => None }),
    };
    let count = season
        .filter(|_| !s.fav_only)
        .and_then(|n| d.t.season_mappings.iter().find(|m| m.season == n))
        .and_then(|m| m.count.as_ref());
    let Some(c) = count else {
        return quiet(format!("{shown} {}", if shown == 1 { "episode" } else { "episodes" }));
    };
    // what there should be: the official count while airing (6 of 24, 10 aired), else the
    // count's own (a remaster's shorter cut is complete at its own length, as on the wall)
    let of = if c.airing { c.official.or(c.aired).unwrap_or(c.expected) } else { c.expected };
    let mut r = row().key("episode-count").items_center()
        .child(quiet(format!("{} of {of} {}", c.owned, if of == 1 { "episode" } else { "episodes" })));
    if c.missing > 0 {
        let all = app::missing_label(&c.missing_numbers, usize::MAX);
        r = r.child(quiet("  ·  ".into())).child(text(format!("missing {}", app::missing_label(&c.missing_numbers, MISSING_SHOWN)))
            .font(th::ui(13.0, 400.0)).color(th::violet_hi())
            .help(format!("{} {} missing: {all}", c.missing, if c.missing == 1 { "episode" } else { "episodes" })));
    }
    if c.skipped > 0 {
        r = r.child(quiet("  ·  ".into())).child(quiet(skipped_label(c)).help(format!(
            "Not counted as missing: {} (filler or recap on MyAnimeList)",
            app::missing_label(&c.skipped_numbers, usize::MAX)
        )));
    }
    if c.airing {
        r = r.child(quiet("  ·  airing".into()));
    }
    r
}

/// "9 filler/recap skipped", "2 recaps skipped", "1 filler skipped": the gaps the count leaves
/// out, by what MyAnimeList calls them.
fn skipped_label(c: &anime_core::EpisodeCount) -> String {
    let recaps = c.skipped_numbers.iter().filter(|n| c.kinds.get(n).map(String::as_str) == Some("recap")).count() as i64;
    let what = match (c.skipped - recaps, recaps) {
        (_, 0) => "filler",
        (0, 1) => "recap",
        (0, _) => "recaps",
        _ => "filler/recap",
    };
    format!("{} {what} skipped", c.skipped)
}

/// A small, quiet tag for a filler or recap episode (beside its sub-line).
fn type_tag(kind: &str) -> El {
    let label = if kind == "recap" { "Recap" } else { "Filler" };
    el().h(18.0).px(7.0).center().radius(9.0)
        .fill(th::violet().alpha(0.06)).border(1.0, th::violet_hi().alpha(0.20))
        .help(if kind == "recap" { "Recap episode (MyAnimeList)" } else { "Filler episode (MyAnimeList)" })
        .child(text(label).font(th::ui(10.5, 600.0).tracking(0.4)).color(th::text_3()))
}

/// The watched toggle: an empty ring that lights into the eclipse bead.
fn watched_toggle(e: &Episode) -> El {
    let (id, on) = (e.id, e.watched);
    let mut b = el().key(format!("w-{id}")).size(36.0, 36.0).radius(18.0).center().cursor(Cursor::Pointer)
        .hover_alone().hover(Color::WHITE.alpha(0.08)).press_scale(0.88).motion(motion::SNAPPY)
        .focusable(true).role("checkbox").label(if on { "Watched" } else { "Mark watched" }).help(if on { "Watched — click to unmark" } else { "Mark watched" })
        .on_press(move |s: &mut App| {
            if let Some(d) = &mut s.detail
                && let Some(x) = d.t.episodes.iter_mut().find(|x| x.id == id)
            {
                x.watched = !on;
                x.position_ms = 0;
                x.resume_label = None;
            }
            s.send(Req::SetEpisodeWatched(id, !on));
        });
    b = if on {
        b.child(el().size(24.0, 24.0).radius(12.0).center().fill(th::violet()).border(1.5, th::violet_hi())
            .shadow(0.0, 16.0, th::violet().alpha(0.85))
            .child(text("✓").font(th::ui(12.0, 700.0)).color(Color::WHITE)))
    } else {
        b.child(el().size(22.0, 22.0).radius(11.0).border(1.8, th::text_3()))
    };
    th::ring(b, 2.0)
}

fn heart(e: &Episode) -> El {
    let (id, on) = (e.id, e.favorite);
    let b = el().key(format!("h-{id}")).size(36.0, 36.0).radius(18.0).center().cursor(Cursor::Pointer)
        .hover_alone().hover(th::heart().alpha(0.12)).press_scale(0.85).motion(motion::POP)
        .focusable(true).role("checkbox").label(if on { "Favorite" } else { "Add to favorites" }).help(if on { "Remove ♥" } else { "Favorite ♥" })
        .on_press(move |s: &mut App| {
            if let Some(d) = &mut s.detail
                && let Some(x) = d.t.episodes.iter_mut().find(|x| x.id == id)
            {
                x.favorite = !on;
            }
            s.send(Req::SetEpisodeFavorite(id, !on));
            s.toast(if on { "♥  Removed from favorites" } else { "♥  Added to favorites" });
        })
        .child(text(if on { "♥" } else { "♡" }).font(th::ui(17.0, 600.0)).color(if on { th::heart() } else { th::text_3() })
            .shadow(0.0, if on { 14.0 } else { 0.0 }, th::heart().alpha(if on { 0.7 } else { 0.0 })));
    th::ring(b, 2.0)
}

fn episode_row(s: &App, e: &Episode) -> El {
    let id = e.id;
    let missing = e.missing;
    let partial = !e.watched && e.position_ms > 0 && e.duration_ms > 0;
    // the thumbnail is what flies into the player when the row is pressed
    let mut thumb = el().key(format!("ep-still-{id}")).matched(format!("ep-still-{id}")).w(150.0).h(84.0).radius(12.0).clip_rounded(12.0)
        .fill(th::surface_hi()).border(1.0, th::line());
    match s.ep_thumbs.get(&id).map(|(_, i)| i) {
        Some(img) => thumb = thumb.child(el().absolute(0.0, 0.0).w_full().h_full().pixels_fit(img.pixels(), SurfaceFit::Fill)),
        None => {
            thumb = thumb.child(el().absolute(0.0, 0.0).w_full().h_full().linear_gradient(2.5, [(0.0, th::indigo().alpha(0.8)), (1.0, th::surface())]))
                .child(el().absolute(0.0, 0.0).w_full().h_full().center()
                    .child(text(app::ep_label(e)).font(th::display(15.0)).color(th::violet_hi().alpha(0.55))));
        }
    }
    thumb = thumb
        .child(el().absolute(0.0, 0.0).w_full().h_full().fill(Color::BLACK.alpha(0.35)).center().group_opacity(0.0, 1.0)
            .child(el().size(38.0, 38.0).radius(19.0).center().fill(th::violet().alpha(0.9)).shadow(0.0, 22.0, th::violet().alpha(0.8))
                .child(text("▶").font(th::ui(12.0, 600.0)).color(Color::WHITE))));
    if partial {
        let frac = e.position_ms as f32 / e.duration_ms as f32;
        thumb = thumb.child(el().absolute(8.0, 74.0).child(progress_h(frac, 134.0, 4.0)));
    }
    if e.watched {
        thumb = thumb.child(el().absolute(0.0, 0.0).w_full().h_full().fill(th::bg().alpha(0.35)));
    }

    let sub = if e.missing {
        text("File missing").font(th::ui(12.5, 400.0)).color(th::rose().alpha(0.8))
    } else if partial {
        text(format!("Resume at {}  ·  {} left", e.resume_label.clone().unwrap_or_default(), clock(e.duration_ms - e.position_ms)))
            .font(th::ui(12.5, 600.0)).color(th::violet_hi())
    } else if e.watched {
        text("Watched").font(th::ui(12.5, 400.0)).color(th::text_3())
    } else if e.duration_ms > 0 {
        text(clock(e.duration_ms)).font(th::ui(12.5, 400.0)).color(th::text_3())
    } else {
        text(if app::is_oped(e) { "Opening / ending" } else { "Not started" }).font(th::ui(12.5, 400.0)).color(th::text_3())
    };
    let sub = match e.episode_type.as_deref().filter(|_| !e.missing) {
        Some(kind) => row().gap(8.0).items_center().min_w(0.0).child(type_tag(kind)).child(sub),
        None => sub,
    };

    let body = row().key(format!("ep-row-{id}")).w_full().h(108.0).px(14.0).gap(20.0).items_center().radius(20.0)
        .fill(th::surface().alpha(0.5)).border(1.0, th::line())
        .hover(Color::WHITE.alpha(0.035)).hover_group().cursor(if e.missing { Cursor::Default } else { Cursor::Pointer })
        .press_scale(0.99).motion(motion::SNAPPY)
        .focusable(!e.missing).role("button").label(format!("{} {}", app::ep_label(e), app::ep_title(e)))
        .on_hover_change(move |s: &mut App, on: bool, tx: &mut Tx| {
            if !missing {
                playback::hover_intent(s, id, on, tx);
            } else {
                tx.live_only();
            }
        })
        .on_press_tx(move |s: &mut App, tx: &mut Tx| {
            let missing = s.detail.as_ref().and_then(|d| d.t.episodes.iter().find(|x| x.id == id)).is_some_and(|x| x.missing);
            if missing {
                s.toast_error("That file is missing from disk");
            } else {
                app::play_episode(s, id, tx);
            }
        })
        .child(thumb)
        .child(el().w(84.0).child(text(app::ep_label(e)).font(th::ui(17.0, 600.0).features("'tnum' 1"))
            .color(if e.watched { th::text_3() } else { th::violet_hi() })))
        .child(col().grow(1.0).min_w(0.0).gap(7.0)
            .child(text(app::ep_title(e)).font(th::ui(14.5, 600.0)).color(if e.watched { th::text_2() } else { th::text() }).group_color(th::text()).truncate().help_when_truncated(app::ep_title(e)))
            .child(sub))
        .child(watched_toggle(e))
        .child(heart(e));
    let body = if e.missing { body.dim(0.55) } else { body };
    // virtual rows space themselves with padding, not stack gaps
    row().w_full().pb(12.0).child(th::ring(body, 3.0))
}

fn episodes(s: &App, reduced: bool) -> El {
    let eps = app::visible_episodes(s);
    if s.detail.is_none() {
        // the data is a moment away: quiet placeholders where the rows will be
        return col().w_full().gap(12.0).children((0..4).map(|i| {
            el().key(format!("ep-ghost-{i}")).w_full().h(108.0).radius(20.0).fill(th::surface().alpha(0.35)).border(1.0, th::line())
                .cycle(rune::Cycle { period: 1.6, phase: i as f32 * 0.15, stops: &[(0.0, 0.5), (0.5, 1.0), (1.0, 0.5)], still: 0.8, fps: 30.0 })
        }));
    }
    if eps.is_empty() {
        return text("No episodes here yet.").font(th::ui(14.0, 400.0)).color(th::text_3());
    }
    let thumbs: Rc<Vec<(i64, Option<String>)>> = Rc::new(eps.iter().map(|e| (e.id, e.thumb_path.clone())).collect());
    let keys: Rc<Vec<i64>> = Rc::new(eps.iter().map(|e| e.id).collect());
    let ver = (s.tab, s.fav_only, keys.len(), s.detail.as_ref().map(|d| d.t.id));
    let k2 = keys.clone();
    // one list per tab, so a tab change replaces it: the new one comes in from the side the
    // tab sits on and the old one leaves the other way
    let tag = match s.tab { Some(Tab::Season(n)) => format!("eps-s{n}"), Some(Tab::OpEd) => "eps-oped".into(), None => "eps".into() };
    let mut list = col().key(tag).w_full();
    if !reduced {
        let d = SLIDE * s.tab_dir;
        list = list.transition(Transition::asymmetric(
            Transition::offset(d, 0.0).combined(Transition::opacity()),
            Transition::offset(-d, 0.0).combined(Transition::opacity()),
        ));
    }
    list.growth(GrowthSpec::default())
        .virtual_rows(keys.len(), 120.0,
            move |_: &App, i| format!("ep-{}", k2[i]).into(),
            move |s: &App, i| {
                let eps = app::visible_episodes(s);
                match eps.get(i) {
                    Some(e) => episode_row(s, e),
                    None => el(),
                }
            })
        .virtual_rows_version(ver)
        .on_visible_rows(move |s: &mut App, r: std::ops::Range<usize>| {
            let lo = r.start.saturating_sub(6);
            let hi = (r.end + 8).min(thumbs.len());
            app::load_ep_thumbs(s, &thumbs[lo.min(hi)..hi])
        })
}

fn menu_item(key: &str, label: String, f: impl Fn(&mut App) + 'static) -> El {
    th::ring(row().key(key).w_full().h(40.0).px(14.0).items_center().radius(12.0).cursor(Cursor::Pointer)
        .focusable(true).role("menuitem").label(label.clone())
        .hover(th::violet().alpha(0.22)).focus_highlight(th::violet().alpha(0.22))
        .on_press(move |s: &mut App| {
            f(s);
            s.menu_open = false;
        })
        .child(text(label).font(th::ui(13.5, 600.0)).color(th::text())), 1.0)
}

/// How many missing numbers (or runs of them) the tabs bar names before "…".
const MISSING_SHOWN: usize = 6;

/// The glass bulk-actions menu under "Season actions".
fn bulk_menu(s: &App, id: i64) -> El {
    let Some(d) = &s.detail else { return el() };
    // what the header's "N missing" sums: the Missing wall lists the show while it is above 0
    let missing: i64 = d.t.season_mappings.iter().filter_map(|m| m.count.as_ref()).chain(d.t.title_count.as_ref()).map(|c| c.missing).sum();
    let hidden = s.title(id).is_some_and(|t| t.missing_hidden);
    let scoped = d.tabs.len() > 1 && !s.fav_only;
    let scope = match (scoped, s.tab) {
        (true, Some(t)) => app::tab_label(&d.t, t),
        _ => "all episodes".into(),
    };
    let tab = if scoped { s.tab } else { None };
    let oped_ids: Vec<i64> = d.t.episodes.iter().filter(|e| app::is_oped(e)).map(|e| e.id).collect();
    // a season or the whole show answers with an Undo toast; the OP/ED tab is a plain toast
    let mark = move |s: &mut App, watched: bool, text: String| {
        match tab {
            Some(Tab::OpEd) => {
                s.send(Req::SetEpisodesWatched(oped_ids.clone(), watched));
                s.toast(text);
            }
            Some(Tab::Season(n)) => s.send(Req::BulkWatched { title: id, watched, season: Some(n), text }),
            None => s.send(Req::BulkWatched { title: id, watched, season: None, text }),
        }
    };
    let (m1, m2) = (mark.clone(), mark);
    let scope2 = scope.clone();
    col().key("bulk-menu").w(300.0).padding(8.0).gap(2.0).radius(18.0)
        .fill(th::surface_hi().alpha(0.94)).backdrop_blur(24.0)
        .border(1.0, th::violet_hi().alpha(0.22))
        .shadow(18.0, 50.0, Color::BLACK.alpha(0.6))
        .role("menu").focus_group()
        .anchored("bulk-btn", Side::Bottom, Align::Start, 10.0)
        .modal(true, |s: &mut App| s.menu_open = false)
        .transition(Transition::scale(0.94).combined(Transition::offset(0.0, -6.0)))
        .motion(motion::SNAPPY)
        .child(text(scope.to_uppercase()).font(th::kicker()).color(th::violet_hi()).px(14.0).py(8.0).truncate())
        .child(menu_item("bulk-watched", format!("✓   Mark {} watched", short(&scope)), move |s| {
            m1(s, true, format!("✓  {} marked watched", scope2));
        }))
        .child(menu_item("bulk-unwatched", format!("↺   Mark {} unwatched", short(&scope)), {
            let scope = scope.clone();
            move |s| {
                m2(s, false, format!("↺  {} reset", scope));
            }
        }))
        .child(el().w_full().h(1.0).my(6.0).fill(th::line()))
        .child(menu_item("bulk-all-watched", "✓   Mark the whole series watched".into(), move |s| {
            s.send(Req::BulkWatched { title: id, watched: true, season: None, text: "✓  Whole series marked watched".into() });
        }))
        .child(menu_item("bulk-all-reset", "↺   Reset the whole series".into(), move |s| {
            s.send(Req::BulkWatched { title: id, watched: false, season: None, text: "↺  Whole series reset".into() });
        }))
        .children((missing > 0).then(|| [
            el().w_full().h(1.0).my(6.0).fill(th::line()),
            missing_item(id, hidden),
        ]).into_iter().flatten())
}

/// "Don't list in Missing" (gaps that are meant, or false), or "List in Missing again".
fn missing_item(id: i64, hidden: bool) -> El {
    let label = if hidden { "↺   List in Missing again" } else { "✕   Don't list in Missing" };
    menu_item("missing-hide", label.into(), move |s| {
        // the wall follows at once; the store's refetch confirms it
        if let Some(t) = s.titles.iter_mut().find(|t| t.id == id) {
            t.missing_hidden = !hidden;
        }
        s.titles_rev += 1;
        s.send(Req::SetMissingHidden(id, !hidden));
        s.toast(if hidden { "↺  Listed in Missing again" } else { "Kept off the Missing wall" });
    })
}

fn short(scope: &str) -> String {
    if scope == "all episodes" { "all episodes".into() } else { "this tab".into() }
}

/// How far a season's episode list slides as it replaces another.
const SLIDE: f32 = 72.0;

pub fn view(s: &App, id: i64, width: f32, reduced: bool) -> El {
    let back = th::ring(row().key("detail-back").h(38.0).px(16.0).gap(8.0).items_center().radius(19.0)
        .fill(Color::WHITE.alpha(0.06)).border(1.0, Color::WHITE.alpha(0.12)).backdrop_blur(14.0)
        .hover(Color::WHITE.alpha(0.07)).press_scale(0.95).motion(motion::SNAPPY).cursor(Cursor::Pointer)
        .focusable(true).role("button").label("Back").help("Back (Esc)")
        .on_press_tx(|s: &mut App, tx: &mut Tx| app::back(s, tx))
        .child(text("←").font(th::ui(14.0, 600.0)).color(th::text()))
        .child(text(back_label(s)).font(th::ui(13.0, 600.0)).color(th::text())), 3.0);
    // the season tabs stick to the top of the scroll view on a glass band, full width, with a
    // hairline and a soft shadow while stuck; the page's sections pad themselves so the band can
    // run edge to edge
    let tabs = col().key("tabs-sticky").w_full().px(PAD).py(12.0)
        .fill(th::bg().alpha(0.80)).backdrop_blur(24.0)
        .sticky_top(0.0)
        .stuck_shadow(rune::Shadow { y: 0.5, color: th::violet_hi().alpha(0.16), ..Default::default() })
        .stuck_shadow(rune::Shadow { y: 12.0, blur: 34.0, color: Color::BLACK.alpha(0.5), ..Default::default() })
        .child(tabs_bar(s));
    let content = col().w_full().pt(4.0).pb(110.0).gap(18.0)
        .child(row().px(PAD).child(back))
        .child(col().w_full().px(PAD).pt(12.0).pb(16.0).child(header(s, id, width, reduced)))
        .child(tabs)
        .child(col().w_full().px(PAD).pt(4.0).child(episodes(s, reduced)));
    let page = col().key(Screen::Details(id).scroll_key()).grow(1.0).min_h(0.0).w_full()
        .scroll(ScrollSpec { stick_bottom: false })
        .child(content);
    let mut root = col().key(format!("details-{id}")).grow(1.0).min_h(0.0).w_full().child(page);
    if s.menu_open {
        root = root.child(bulk_menu(s, id));
    }
    root
}

#[cfg(test)]
mod tests {
    use super::next_up;
    use anime_core::Episode;

    fn ep(n: i64, watched: bool, episode_type: Option<&str>) -> Episode {
        Episode {
            id: n,
            season: 1,
            episode_number: n as f64,
            episode_end: None,
            file_name: format!("Lanternmoor - {n:02}.mkv"),
            file_path: format!("x:/Lanternmoor/Lanternmoor - {n:02}.mkv"),
            display_title: format!("Episode {n}"),
            watched,
            position_ms: 0,
            duration_ms: 1_440_000,
            progress_pct: 0,
            resume_label: None,
            thumb_url: String::new(),
            thumb_path: None,
            missing: false,
            kind: None,
            favorite: false,
            episode_type: episode_type.map(String::from),
        }
    }

    /// Season 9 is an extras folder here.
    fn real(n: i64) -> bool {
        n != 9
    }

    #[test]
    fn play_next_passes_over_filler_and_recap_only_when_asked() {
        let eps = vec![ep(1, true, None), ep(2, false, Some("filler")), ep(3, false, Some("recap")), ep(4, false, None)];
        assert_eq!(next_up(&eps, &real, false, false).map(|x| x.0), Some(2));
        assert_eq!(next_up(&eps, &real, false, true).map(|x| x.0), Some(4));
        // a filler already started still resumes
        let mut started = eps.clone();
        started[1].position_ms = 60_000;
        assert_eq!(next_up(&started, &real, false, true).map(|x| x.0), Some(2));
        // nothing but filler left: watch again from the first story episode
        let only_filler = vec![ep(1, true, None), ep(2, false, Some("filler"))];
        assert_eq!(next_up(&only_filler, &real, false, true), Some((1, "Watch again".to_string())));
        let filler_first = vec![ep(1, false, Some("filler")), ep(2, true, None)];
        assert_eq!(next_up(&filler_first, &real, false, true), Some((2, "Watch again".to_string())));
        assert_eq!(next_up(&filler_first, &real, false, false).map(|x| x.0), Some(1), "not skipping: the filler is next");
        // a title of nothing but filler still has something to watch again
        let all_filler = vec![ep(1, true, Some("filler")), ep(2, true, Some("recap"))];
        assert_eq!(next_up(&all_filler, &real, false, true), Some((1, "Watch again".to_string())));
        // watching again never starts at a creditless opening, a special or an extras folder
        let mut opening = ep(1, true, None);
        opening.kind = Some("oped".into());
        let mut special = ep(2, true, None);
        special.season = 0;
        let mut extra = ep(3, true, None);
        extra.season = 9;
        let mut extras = vec![opening, special, extra, ep(4, true, Some("filler")), ep(5, true, None)];
        assert_eq!(next_up(&extras, &real, false, true), Some((5, "Watch again".to_string())));
        assert_eq!(next_up(&extras, &real, false, false), Some((4, "Watch again".to_string())));
        extras.truncate(3);
        assert_eq!(next_up(&extras, &real, false, true).map(|x| x.0), Some(2), "no story episode: a special before an opening");
    }
}
