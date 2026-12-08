//! Home: the Continue spotlight hero, the Continue carousel and the poster wall. While you
//! search, the hero and carousel step aside and the wall becomes the results. Once both have
//! scrolled away, the Continue dock springs down under the topbar: a full-width band the wall
//! scrolls under, which opens into every episode in progress (the "Sticky Continue Watching"
//! setting), and springs away when Continue Watching is back.

use crate::app::{self, App, ContinueItem, Origin, Screen};
use crate::components::eclipse::empty_state;
use crate::components::poster::{self, Badge, PAD};
use crate::components::strip::{self, Arrows, Strip};
use crate::components::widgets::{glass_button, kicker, primary_button, progress, progress_h, section_head, section_head_count};
use crate::playback;
use crate::theme as th;
use rune::tok::motion;
use rune::{Color, Curve, Cursor, Easing, El, ScrollPos, ScrollSpec, SurfaceFit, Transition, Tx, col, el, row, text};
use std::f32::consts::{FRAC_PI_2, PI};

pub fn clock(ms: i64) -> String {
    let m = ms.max(0) / 60_000;
    if m >= 60 { format!("{}h {:02}m", m / 60, m % 60) } else { format!("{m}m") }
}

/// The hero's height: a streaming spotlight, wide art across the page.
const HERO_H: f32 = 440.0;
/// The hero art's slow drift in each time Home shows it: how far it zooms, and how long it takes.
pub const DRIFT_SCALE: f32 = 1.06;
pub const DRIFT_S: f32 = 14.0;
/// How much taller than the hero its art is, so it can sit back under the scroll (parallax)
/// without showing an edge; the art moves at 0.22 of the page's speed, up to this far.
const PARALLAX: f32 = 80.0;
/// A poster's width over its height, and how far the hero's key-art poster fades in from its left edge.
const POSTER_ASPECT: f32 = 2.0 / 3.0;
const KEY_ART_FEATHER: f32 = 170.0;

/// The page's top padding and the gap between its sections.
const PAGE_TOP: f32 = 4.0;
const SECTION_GAP: f32 = 34.0;

/// The Home scroll offset past which the Continue dock shows: once all of Continue Watching (the
/// hero, and the carousel under it when there is one, `cont_h` tall) has gone under the dock, so
/// the dock never repeats what is still on screen.
pub fn dock_after(s: &App) -> f32 {
    let hero_end = PAGE_TOP + HERO_H;
    if s.cont.len() > 1 && s.cont_h > 0.0 {
        hero_end + SECTION_GAP + s.cont_h - DOCK_H
    } else {
        hero_end - DOCK_H
    }
}
/// The Continue dock's closed height, and an open card's width.
const DOCK_H: f32 = 54.0;
const DOCK_CARD_W: f32 = 340.0;

/// Continue Watching's row under the hero: its scroll key, card gap and card widths.
const CONT_ROW: &str = "cont-row";
const CONT_GAP: f32 = 22.0;
const CONT_W: f32 = 304.0;
const CONT_MIN_W: f32 = 270.0;
const CONT_MAX_W: f32 = 360.0;
/// The open dock's row.
const DOCK_ROW: &str = "dock-row";

fn cont_strip(s: &mut App) -> &mut Strip {
    &mut s.cont_strip
}

fn dock_strip(s: &mut App) -> &mut Strip {
    &mut s.dock_strip
}

