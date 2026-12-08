//! The eclipse: a violet ring around a black disc, with the diamond-ring bead at its base. The
//! logo, the watched badge, the scan ring and the empty states all grow from it.

use crate::theme as th;
use rune::{Color, Cycle, El, LineCap, Shape, col, el, text};
use std::f32::consts::{FRAC_PI_2, TAU};

/// The mark: a ring, a black disc, and the bead of light at the base.
pub fn eclipse_mark(size: f32) -> El {
    let r = size / 2.0;
    let bead = (size * 0.17).max(5.0);
    el().size(size, size)
        .child(el().absolute(0.0, 0.0).size(size, size).radius(r).border(size * 0.075, th::violet_hi()).shadow(0.0, size * 0.6, th::violet().alpha(0.55)))
        .child(el().absolute(size * 0.2, size * 0.2).size(size * 0.6, size * 0.6).radius(size * 0.3).fill(Color::BLACK).border(1.0, th::violet().alpha(0.5)))
        .child(el().absolute(r - bead / 2.0, size - bead * 0.8).size(bead, bead).radius(bead / 2.0).fill(Color::WHITE).shadow(0.0, bead * 1.6, th::sakura().alpha(0.95)))
}

/// Points of an arc around (`c`, `c`), from the base (the bead's home) clockwise by `frac`.
fn arc(c: f32, r: f32, frac: f32) -> Vec<[f32; 2]> {
    let n = ((frac * 120.0).ceil() as usize).max(2);
    (0..=n)
        .map(|i| {
            let a = FRAC_PI_2 + TAU * frac * i as f32 / n as f32;
            [c + r * a.cos(), c + r * a.sin()]
        })
        .collect()
}

/// A progress ring drawn as an eclipse: the light travels clockwise from the bead, and its head
/// glows. `body` sits on the black disc. `pulse` breathes the corona while work runs.
pub fn eclipse_ring(size: f32, frac: f32, pulse: bool, body: El) -> El {
    let c = size / 2.0;
    let r = c - 10.0;
    let frac = frac.clamp(0.0, 1.0);
    let mut shape = Shape::new()
        .stroke_with(arc(c, r, 1.0), true, 6.0, LineCap::Round, Color::WHITE.alpha(0.07));
    if frac > 0.002 {
        shape = shape
            .stroke_with(arc(c, r, frac), false, 14.0, LineCap::Round, th::violet().alpha(0.28))
            .stroke_with(arc(c, r, frac), false, 6.0, LineCap::Round, th::violet_hi())
            .stroke_with(arc(c, r, frac), false, 2.0, LineCap::Round, th::sakura());
    }
    let a = FRAC_PI_2 + TAU * frac;
    let (hx, hy) = (c + r * a.cos(), c + r * a.sin());
    let mut corona = el().absolute(0.0, 0.0).size(size, size).radius(c)
        .shadow(0.0, size * 0.45, th::violet().alpha(if pulse { 0.5 } else { 0.3 }));
    if pulse {
        corona = corona.cycle(Cycle { period: 2.4, phase: 0.0, stops: &[(0.0, 0.45), (0.5, 1.0), (1.0, 0.45)], still: 0.8, fps: 30.0 });
    }
    let disc = size - 44.0;
    el().size(size, size)
        .child(corona)
        .child(el().absolute(22.0, 22.0).size(disc, disc).radius(disc / 2.0).fill(Color::BLACK).border(1.0, th::violet().alpha(0.35)).center().child(body))
        .child(el().absolute(0.0, 0.0).size(size, size).shape(shape))
        .child(el().absolute(hx - 6.0, hy - 6.0).size(12.0, 12.0).radius(6.0).fill(Color::WHITE)
            .shadow(0.0, 18.0, Color::WHITE.alpha(0.95)).box_shadow(rune::Shadow { blur: 34.0, color: th::sakura().alpha(0.8), ..Default::default() }))
}

/// An empty state drawn around the eclipse mark.
pub fn empty_state(title: &str, body: &str, action: Option<El>) -> El {
    let halo = el().size(260.0, 260.0).center()
        .child(el().absolute(0.0, 0.0).size(260.0, 260.0).radial_gradient([0.5, 0.5], 130.0, [
            (0.0, th::violet().alpha(0.28)), (0.55, th::indigo().alpha(0.18)), (1.0, Color::TRANSPARENT),
        ]))
        .child(el().absolute(30.0, 30.0).size(200.0, 200.0).radius(100.0).border(1.0, th::violet_hi().alpha(0.10)))
        .child(el().absolute(55.0, 55.0).size(150.0, 150.0).radius(75.0).border(1.0, th::violet_hi().alpha(0.16)))
        .child(eclipse_mark(104.0).cycle(Cycle { period: 4.0, phase: 0.0, stops: &[(0.0, 0.85), (0.5, 1.0), (1.0, 0.85)], still: 1.0, fps: 24.0 }));
    let mut c = col().w_full().items_center().gap(14.0).pt(40.0).pb(80.0)
        .child(halo)
        .child(text(title.to_string()).font(th::ui(26.0, 600.0)).color(th::text()))
        .child(text(body.to_string()).font(th::ui(14.5, 400.0)).color(th::text_2()).max_w(520.0).wrap().align(rune::Align::Center));
    if let Some(a) = action {
        c = c.child(el().h(10.0)).child(a);
    }
    c
}

/// The big title line of a screen: kicker, display-sized name, meta.
pub fn screen_head(kick: &str, title: &str, meta: String) -> El {
    col().gap(10.0)
        .child(super::widgets::kicker(kick))
        .child(super::ink::title(title, 38.0))
        .child(text(meta).font(th::ui(14.0, 400.0)).color(th::text_2()))
}
