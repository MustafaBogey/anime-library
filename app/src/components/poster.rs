//! Posters and the poster wall. The wall is a virtual list of keyed rows on a growth stack, so
//! only the rows near the viewport have layout, text or pictures; posters load as rows arrive.
//! Every poster's picture carries `matched("poster-<id>")`: it flies into the details hero,
//! and when search or a filter moves it to another row it flies there instead of popping.

use super::widgets::progress_h;
use crate::app::{self, App, Origin, Screen, Title};
use crate::theme as th;
use rune::tok::motion;
use rune::{Color, Curve, Cursor, Easing, El, GrowthSpec, SurfaceFit, Transition, Tx, col, el, row, text};
use std::f32::consts::FRAC_PI_2;
use std::rc::Rc;

pub const GAP: f32 = 26.0;
pub const PAD: f32 = 44.0;
const ROW_GAP: f32 = 30.0;

/// Columns that fill the width exactly, posters near 180 pt wide.
pub fn grid_cols(width: f32) -> (usize, f32) {
    let inner = (width - 2.0 * PAD).max(400.0);
    let cols = ((inner + GAP) / (180.0 + GAP)).floor().max(2.0) as usize;
    (cols, (inner - GAP * (cols as f32 - 1.0)) / cols as f32)
}

#[derive(Clone, Copy, PartialEq)]
pub enum Badge {
    /// Watched check and a heart.
    Plain,
    /// "♥ N" favorites count (the Favorites wall).
    Count,
    /// "N missing" (the Missing wall), in the heart's place.
    Missing,
}

/// A small round badge on the poster's glass.
fn badge(x: f32, y: f32, glyph: &str, color: Color, ring: bool) -> El {
    let b = el().absolute(x, y).size(26.0, 26.0).radius(13.0).fill(th::bg().alpha(0.72)).center().backdrop_blur(8.0);
    let b = if ring { b.border(1.5, th::violet_hi()).shadow(0.0, 14.0, th::violet().alpha(0.7)) } else { b };
    b.child(text(glyph.to_string()).font(th::ui(12.0, 700.0)).color(color))
}

/// The picture with its badges: what flies (`matched`) between the wall and the details hero.
pub fn poster_pic(s: &App, t: &Title, w: f32, h: f32, carry: bool, badges: Option<Badge>) -> El {
    let mut pic = el().key(format!("poster-{}", t.id)).w(w).h(h).radius(16.0).clip_rounded(16.0)
        .fill(th::surface()).border(1.0, th::line());
    if carry {
        pic = pic.matched(format!("poster-{}", t.id));
    }
    match s.posters.get(&t.id).map(|(_, i)| i) {
        Some(img) => pic = pic.child(el().absolute(0.0, 0.0).w_full().h_full().pixels_fit(img.pixels(), SurfaceFit::Fill)),
        None => {
            // no art: the title's initials over an indigo wash
            let initials: String = t.name.split_whitespace().filter_map(|w| w.chars().next()).take(2).collect();
            pic = pic
                .child(el().absolute(0.0, 0.0).w_full().h_full().linear_gradient(2.6, [(0.0, th::indigo()), (1.0, th::surface())]))
                .child(el().absolute(0.0, 0.0).w_full().h_full().center()
                    .child(text(initials.to_uppercase()).font(th::display(w * 0.2)).color(th::violet_hi().alpha(0.7))));
        }
    }
    let Some(kind) = badges else { return pic };
    // a scrim keeps the progress light readable on bright art
    pic = pic.child(el().absolute(0.0, h * 0.62).w_full().h(h * 0.38).linear_gradient(std::f32::consts::PI, [
        (0.0, Color::TRANSPARENT), (1.0, Color::BLACK.alpha(0.55)),
    ]));
    if t.done() {
        pic = pic.child(badge(w - 36.0, 10.0, "✓", th::violet_hi(), true));
    } else if t.watched_n > 0 {
        let frac = t.watched_n as f32 / t.episodes.max(1) as f32;
        pic = pic.child(el().absolute(12.0, h - 15.0).child(progress_h(frac, w - 24.0, 4.0)));
    }
    if kind == Badge::Missing {
        // the count in bright ink, the word quieter: legible on any art over the dark glass
        pic = pic.child(row().absolute(10.0, 10.0).h(26.0).px(10.0).gap(4.0).items_center().radius(13.0)
            .fill(th::bg().alpha(0.78)).backdrop_blur(8.0).border(1.0, th::violet_hi().alpha(0.35))
            .child(text(t.missing.to_string()).font(th::ui(11.5, 700.0).features("'tnum' 1")).color(th::violet_hi()))
            .child(text("missing").font(th::ui(11.5, 600.0)).color(th::text())));
    } else if t.favorites > 0 {
        pic = match kind {
            Badge::Count => pic.child(row().absolute(10.0, 10.0).h(26.0).px(10.0).gap(5.0).items_center().radius(13.0)
                .fill(th::bg().alpha(0.72)).backdrop_blur(8.0)
                .child(text("♥").font(th::ui(11.0, 700.0)).color(th::heart()))
                .child(text(t.favorites.to_string()).font(th::ui(11.5, 600.0)).color(th::text()))),
            Badge::Plain | Badge::Missing => pic.child(badge(10.0, 10.0, "♥", th::heart(), false)),
        };
    }
    pic
}