/// The Continue spotlight. Its backdrop is the series' AniList banner (wide key art) under a
/// violet-night grade; with no banner, the series poster blurred huge and graded, with the
/// crisp poster floating on the right. Never an episode frame: those are low-resolution
/// stills from the middle of a scene.
fn hero(s: &App, c: &ContinueItem, hero_w: f32, reduced: bool) -> El {
    let frac = c.position_ms as f32 / c.duration_ms.max(1) as f32;
    let left = clock(c.duration_ms - c.position_ms);
    let title_id = c.title;
    let ready = |i: &&rune::Image| i.is_ready() && i.error().is_none();
    let banner = s.banners.get(&title_id).map(|(_, i)| i).filter(ready);
    let poster = s.posters.get(&title_id).map(|(_, i)| i).filter(ready);
    let mut card = el().key("hero").w_full().h(HERO_H).radius(30.0).clip_rounded(30.0).fill(th::surface())
        .border(1.0, th::line()).shadow(24.0, 70.0, Color::BLACK.alpha(0.6))
        .transition(Transition::opacity().combined(Transition::scale(0.98)));
    // the art lives: it sits back under the scroll (parallax) and drifts slowly in and out
    let alive = |e: El| -> El {
        if reduced {
            return e;
        }
        e.origin(0.5, 0.5)
            .live_offset(&s.hero_par)
            .live_scale(s.hero_drift.smooth_with(Curve::tween(DRIFT_S, Easing::cubic(0.2, 0.0, 0.2, 1.0))))
    };
    match (banner, poster) {
        (Some(img), _) => {
            // keyed by the art, so a banner that arrives (or changes) dissolves in
            card = card.child(alive(el().key(format!("hero-art-b{title_id}")).absolute(0.0, -PARALLAX).w_full().h(HERO_H + PARALLAX)
                .pixels_fit(img.pixels(), SurfaceFit::Fill)
                .transition(Transition::opacity()).motion(motion::CALM)));
        }
        (None, Some(img)) => {
            card = card.child(alive(el().key(format!("hero-art-p{title_id}")).absolute(-80.0, -80.0 - PARALLAX).w(hero_w + 160.0).h(HERO_H + 160.0 + PARALLAX)
                .pixels_fit(img.pixels(), SurfaceFit::Fill).blur(42.0).opacity(0.72)
                .transition(Transition::opacity()).motion(motion::CALM)));
            // the poster as key art, the way a banner sits: upright, full height, flush with the
            // right edge, its left edge melting into the wash (drawn near its own size, so sharp)
            let (ph, pw) = (HERO_H + PARALLAX, ((HERO_H + PARALLAX) * POSTER_ASPECT).round());
            card = card.child(alive(el().key(format!("hero-art-k{title_id}")).absolute(hero_w - pw, -PARALLAX).w(pw).h(ph)
                .clip_fade_linear(KEY_ART_FEATHER, 0.0, 0.0, 0.0)
                .transition(Transition::opacity()).motion(motion::CALM)
                .child(el().absolute(0.0, 0.0).w_full().h_full().pixels_fit(img.pixels(), SurfaceFit::Fill))));
        }
        (None, None) => {
            card = card.child(el().absolute(0.0, 0.0).w_full().h_full().linear_gradient(2.6, [(0.0, th::indigo()), (1.0, th::surface())]));
        }
    }
    // the violet-night grade: deep on the left where the words sit, fading into the page at the
    // bottom, an indigo wash over everything and a soft violet light low on the right
    card = card
        .child(el().absolute(0.0, 0.0).w_full().h_full().fill(th::bg().alpha(0.14)))
        .child(el().absolute(0.0, 0.0).w_full().h_full().fill(th::indigo().alpha(0.28)))
        .child(el().absolute(0.0, 0.0).w_full().h_full().linear_gradient(FRAC_PI_2, [
            (0.0, th::bg().alpha(0.95)), (0.26, th::bg().alpha(0.84)), (0.50, th::bg().alpha(0.42)), (0.78, th::bg().alpha(0.06)), (1.0, th::bg().alpha(0.0)),
        ]))
        .child(el().absolute(0.0, 0.0).w_full().h_full().linear_gradient(PI, [
            (0.0, th::bg().alpha(0.30)), (0.22, Color::TRANSPARENT), (0.62, Color::TRANSPARENT), (1.0, th::bg().alpha(0.88)),
        ]))
        .child(el().absolute(0.0, 0.0).w_full().h_full().radial_gradient([0.86, 0.78], [620.0, 380.0], [
            (0.0, th::violet().alpha(0.22)), (0.6, th::violet().alpha(0.06)), (1.0, Color::TRANSPARENT),
        ]))
        .child(el().absolute(0.0, 0.0).w_full().h_full().radius(30.0).border(1.0, th::violet_hi().alpha(0.10)));
    let episode = c.episode;
    let mut ep_line = row().gap(12.0).items_center()
        .child(text(format!("S{} · E{}", c.season, c.number)).font(th::ui(16.0, 600.0).features("'tnum' 1")).color(th::violet_hi()));
    if let Some(t) = &c.ep_title {
        ep_line = ep_line.child(text(t.clone()).font(th::ui(17.0, 600.0)).color(th::text()).truncate().help_when_truncated(t.clone()).max_w(560.0));
    }
    let info = col().absolute(60.0, 0.0).h_full().w(660.0).justify_center().gap(14.0)
        .child(crate::components::widgets::kicker("CONTINUE WATCHING"))
        .child(text(c.name.clone()).font(th::ui(46.0, 600.0).tracking(-0.6)).color(th::text()).max_lines(2).help_when_truncated(c.name.clone()))
        .child(ep_line)
        .child(el().h(2.0))
        .child(row().gap(14.0).items_center()
            .child(progress(frac, 360.0))
            .child(text(format!("{left} left")).font(th::ui(13.0, 600.0).features("'tnum' 1")).color(th::text_2())))
        .child(el().h(12.0))
        .child(row().gap(12.0)
            .child(primary_button("hero-resume", "Resume", Some("▶")).on_press_tx(move |s: &mut App, tx: &mut Tx| app::play_episode(s, episode, tx))
                .on_hover_change(move |s: &mut App, on: bool, tx: &mut Tx| playback::hover_intent(s, episode, on, tx)))
            .child(glass_button("hero-details", "Details").on_press_tx(move |s: &mut App, tx: &mut Tx| app::open_title(s, title_id, Origin::Hero, tx))));
    card.child(info)
}

