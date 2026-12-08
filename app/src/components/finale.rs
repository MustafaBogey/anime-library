//! The finale: a series just turned fully watched. Its poster rises over the dimmed page, two
//! arcs of light sweep round it from the top and meet at the base in the intro's flare, the
//! eclipse ring closes and pulses once, and the name is inked beneath "SERIES COMPLETE". Drawn
//! from the clock each frame (`App::finale.t`), as the intro is; a click or a key ends it.

use super::ink;
use super::poster::poster_pic;
use super::widgets::kicker;
use crate::app::{App, Finale};
use crate::theme as th;
use rune::{Color, El, LineCap, Shape, col, el, text};

/// Seconds, start to gone.
pub const DURATION: f32 = 5.6;
/// When the arcs meet at the base.
const MEET: f32 = 1.55;

const POSTER_W: f32 = 200.0;
const POSTER_H: f32 = 300.0;
/// The ring clears the poster's corners (half its diagonal is 180).
const R: f32 = 206.0;

/// Smooth 0 → 1 between a and b (the intro's `env`).
fn env(t: f32, a: f32, b: f32) -> f32 {
    let x = ((t - a) / (b - a)).clamp(0.0, 1.0);
    x * x * (3.0 - 2.0 * x)
}

/// Points round the ring's centre `c`, from `from`° (-90: the top) clockwise by `deg`.
fn arc(c: f32, from: f32, deg: f32) -> Vec<[f32; 2]> {
    let n = ((deg.abs() / 2.0).ceil() as usize).max(2);
    (0..=n)
        .map(|i| {
            let a = (from + deg * i as f32 / n as f32).to_radians();
            [c + R * a.cos(), c + R * a.sin()]
        })
        .collect()
}

/// The light's three strokes along `pts`: a violet haze, the violet line, a sakura core. Each is
/// opaque (`o` scales the colour, not its alpha): a translucent polyline doubles up where its
/// segments overlap and beads along the curve.
fn light(shape: Shape, pts: Vec<[f32; 2]>, closed: bool, o: f32) -> Shape {
    let dim = |c: Color| Color { r: c.r * o, g: c.g * o, b: c.b * o, a: 1.0 };
    shape
        .stroke_with(pts.clone(), closed, 13.0, LineCap::Round, dim(rune::color::hex("#2E1F55").unwrap_or(Color::BLACK)))
        .stroke_with(pts.clone(), closed, 5.0, LineCap::Round, dim(th::violet_hi()))
        .stroke_with(pts, closed, 1.6, LineCap::Round, dim(th::sakura()))
}

/// A point of light centred on (`x`, `y`): a small white core in a sakura-to-violet bloom.
fn spark(x: f32, y: f32, r: f32, o: f32) -> El {
    let g = r * 4.0;
    el().absolute(x - g, y - g).size(2.0 * g, 2.0 * g)
        .radial_gradient([0.5, 0.5], g, [
            (0.0, Color::WHITE.alpha(o)),
            (0.12, Color::WHITE.alpha(0.85 * o)),
            (0.26, th::sakura().alpha(0.55 * o)),
            (0.55, th::violet().alpha(0.18 * o)),
            (1.0, Color::TRANSPARENT),
        ])
}

/// The series name in the logo's ink, as large as fits `max_w`.
fn name_line(name: &str, max_w: f32) -> El {
    let upper = name.to_uppercase();
    let (w, _) = rune::text::measure(&upper, &[], th::display(34.0).tracking(34.0 * 0.04), None);
    let size = if w > max_w { (34.0 * max_w / w).max(16.0) } else { 34.0 };
    ink::title(name, size)
}