/// A wall poster: hover lifts it with a violet glow (a live scale and group styles, so the
/// pointer never re-runs the view), press sinks it, and a click opens the details.
/// How far the light sweep's band travels: from off the poster's left edge to off its right.
fn sweep_span(w: f32) -> f32 {
    w * 1.55 + 60.0
}

/// A wall poster: hover lifts it with a violet glow and sends one band of light across it (the
/// intro's sheen, sakura at its edges), press sinks it, and a click opens the details. `wave` is
/// its place in the entrance cascade (rows and columns from the top left).
pub fn poster(s: &App, t: &Title, w: f32, kind: Badge, reduced: bool, wave: usize) -> El {
    let h = w * 1.5;
    let id = t.id;
    let forced = s.preview_hover == Some(id);
    let carry = !s.hero_owns(id) && s.wall_switch == 0;
    // the hover glow and edge take the poster's own colour once its light is read (`app::Glance`)
    let tint = s.glance.palettes.get(&id).map(|l| l.main);
    let glow = el().absolute(0.0, 0.0).w(w).h(h).radius(16.0).fill(th::surface())
        .shadow(18.0, 48.0, tint.unwrap_or(th::violet()).alpha(0.55))
        .group_opacity(if forced { 1.0 } else { 0.0 }, 1.0);
    let edge = el().absolute(0.0, 0.0).w(w).h(h).radius(16.0).border(1.5, tint.unwrap_or(th::violet_hi()).alpha(0.85))
        .group_opacity(if forced { 1.0 } else { 0.0 }, 1.0);
    let mut frame = el().w(w).h(h)
        .child(glow)
        .child(poster_pic(s, t, w, h, carry, Some(kind)).shadow(10.0, 26.0, Color::BLACK.alpha(0.55)))
        .child(edge);
    let sheen = s.sheens.get(&id).filter(|_| !reduced);
    if let Some(sh) = sheen {
        // the band rests off one side; each hover sends it across to the other
        let bw = w * 0.5;
        let band = el().absolute(-bw - 30.0, -h * 0.2).w(bw).h(h * 1.4).rotate(0.3).inert()
            .linear_gradient(FRAC_PI_2, [
                (0.0, Color::TRANSPARENT),
                (0.3, th::sakura().alpha(0.10)),
                (0.5, Color::WHITE.alpha(0.26)),
                (0.7, th::violet_hi().alpha(0.10)),
                (1.0, Color::TRANSPARENT),
            ])
            .live_offset(sh.smooth_with(Curve::tween(0.85, Easing::cubic(0.3, 0.0, 0.2, 1.0))));
        frame = frame.child(el().absolute(0.0, 0.0).w(w).h(h).radius(16.0).clip_rounded(16.0).inert().child(band));
    }
    // resting on the poster lends the room its light (`app::Glance`)
    let (gh, gl) = (s.glance.hover.clone(), s.glance.left.clone());
    if forced && !reduced {
        frame = frame.scale(1.045);
    } else if let Some(lift) = s.lifts.get(&id).filter(|_| !reduced) {
        let l = lift.clone();
        let sh = sheen.cloned();
        let span = sweep_span(w);
        frame = frame.live_scale(lift.smooth(motion::SNAPPY)).on_hover_change_any(move |on, tx: &mut Tx| {
            l.set(if on { 1.045 } else { 1.0 });
            if on && let Some(sh) = &sh {
                sh.set([if sh.get()[0] > span * 0.5 { 0.0 } else { span }, 0.0]);
            }
            app::glance_hover(&gh, &gl, app::Spot { title: id, shelf: app::Shelf::Wall }, on, tx);
            tx.live_only();
        });
    } else if !forced {
        frame = frame.on_hover_change_any(move |on, tx: &mut Tx| {
            app::glance_hover(&gh, &gl, app::Spot { title: id, shelf: app::Shelf::Wall }, on, tx);
            tx.live_only();
        });
    }
    let meta = if t.episodes == 0 {
        "No episodes yet".to_string()
    } else if t.watched_n > 0 && t.watched_n < t.episodes {
        format!("{} / {} episodes", t.watched_n, t.episodes)
    } else {
        format!("{} episodes", t.episodes)
    };
    // the poster is the card: it alone hovers, presses and takes focus; the words beneath are
    // its caption, not more of the button (the press sinks a layer of its own: the frame's scale
    // is the hover lift)
    let button = el().hover_group().hover_motion(motion::SNAPPY, motion::SETTLE)
        .cursor(Cursor::Pointer).focusable(true).role("button").label(t.name.clone())
        .press_scale(0.965).motion(motion::SNAPPY)
        .on_press_tx(move |s: &mut App, tx: &mut Tx| app::open_title(s, id, Origin::Wall, tx))
        .child(frame);
    col().key(format!("card-{id}")).w(w).gap(10.0)
        // the cascade: the wall rises in as a wave from the top left (rows a virtual list
        // remounts on scroll never replay it); tab to tab the wall rides in with its page instead
        .transition(if s.wall_switch > 0 {
            Transition::none()
        } else {
            Transition::offset(0.0, 26.0).combined(Transition::opacity()).combined(Transition::scale(0.94))
        })
        .enter_delay(if s.wall_switch > 0 { 0.0 } else { (wave.min(14) as f32) * 0.035 })
        .child(th::ring(button, 6.0))
        // the title is a link to the same place, as wide as its words (not the line)
        .child(el().self_start().max_w(w).hover_group().cursor(Cursor::Pointer)
            .on_press_tx(move |s: &mut App, tx: &mut Tx| app::open_title(s, id, Origin::Wall, tx))
            .child(text(t.name.clone()).font(th::ui(13.0, 600.0)).color(if forced { th::text() } else { th::text_2() }).group_color(th::text()).max_lines(2).help_when_truncated(t.name.clone()).max_w(w)))
        .child(text(meta).font(th::ui(11.5, 400.0)).color(th::text_3()))
}