fn continue_card(s: &App, c: &ContinueItem, cw: f32) -> El {
    let frac = c.position_ms as f32 / c.duration_ms.max(1) as f32;
    let ch = (cw * 9.0 / 16.0).round();
    let mut pic = el().key(format!("cont-pic-{}", c.episode)).w(cw).h(ch).radius(18.0).clip_rounded(18.0).fill(th::surface()).border(1.0, th::line());
    if let Some(img) = s.thumbs.get(&c.episode).map(|(_, i)| i) {
        pic = pic.child(el().key(format!("ep-still-{}", c.episode)).matched(format!("ep-still-{}", c.episode))
            .absolute(0.0, 0.0).w_full().h_full().pixels_fit(img.pixels(), SurfaceFit::Fill));
    }
    let (episode, title) = (c.episode, c.title);
    pic = pic
        .child(el().absolute(0.0, 0.0).w_full().h_full().linear_gradient(PI, [(0.5, Color::TRANSPARENT), (1.0, Color::BLACK.alpha(0.72))]))
        // a play glyph and a violet edge rise on hover
        .child(el().absolute(0.0, 0.0).w_full().h_full().center().group_opacity(0.0, 1.0)
            .child(el().size(54.0, 54.0).radius(27.0).center().fill(th::violet().alpha(0.85)).shadow(0.0, 30.0, th::violet().alpha(0.8))
                .child(text("▶").font(th::ui(16.0, 600.0)).color(Color::WHITE))))
        // the hover edge in the poster's own colour once its light is read (`app::Glance`)
        .child(el().absolute(0.0, 0.0).w_full().h_full().radius(18.0)
            .border(1.5, s.glance.palettes.get(&title).map_or(th::violet_hi(), |l| l.main).alpha(0.85)).group_opacity(0.0, 1.0))
        .child(el().absolute(14.0, ch - 20.0).child(progress(frac, cw - 28.0)));
    pic = pic
        .child(el().absolute(cw - 38.0, 10.0).size(28.0, 28.0).radius(14.0).center().fill(th::bg().alpha(0.7)).backdrop_blur(8.0)
            .hover(Color::WHITE.alpha(0.12)).cursor(Cursor::Pointer).group_opacity(0.0, 1.0)
            .role("button").label("Hide from Continue Watching").help("Hide from Continue Watching")
            .on_press(move |s: &mut App| {
                s.cont.retain(|x| x.title != title);
                s.send(crate::data::Req::HideContinue(title));
                s.toast("Hidden from Continue Watching");
            })
            .child(text("✕").font(th::ui(11.0, 700.0)).color(th::text())));
    // the picture is the card: it alone hovers, presses and takes focus (and lends the room its
    // light); the words beneath are its caption, not more of the button
    let pic = pic.hover_group().cursor(Cursor::Pointer)
        .press_scale(0.97).motion(motion::SNAPPY).focusable(true).role("button").label(format!("Resume {}", c.name))
        .on_drag(strip::on_drag(cont_strip, CONT_ROW))
        .on_press_tx(move |s: &mut App, tx: &mut Tx| app::play_episode(s, episode, tx))
        .on_hover_change(move |s: &mut App, on: bool, tx: &mut Tx| {
            playback::hover_intent(s, episode, on, tx);
            app::glance_hover(&s.glance.hover, &s.glance.left, app::Spot { title, shelf: app::Shelf::Continue }, on, tx);
        });
    col().key(format!("cont-{}", c.episode)).gap(10.0)
        .transition(Transition::scale(0.9))
        .child(th::ring(pic, 5.0))
        // the title is a link to the same place, as wide as its words (not the line)
        .child(el().self_start().max_w(cw).hover_group().cursor(Cursor::Pointer)
            .on_press_tx(move |s: &mut App, tx: &mut Tx| app::play_episode(s, episode, tx))
            .child(text(c.name.clone()).font(th::ui(14.0, 600.0)).color(th::text_2()).group_color(th::text()).truncate().help_when_truncated(c.name.clone()).max_w(cw)))
        .child({
            let ep = match &c.ep_title {
                Some(t) => format!("S{} · E{}  ·  {t}", c.season, c.number),
                None => format!("S{} · E{}", c.season, c.number),
            };
            text(ep.clone()).font(th::ui(12.5, 400.0)).color(th::text_3()).truncate().help_when_truncated(ep).w(cw)
        })
        .child(text(format!("{} left", clock(c.duration_ms - c.position_ms))).font(th::ui(12.0, 400.0)).color(th::text_3().alpha(0.8)))
}