/// The finale over the whole window, `width` × `height`.
pub fn layer(s: &App, f: &Finale, width: f32, height: f32) -> El {
    let t = f.t.max(0.0);
    let reduced = s.reduced.get();
    let shown = env(t, 0.0, 0.4) * (1.0 - env(t, DURATION - 0.6, DURATION));
    let (cx, cy) = (width / 2.0, (height * 0.40).max(R + 40.0));

    let mut root = el().key("finale").absolute(0.0, 0.0).w_full().h_full().opacity(shown)
        .role("button").label(format!("{} complete. Close", f.name))
        .on_press(|s: &mut App| s.finale = None)
        .child(el().absolute(0.0, 0.0).w_full().h_full().fill(th::bg().alpha(0.97)))
        .child(el().absolute(0.0, 0.0).w_full().h_full().radial_gradient([cx / width.max(1.0), cy / height.max(1.0)], [620.0, 520.0], [
            (0.0, th::violet().alpha(0.26)), (0.55, th::indigo().alpha(0.14)), (1.0, Color::TRANSPARENT),
        ]));

    // the ring: two arcs from the top meeting at the base, then the whole ring and one pulse
    let sweep = if reduced { 1.0 } else { env(t, 0.35, MEET) };
    let met = reduced || t >= MEET;
    let box_ = 2.0 * (R + 30.0);
    let c = box_ / 2.0;
    let mut shape = Shape::new().stroke_with(arc(c, -90.0, 360.0), true, 1.2, LineCap::Round, rune::color::hex("#1C1530").unwrap_or(Color::BLACK));
    if met {
        shape = light(shape, arc(c, -90.0, 360.0), true, 1.0);
        // the closed ring's own light, only near its line (a shadow would fill the disc)
        let o = if reduced { 1.0 } else { env(t, MEET - 0.05, MEET + 0.3) };
        let g = R + 48.0;
        let at = |r: f32| r / g;
        root = root.child(el().absolute(cx - g, cy - g).size(2.0 * g, 2.0 * g).inert().radial_gradient([0.5, 0.5], g, [
            (0.0, Color::TRANSPARENT),
            (at(R - 30.0), Color::TRANSPARENT),
            (at(R), th::violet().alpha(0.40 * o)),
            (at(R + 22.0), th::violet().alpha(0.10 * o)),
            (1.0, Color::TRANSPARENT),
        ]));
    } else if sweep > 0.002 {
        let fade_in = env(t, 0.35, 0.6);
        // both arcs as one line through the top, so no seam shows where they part
        shape = light(shape, arc(c, -90.0 - 180.0 * sweep, 360.0 * sweep), false, fade_in);
    }
    root = root.child(el().absolute(cx - c, cy - c).size(box_, box_).shape(shape).inert());
    if !met && sweep > 0.002 {
        let o = env(t, 0.35, 0.6);
        for deg in [180.0 * sweep, -180.0 * sweep] {
            let a = (-90.0 + deg).to_radians();
            root = root.child(spark(cx + R * a.cos(), cy + R * a.sin(), 3.0 + 2.5 * env(t, 1.1, MEET), o).inert());
        }
    }
    if !reduced {
        // the flare where the heads meet: a bead, a horizontal streak, a pulse outward
        let fl = env(t, MEET - 0.08, MEET + 0.06) * (1.0 - env(t, MEET + 0.06, MEET + 0.9));
        if fl > 0.004 {
            let (bx, by) = (cx, cy + R);
            let streak = 80.0 + 300.0 * env(t, MEET - 0.02, MEET + 0.6);
            root = root
                .child(el().absolute(bx - streak / 2.0, by - 1.0).w(streak).h(2.0).opacity(0.9 * fl).inert()
                    .linear_gradient(std::f32::consts::FRAC_PI_2, [(0.0, Color::TRANSPARENT), (0.5, Color::WHITE), (1.0, Color::TRANSPARENT)]))
                .child(spark(bx, by, 4.0 + 8.0 * fl, fl).inert());
        }
        let u = env(t, MEET, MEET + 0.75);
        if u > 0.0 && u < 1.0 {
            let pr = R + 90.0 * (1.0 - (1.0 - u) * (1.0 - u));
            root = root.child(el().absolute(cx - pr, cy - pr).size(2.0 * pr, 2.0 * pr).radius(pr)
                .border(3.0 - 2.0 * u, th::violet_hi().alpha(0.5 * (1.0 - u))).inert());
        }
    }

    // the poster, rising in, its glow brightening as the ring closes
    let rise = if reduced { 1.0 } else { env(t, 0.05, 0.6) };
    let lit = if met { 0.45 + 0.35 * (1.0 - env(t, MEET, MEET + 1.2)) } else { 0.3 };
    if let Some(title) = s.title(f.title) {
        let scale = 0.92 + 0.08 * rise;
        root = root.child(el().absolute(cx - POSTER_W / 2.0, cy - POSTER_H / 2.0 + 18.0 * (1.0 - rise)).size(POSTER_W, POSTER_H)
            .opacity(rise).scale(scale).inert()
            .child(el().absolute(0.0, 0.0).size(POSTER_W, POSTER_H).radius(16.0).fill(th::surface())
                .shadow(0.0, 70.0, th::violet().alpha(lit)))
            .child(poster_pic(s, title, POSTER_W, POSTER_H, false, None).shadow(10.0, 30.0, Color::BLACK.alpha(0.6))));
    }

    // the words, one after another
    let step = |a: f32| if reduced { 1.0 } else { env(t, a, a + 0.45) };
    let (k, n, m) = (step(MEET + 0.15), step(MEET + 0.3), step(MEET + 0.45));
    let meta = if f.episodes == 1 { "1 episode · all watched".to_string() } else { format!("{} episodes · all watched", f.episodes) };
    root.child(col().absolute(0.0, cy + R + 36.0).w(width).items_center().gap(14.0).inert()
        .child(el().opacity(k).offset(0.0, 10.0 * (1.0 - k)).child(kicker("SERIES COMPLETE")))
        .child(el().opacity(n).offset(0.0, 12.0 * (1.0 - n)).child(name_line(&f.name, (width - 120.0).min(980.0))))
        .child(el().opacity(m).offset(0.0, 10.0 * (1.0 - m)).child(text(meta).font(th::ui(14.0, 500.0)).color(th::text_2()))))
}