/// The wall: keyed rows of posters in a virtual list. `ids` index `s.titles`.
pub fn wall(s: &App, screen: Screen, ids: Vec<usize>, width: f32, kind: Badge, reduced: bool) -> El {
    let (cols, pw) = grid_cols(width);
    let ids = Rc::new(ids);
    let rows = ids.len().div_ceil(cols);
    let est = pw * 1.5 + 10.0 + 36.0 + 18.0 + ROW_GAP;
    let (ids_k, ids_b, ids_v) = (ids.clone(), ids.clone(), ids.clone());
    let tag = match screen { Screen::Watched => "w", Screen::Favorites => "f", Screen::Missing => "m", _ => "h" };
    let _ = s;
    col().key(format!("wall-{tag}")).w_full()
        .growth(GrowthSpec::default())
        .virtual_rows(rows, est,
            move |_: &App, i| format!("wall-{tag}-row-{i}").into(),
            move |s: &App, i| {
                let chunk = &ids_b[i * cols..((i + 1) * cols).min(ids_b.len())];
                row().w_full().gap(GAP).pb(ROW_GAP).children(chunk.iter().enumerate()
                    .map(|(c, &ti)| poster(s, &s.titles[ti], pw, kind, reduced, i % 6 + c)))
            })
        .virtual_rows_version((s.titles_rev, cols, ids_k.len(), ids_k.first().copied(), ids_k.last().copied()))
        .on_visible_rows(move |s: &mut App, r: std::ops::Range<usize>| {
            // load a little beyond the viewport so posters are there before they show
            let lo = r.start.saturating_sub(2) * cols;
            let hi = ((r.end + 3) * cols).min(ids_v.len());
            let want: Vec<usize> = ids_v[lo.min(hi)..hi].to_vec();
            app::load_posters(s, want)
        })
}