/// The chevron that opens the dock: two strokes, turning over as it opens.
fn chevron(open: bool) -> El {
    let c = th::text_2();
    el().size(14.0, 14.0).rotate(if open { PI } else { 0.0 }).motion(motion::SNAPPY)
        .child(el().absolute(1.2, 6.0).size(7.0, 1.8).radius(0.9).fill(c).rotate(0.785))
        .child(el().absolute(5.8, 6.0).size(7.0, 1.8).radius(0.9).fill(c).rotate(-0.785))
}

/// One episode in the open dock: its still (progress along its foot, a play glyph on hover),
/// the series, "S1 · E3 · title" and the time left. A press plays it; resting on it warms it.
fn dock_card(s: &App, c: &ContinueItem, i: usize) -> El {
    let frac = (c.position_ms as f32 / c.duration_ms.max(1) as f32).clamp(0.0, 1.0);
    let (episode, title) = (c.episode, c.title);
    let (pw, ph) = (128.0, 72.0);
    let mut pic = el().key(format!("dock-pic-{episode}")).w(pw).h(ph).radius(11.0).clip_rounded(11.0).fill(th::surface_hi()).border(1.0, th::line());
    if let Some(img) = s.thumbs.get(&episode).map(|(_, i)| i) {
        pic = pic.child(el().key(format!("ep-still-{episode}")).matched(format!("ep-still-{episode}"))
            .absolute(0.0, 0.0).w_full().h_full().pixels_fit(img.pixels(), SurfaceFit::Fill));
    } else {
        pic = pic.child(el().absolute(0.0, 0.0).w_full().h_full().linear_gradient(2.5, [(0.0, th::indigo()), (1.0, th::surface())]));
    }
    pic = pic
        .child(el().absolute(0.0, 0.0).w_full().h_full().linear_gradient(PI, [(0.55, Color::TRANSPARENT), (1.0, Color::BLACK.alpha(0.7))]))
        .child(el().absolute(0.0, 0.0).w_full().h_full().center().group_opacity(0.0, 1.0)
            .child(el().size(30.0, 30.0).radius(15.0).center().fill(th::violet().alpha(0.88)).shadow(0.0, 18.0, th::violet().alpha(0.8))
                .child(text("▶").font(th::ui(10.0, 600.0)).color(Color::WHITE))))
        .child(el().absolute(8.0, ph - 7.0).child(progress_h(frac, pw - 16.0, 3.0)));
    let line = match &c.ep_title {
        Some(t) => format!("S{} · E{} · {t}", c.season, c.number),
        None => format!("S{} · E{}", c.season, c.number),
    };
    let card = row().key(format!("dock-{episode}")).w(DOCK_CARD_W).padding(8.0).gap(14.0).items_center().radius(16.0)
        .fill(Color::WHITE.alpha(0.035)).border(1.0, th::line())
        .hover(th::violet().alpha(0.10)).hover_group().cursor(Cursor::Pointer)
        .press_scale(0.97).motion(motion::SNAPPY)
        .focusable(true).role("button").label(format!("Resume {}", c.name))
        .transition(Transition::offset(0.0, -10.0).combined(Transition::opacity()))
        .enter_delay(0.025 * i as f32)
        .on_drag(strip::on_drag(dock_strip, DOCK_ROW))
        .on_press_tx(move |s: &mut App, tx: &mut Tx| app::play_episode(s, episode, tx))
        .on_hover_change(move |s: &mut App, on: bool, tx: &mut Tx| {
            playback::hover_intent(s, episode, on, tx);
            app::glance_hover(&s.glance.hover, &s.glance.left, app::Spot { title, shelf: app::Shelf::Dock }, on, tx);
        })
        .child(pic)
        .child(col().grow(1.0).min_w(0.0).gap(5.0)
            .child(text(c.name.clone()).font(th::ui(13.5, 600.0)).color(th::text_2()).group_color(th::text()).truncate().help_when_truncated(c.name.clone()))
            .child(text(line.clone()).font(th::ui(12.0, 400.0)).color(th::text_3()).truncate().help_when_truncated(line))
            .child(text(format!("{} left", clock(c.duration_ms - c.position_ms))).font(th::ui(11.5, 600.0).features("'tnum' 1")).color(th::violet_hi().alpha(0.85))));
    th::ring(card, 4.0)
}

/// The Continue dock: past Continue Watching, a band springs down under the topbar, full width, the
/// topbar's second line rather than a card over the wall. Closed, it is one slim line: the
/// kicker with the count, the latest episode (its still, the series, "S1 · E3 · title"), the
/// time left and Resume, with a thread of progress light along its foot. A press anywhere else
/// on it (or the chevron) opens it downward into every episode in progress, a row of cards over
/// the wall; the chevron, a press on the line, Esc, or scrolling back to Continue Watching closes it.
fn dock(s: &App, width: f32) -> Option<El> {
    let c = s.cont.first()?;
    let open = s.dock_open;
    let frac = (c.position_ms as f32 / c.duration_ms.max(1) as f32).clamp(0.0, 1.0);
    let (episode, title_id) = (c.episode, c.title);
    let ready = |i: &&rune::Image| i.is_ready() && i.error().is_none();
    let mut chip = el().w(60.0).h(34.0).radius(8.0).clip_rounded(8.0).fill(th::surface_hi()).border(1.0, th::violet_hi().alpha(0.22));
    if let Some(img) = s.thumbs.get(&episode).map(|(_, i)| i).filter(ready) {
        // the still that flies into the player when Resume is pressed here
        chip = chip.child(el().key(format!("ep-still-{episode}")).matched(format!("ep-still-{episode}"))
            .absolute(0.0, 0.0).w_full().h_full().pixels_fit(img.pixels(), SurfaceFit::Fill));
    } else if let Some(img) = s.banners.get(&title_id).map(|(_, i)| i).filter(ready) {
        chip = chip.child(el().absolute(0.0, 0.0).w_full().h_full().pixels_fit(img.pixels(), SurfaceFit::Fill));
    } else {
        chip = chip.child(el().absolute(0.0, 0.0).w_full().h_full().linear_gradient(2.5, [(0.0, th::indigo()), (1.0, th::surface())]));
    }
    let line = match &c.ep_title {
        Some(t) => format!("S{} · E{} · {t}", c.season, c.number),
        None => format!("S{} · E{}", c.season, c.number),
    };
    let count = el().h(20.0).px(8.0).center().radius(10.0).fill(th::violet_lit().alpha(0.20)).border(1.0, th::sakura().alpha(0.45))
        .child(text(s.cont.len().to_string()).font(th::ui(11.0, 600.0).features("'tnum' 1")).color(th::lavender()));
    let latest = row().grow(1.0).min_w(0.0).gap(12.0).items_center()
        .child(chip)
        .child(text(c.name.clone()).font(th::ui(14.0, 600.0)).color(th::text()).truncate().help_when_truncated(c.name.clone()).max_w(300.0))
        .child(text(line.clone()).font(th::ui(12.5, 400.0)).color(th::text_2()).truncate().help_when_truncated(line).min_w(0.0).grow(1.0));
    let left = text(format!("{} left", clock(c.duration_ms - c.position_ms))).font(th::ui(12.0, 600.0).features("'tnum' 1")).color(th::text_3());
    let resume = th::ring(row().key("dock-resume").h(34.0).px(18.0).gap(8.0).items_center().radius(17.0).cursor(Cursor::Pointer)
        .linear_gradient(FRAC_PI_2, [(0.0, th::violet()), (1.0, th::violet_lit())])
        .shadow(0.0, 18.0, th::violet().alpha(0.45))
        .hover(Color::WHITE.alpha(0.08)).press(Color::BLACK.alpha(0.08)).press_scale(0.95).motion(motion::SNAPPY)
        .focusable(true).role("button").label(format!("Resume {}", c.name))
        .on_press_tx(move |s: &mut App, tx: &mut Tx| app::play_episode(s, episode, tx))
        .on_hover_change(move |s: &mut App, on: bool, tx: &mut Tx| playback::hover_intent(s, episode, on, tx))
        .child(text("▶").font(th::ui(10.0, 600.0)).color(Color::WHITE))
        .child(text("Resume").font(th::ui(13.0, 600.0)).color(Color::WHITE)), 3.0);
    let toggle = th::ring(el().key("dock-toggle").size(34.0, 34.0).radius(17.0).center().cursor(Cursor::Pointer)
        .fill(if open { th::violet().alpha(0.22) } else { Color::WHITE.alpha(0.06) })
        .border(1.0, if open { th::violet_hi().alpha(0.45) } else { Color::WHITE.alpha(0.12) })
        .hover(Color::WHITE.alpha(0.08)).press_scale(0.92).motion(motion::SNAPPY)
        .focusable(true).role("button").focus_selected(open)
        .label(if open { "Hide Continue Watching" } else { "Show all of Continue Watching" })
        .help(if open { "Hide" } else { "Show all" })
        .on_press(|s: &mut App| s.dock_open = !s.dock_open)
        .child(chevron(open)), 3.0);
    let inner = width - 2.0 * PAD;
    // the latest episode's progress, a thread of light along the line's foot
    let thread = el().absolute(PAD, DOCK_H - 2.0).w(inner).h(2.0).radius(1.0).fill(Color::WHITE.alpha(0.06)).inert()
        .child(el().w((inner * frac).max(2.0)).h(2.0).radius(1.0)
            .linear_gradient(FRAC_PI_2, [(0.0, th::violet()), (1.0, th::sakura())])
            .shadow(0.0, 10.0, th::violet().alpha(0.9)));
    let head = row().key("dock-head").w_full().h(DOCK_H).px(PAD).gap(18.0).items_center().cursor(Cursor::Pointer)
        .on_press(|s: &mut App| s.dock_open = !s.dock_open)
        .child(row().gap(10.0).items_center().child(kicker("CONTINUE WATCHING")).child(count))
        .child(el().w(1.0).h(22.0).fill(th::line()))
        .child(latest)
        .child(left)
        .child(resume)
        .child(toggle)
        .child(thread);
    let mut band = col().key("cont-dock").pin(Some(0.0), Some(0.0), Some(0.0), None).w_full()
        // dense tinted glass: Home already spends Rune's four backdrop blurs a frame (nav, search,
        // the cards' buttons), and a fifth would draw nothing at all
        .linear_gradient(PI, [(0.0, th::surface().alpha(0.97)), (1.0, th::bg().alpha(0.96))])
        .shadow(14.0, 40.0, Color::BLACK.alpha(0.55))
        .on_background_press(|_: &mut App| {})
        .transition(Transition::offset(0.0, -DOCK_H).combined(Transition::opacity()))
        .motion(rune::Spring::new(0.42, 0.12))
        .child(head);
    if open {
        let cards = row().gap(14.0).px(PAD).py(14.0).on_drag(strip::on_drag(dock_strip, DOCK_ROW))
            .children(s.cont.iter().enumerate().map(|(i, c)| dock_card(s, c, i)));
        let scroller = strip::page_scroller(&s.dock_strip, DOCK_ROW, 48.0).w_full().child(cards);
        // the arrows ride the cards' middle (a card is its 72-high still plus 8 of padding each side)
        let arrows = Arrows { size: 32.0, top: 14.0 + 44.0 - 16.0, inset: 12.0, labels: ("Earlier episodes", "More episodes") };
        band = band.child(strip::frame(&s.dock_strip, dock_strip, DOCK_ROW, scroller, arrows, None).key("dock-panel").w_full()
            .transition(Transition::offset(0.0, -14.0).combined(Transition::opacity())));
    }
    // the band's lower edge: a hairline that catches the violet
    band = band.child(el().pin(Some(0.0), None, Some(0.0), Some(0.0)).h(1.0).inert()
        .linear_gradient(FRAC_PI_2, [(0.0, Color::TRANSPARENT), (0.5, th::violet_hi().alpha(0.22)), (1.0, Color::TRANSPARENT)]));
    Some(band)
}

pub fn view(s: &App, width: f32, reduced: bool) -> El {
    let q = s.query();
    let ids = s.wall_ids(Screen::Home);
    let mut content = col().w_full().px(PAD).pt(PAGE_TOP).pb(110.0).gap(SECTION_GAP);
    if q.is_empty() {
        if let Some(c) = s.cont.first() {
            content = content.child(hero(s, c, width - 2.0 * PAD, reduced));
        }
        if s.cont.len() > 1 {
            // The hero holds the latest; the row holds the rest. They fill the width when they
            // fit at a comfortable size, and otherwise scroll at the usual one with arrows.
            let n = s.cont.len() - 1;
            let avail = width - 2.0 * PAD - 1.0;
            let fit = ((avail - CONT_GAP * (n as f32 - 1.0)) / n as f32).floor();
            let cw = if fit >= CONT_MIN_W { fit.min(CONT_MAX_W) } else { CONT_W };
            let ch = (cw * 9.0 / 16.0).round();
            let cards = row().gap(CONT_GAP).py(6.0).on_drag(strip::on_drag(cont_strip, CONT_ROW))
                .children(s.cont.iter().skip(1).map(|c| continue_card(s, c, cw)));
            let scroller = strip::page_scroller(&s.cont_strip, CONT_ROW, 56.0).w_full().child(cards);
            let arrows = Arrows { size: 40.0, top: 6.0 + ch / 2.0 - 20.0, inset: 10.0, labels: ("Earlier episodes", "More episodes") };
            content = content.child(col().key("cont-section").gap(16.0).transition(Transition::opacity())
                .on_layout(|s: &mut App, r: [f32; 4]| s.cont_h = r[3])
                .child(section_head_count("Continue watching", "cont-count", n, reduced))
                .child(strip::frame(&s.cont_strip, cont_strip, CONT_ROW, scroller, arrows, None).w_full()));
        }
    }
    let head = if q.is_empty() {
        section_head_count("Your library", "library-count", s.titles.len(), reduced)
    } else {
        section_head(&format!("Results for “{}”", s.search.text.trim()), format!("{} of {} titles", ids.len(), s.titles.len()))
    };
    let mut lib = col().key("lib-section").gap(22.0).child(head);
    if ids.is_empty() && !q.is_empty() {
        lib = lib.child(empty_state("No titles match", "Nothing in your library has that in its name. Esc clears the search.", None));
    } else if s.titles.is_empty() {
        let msg = if s.ready { "Add a library folder in Settings, then rescan." } else { "Opening your library…" };
        lib = lib.child(empty_state("Your library is quiet", msg, None));
    } else {
        lib = lib.child(poster::wall(s, Screen::Home, ids, width, Badge::Plain, reduced));
    }
    let cell = s.scrolls[0].clone();
    let par = s.hero_par.clone();
    // a scroll viewport must be a flex column: on a plain `el()` it never scrolls
    let page = col().key(Screen::Home.scroll_key()).grow(1.0).min_h(0.0).w_full()
        .scroll(ScrollSpec { stick_bottom: false })
        .on_scroll_offset(move |p: ScrollPos| {
            cell.set(p.offset[1]);
            par.set([0.0, (p.offset[1] * 0.22).clamp(0.0, PARALLAX)]);
        })
        .child(content.child(lib));
    let mut home = col().key("home").grow(1.0).min_h(0.0).w_full().child(page);
    let sticky_on = s.settings.as_ref().is_none_or(|x| x.sticky_continue);
    if sticky_on && s.sticky_shown && q.is_empty()
        && let Some(d) = dock(s, width)
    {
        home = home.child(d);
    }
    home
}
