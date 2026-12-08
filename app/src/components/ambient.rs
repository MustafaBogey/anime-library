//! Atmosphere and toasts: the page's blurred light, and the glass pills the comet writes.

use crate::app::{App, Screen};
use crate::theme as th;
use rune::tok::motion;
use rune::{Color, Cursor, El, SurfaceFit, Transition, col, el, row, text};
use std::f32::consts::{FRAC_PI_2, PI};

/// The current art, blurred huge behind the page and fading into midnight, with violet and
/// indigo light at the corners. Home's is the hero's (the series banner, else its poster);
/// Details swaps it for that series' poster; every swap crossfades. A poster the pointer rests
/// on lights the page right behind it in its own colours, as a TV's Ambilight does the wall
/// (`app::Glance`, `card`: its picture's rect in the window).
pub fn ambient(s: &App, width: f32, height: f32, cards: &[(crate::app::Spot, Option<[f32; 4]>)]) -> El {
    let ready = |i: &&rune::Image| i.is_ready() && i.error().is_none();
    let (tag, img, strength) = match s.screen {
        Screen::Details(id) => (format!("amb-t{id}"), s.posters.get(&id).map(|(_, i)| i.pixels().clone()), 0.55),
        _ => match s.cont.first() {
            Some(c) => {
                let strength = if s.screen == Screen::Home { 0.34 } else { 0.18 };
                match (s.banners.get(&c.title).map(|(_, i)| i).filter(ready), s.posters.get(&c.title).map(|(_, i)| i).filter(ready)) {
                    (Some(b), _) => (format!("amb-b{}", c.title), Some(b.pixels().clone()), strength),
                    (None, Some(p)) => (format!("amb-p{}", c.title), Some(p.pixels().clone()), strength),
                    (None, None) => ("amb-none".into(), None, 0.0),
                }
            }
            None => ("amb-none".into(), None, 0.0),
        },
    };
    let mut layer = el().absolute(0.0, 0.0).w_full().h_full();
    if let Some(px) = img {
        layer = layer.child(el().key(tag).absolute(-120.0, -180.0).w(width + 240.0).h(1000.0)
            .pixels_fit(&px, SurfaceFit::Fill).blur(80.0).opacity(strength)
            .transition(Transition::opacity()).motion(motion::CALM));
    }
    layer = layer
        .child(el().absolute(0.0, 0.0).w_full().h(1000.0).linear_gradient(PI, [
            (0.0, th::bg().alpha(0.35)), (0.45, th::bg().alpha(0.80)), (0.75, th::bg()), (1.0, th::bg()),
        ]))
        .child(el().absolute(0.0, 0.0).w_full().h_full().radial_gradient([0.88, 0.0], [900.0, 700.0], [
            (0.0, th::violet().alpha(0.22)), (0.5, th::indigo().alpha(0.10)), (1.0, Color::TRANSPARENT),
        ]))
        .child(el().absolute(0.0, 0.0).w_full().h_full().radial_gradient([0.05, 0.02], [700.0, 520.0], [
            (0.0, th::indigo().alpha(0.35)), (1.0, Color::TRANSPARENT),
        ]));
    // each light on the page (the shown one, and the ones fading out): its backdrop, then its
    // glow; a light fades through its own `Live`, so no later commit can cut it short
    if s.screen != Screen::Player && !matches!(s.screen, Screen::Details(_)) {
        for l in &s.glance.lit {
            if let Some(art) = backdrop(s, l.spot, width, height) {
                layer = layer.child(art.lit(&l.fade));
            }
            let card = cards.iter().find(|c| c.0 == l.spot).and_then(|c| c.1);
            if let Some(glow) = ambilight(s, l.spot, card) {
                // it swells gently out of its card as it comes alive, and sinks back as it fades
                let (cx, cy) = card.map_or((0.5, 0.5), |[x, y, w, h]| ((x + w / 2.0) / width.max(1.0), (y + h / 2.0) / height.max(1.0)));
                layer = layer.child(glow.outer.child(glow.inner.origin(cx, cy)
                    .live_opacity(l.fade.smooth_with(LIT_FADE)).live_scale(l.size.smooth_with(LIT_FADE))));
            }
        }
    }
    layer
}

/// A light's two parts: `outer`, where it stands (the backdrop drifts in as it mounts), and
/// `inner`, bound to the light's `Live`: it comes alive and fades on that one curve.
struct Lamp {
    outer: El,
    inner: El,
}

impl Lamp {
    fn lit(self, fade: &rune::Live<f32>) -> El {
        self.outer.child(self.inner.live_opacity(fade.smooth_with(LIT_FADE)))
    }
}

/// How a light comes alive and how it fades, the same both ways: a gentle start, then a long,
/// slowing settle, as a lamp warms up and dies down.
pub const LIT_FADE: rune::Curve = rune::Curve::tween(0.9, rune::Easing::cubic(0.35, 0.0, 0.35, 1.0));


/// While a poster is rested on, the poster itself stands faded on the right of the room,
/// window-high, dissolving into the page leftward and at its foot: the hero's key-art look,
/// behind every card, so it shows only between them. It crossfades with the glance.
fn backdrop(s: &App, spot: crate::app::Spot, width: f32, height: f32) -> Option<Lamp> {
    let id = spot.title;
    let img = s.posters.get(&id).map(|(_, i)| i).filter(|i| i.is_ready() && i.error().is_none())?;
    let (pw, ph) = ((height / 1.5 * 1.1).min(width * 0.62), height);
    Some(Lamp {
        // it drifts in from the right as it fades up
        outer: el().key(format!("amb-art{id}-{:?}", spot.shelf)).absolute(width - pw, 0.0).w(pw).h(ph).inert()
            .transition(Transition::offset(48.0, 0.0)
                .springs(rune::SpringPair::new(rune::Spring::new(0.9, 0.0), rune::Spring::new(0.9, 0.0)))),
        // (its own 32 % on a layer of its own: the fade's `live_opacity` would replace it)
        inner: el().absolute(0.0, 0.0).w(pw).h(ph).child(el().absolute(0.0, 0.0).w(pw).h(ph)
            .clip_fade_linear(pw * 0.48, 0.0, 0.0, ph * 0.30)
            .opacity(0.32)
            .child(el().absolute(0.0, 0.0).w(pw).h(ph).pixels_fit(img.pixels(), SurfaceFit::Fill).blur(1.5))),
    })
}

/// The Ambilight: behind the rested-on card, a bloom of its main colour and each edge's own
/// colour spilling outward a little way, as a backlit screen lights the wall. It fades in and
/// out with the glance.
fn ambilight(s: &App, spot: crate::app::Spot, card: Option<[f32; 4]>) -> Option<Lamp> {
    let light = s.glance.palettes.get(&spot.title)?;
    let [x, y, w, h] = card?;
    let radius = match spot.shelf {
        crate::app::Shelf::Wall => 16.0,
        crate::app::Shelf::Continue => 18.0,
        crate::app::Shelf::Dock => 11.0,
    };
    // the card's own shape, glowing: a soft shadow of its rounded rectangle, so the light hugs
    // every edge evenly (as a backlight does its screen) instead of bulging past their middles
    let halo = |px: f32, py: f32, pw: f32, ph: f32, r: f32, blur: f32, spread: f32, col: Color| {
        el().absolute(px, py).size(pw, ph).radius(r)
            .box_shadow(rune::Shadow { blur, spread, color: col, ..Default::default() })
    };
    let [top, right, bottom, left] = light.edges;
    // alive: each light breathes at its own slow pace, as light off a playing screen does
    const DEEP: &[(f32, f32)] = &[(0.0, 0.62), (0.5, 1.0), (1.0, 0.62)];
    const SOFT: &[(f32, f32)] = &[(0.0, 0.75), (0.5, 1.0), (1.0, 0.75)];
    let breathe = |e: El, period: f32, phase: f32, stops: &'static [(f32, f32)]| {
        e.cycle(rune::Cycle { period, phase, stops, still: 1.0, fps: 60.0 })
    };
    let outer = el().key(format!("amb-g{}-{:?}", spot.title, spot.shelf)).absolute(0.0, 0.0).w_full().h_full().inert();
    // each edge's own colour along it: a thin strip glowing outward from the middle of the edge
    let (sx, sy) = (w * 0.14, h * 0.12);
    // the shine: a hot band right at the rim, the main colour lifted toward white, falling off
    // fast into the wider haze, as a backlight is brightest where it leaves the screen
    let lift = |c: Color, k: f32| Color { r: c.r + (1.0 - c.r) * k, g: c.g + (1.0 - c.g) * k, b: c.b + (1.0 - c.b) * k, a: c.a };
    let inner = el().absolute(0.0, 0.0).w_full().h_full()
        .child(breathe(halo(x, y, w, h, radius, 56.0, 6.0, light.main.alpha(0.70)), 3.6, 0.0, SOFT))
        .child(breathe(halo(x + sx, y, w - 2.0 * sx, 2.0, 1.0, 32.0, 5.0, top.alpha(0.78)), 2.9, 0.15, DEEP))
        .child(breathe(halo(x + w - 2.0, y + sy, 2.0, h - 2.0 * sy, 1.0, 32.0, 5.0, right.alpha(0.70)), 3.3, 0.4, DEEP))
        .child(breathe(halo(x + sx, y + h - 2.0, w - 2.0 * sx, 2.0, 1.0, 32.0, 5.0, bottom.alpha(0.78)), 4.1, 0.65, DEEP))
        .child(breathe(halo(x, y + sy, 2.0, h - 2.0 * sy, 1.0, 32.0, 5.0, left.alpha(0.70)), 3.7, 0.85, DEEP))
        .child(breathe(halo(x, y, w, h, radius, 14.0, 1.0, lift(light.main, 0.35).alpha(0.62)), 2.6, 0.3, SOFT));
    Some(Lamp { outer, inner })
}

/// A poster's light, for its Ambilight: its strongest colour, and each edge's own colour
/// (top, right, bottom, left), lifted to glow.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Light {
    pub main: Color,
    pub edges: [Color; 4],
}

/// Reads a poster's `Light`: `palette`'s strongest colour, and per edge the vivid-weighted
/// average of a band 15 % deep (a dull, dark edge leans to the main colour instead).
pub fn light(rgba: &[u8], width: u32, height: u32) -> Light {
    let main = palette(rgba, width, height)[0];
    let (w, h) = (width as usize, height as usize);
    let band = |x0: usize, x1: usize, y0: usize, y1: usize| {
        let (mut sum, mut wsum, mut vivid) = ([0.0_f32; 3], 0.0_f32, 0.0_f32);
        for yy in y0..y1 {
            for xx in x0..x1 {
                let Some(px) = rgba.get((yy * w + xx) * 4..(yy * w + xx) * 4 + 3) else { continue };
                let (r, g, b) = (px[0] as f32 / 255.0, px[1] as f32 / 255.0, px[2] as f32 / 255.0);
                let (max, min) = (r.max(g).max(b), r.min(g).min(b));
                let sat = if max > 0.0 { (max - min) / max } else { 0.0 };
                let wt = 0.08 + sat * max;
                for (k, c) in [r, g, b].into_iter().enumerate() {
                    sum[k] += c * wt;
                }
                wsum += wt;
                vivid += sat * max;
            }
        }
        let n = ((x1 - x0) * (y1 - y0)).max(1) as f32;
        let [r, g, b] = sum.map(|c| c / wsum.max(1e-3));
        // lift to a light's brightness, keeping the hue; a dull edge borrows the main colour
        let m = r.max(g).max(b).max(1e-3);
        let lit = Color { r: r / m * 0.92, g: g / m * 0.92, b: b / m * 0.92, a: 1.0 };
        let k = (vivid / n / 0.25).clamp(0.0, 1.0);
        Color { r: main.r + (lit.r - main.r) * k, g: main.g + (lit.g - main.g) * k, b: main.b + (lit.b - main.b) * k, a: 1.0 }
    };
    let (bw, bh) = ((w * 15 / 100).max(1), (h * 15 / 100).max(1));
    Light {
        main,
        edges: [band(0, w, 0, bh), band(w - bw, w, 0, h), band(0, w, h - bh, h), band(0, bw, 0, h)],
    }
}

/// A poster's light: its three strongest colours (hue bands weighted by how vivid they are,
/// kept apart from each other), brightened to glow; the theme's violets fill in for greys.
pub fn palette(rgba: &[u8], width: u32, height: u32) -> [Color; 3] {
    let n = (width as usize) * (height as usize);
    let step = (n / 5000).max(1);
    // per hue band: weight, and the weighted sum of its colours
    let mut bands = [(0.0_f32, [0.0_f32; 3]); 12];
    for i in (0..n).step_by(step) {
        let Some(px) = rgba.get(i * 4..i * 4 + 3) else { break };
        let (r, g, b) = (px[0] as f32 / 255.0, px[1] as f32 / 255.0, px[2] as f32 / 255.0);
        let (max, min) = (r.max(g).max(b), r.min(g).min(b));
        let (v, sat) = (max, if max > 0.0 { (max - min) / max } else { 0.0 });
        if v < 0.18 || sat < 0.22 {
            continue;
        }
        let d = max - min;
        let hue = if max == r { ((g - b) / d).rem_euclid(6.0) } else if max == g { (b - r) / d + 2.0 } else { (r - g) / d + 4.0 };
        let band = ((hue / 6.0 * 12.0) as usize).min(11);
        let wgt = sat * v;
        bands[band].0 += wgt;
        for (k, c) in [r, g, b].into_iter().enumerate() {
            bands[band].1[k] += c * wgt;
        }
    }
    let mut order: Vec<usize> = (0..12).filter(|&i| bands[i].0 > 0.0).collect();
    order.sort_by(|a, b| bands[*b].0.total_cmp(&bands[*a].0));
    let total: f32 = bands.iter().map(|b| b.0).sum();
    let mut picked: Vec<usize> = Vec::new();
    for &i in &order {
        let apart = picked.iter().all(|&p| { let d = (i as i32 - p as i32).rem_euclid(12); d.min(12 - d) >= 2 });
        if apart && bands[i].0 >= total * 0.04 {
            picked.push(i);
        }
        if picked.len() == 3 {
            break;
        }
    }
    let glow = |i: usize| {
        let (w, s) = bands[i];
        let [r, g, b] = s.map(|c| c / w);
        // lift it to a light's brightness and a little richer, keeping its hue
        let m = r.max(g).max(b).max(1e-3);
        let (r, g, b) = (r / m, g / m, b / m);
        let lo = r.min(g).min(b);
        let rich = |c: f32| ((c - lo) * 1.25 + lo * 0.7).clamp(0.0, 1.0) * 0.94;
        Color { r: rich(r), g: rich(g), b: rich(b), a: 1.0 }
    };
    let Some(&first) = picked.first() else { return [th::violet(), th::sakura(), th::indigo()] };
    // a poster of one colour lights in shades of it, not in the theme's violets
    let main = glow(first);
    let mix = |c: Color, t: Color, k: f32| Color { r: c.r + (t.r - c.r) * k, g: c.g + (t.g - c.g) * k, b: c.b + (t.b - c.b) * k, a: 1.0 };
    let mut out = [main, mix(main, Color::WHITE, 0.35), mix(main, Color::BLACK, 0.35)];
    for (slot, &i) in picked.iter().enumerate().skip(1) {
        out[slot] = glow(i);
    }
    out
}

/// The comet: a bright head with a fading trail, at the start of every toast.
fn comet(color: Color) -> El {
    row().w(34.0).h(10.0).items_center()
        .child(el().w(26.0).h(2.0).radius(1.0).linear_gradient(FRAC_PI_2, [(0.0, Color::TRANSPARENT), (1.0, color.alpha(0.9))]))
        .child(el().size(8.0, 8.0).radius(4.0).fill(Color::WHITE).shadow(0.0, 12.0, color).box_shadow(rune::Shadow { blur: 22.0, color: color.alpha(0.8), ..Default::default() }))
}

/// The violet Undo pill at the end of a bulk change's toast.
fn undo_button(id: u64) -> El {
    let b = row().key(format!("toast-undo-{id}")).h(34.0).pl(13.0).pr(16.0).gap(7.0).items_center().radius(17.0)
        .linear_gradient(FRAC_PI_2, [(0.0, th::violet()), (1.0, th::violet_lit())])
        .shadow(0.0, 18.0, th::violet().alpha(0.55))
        .hover(Color::WHITE.alpha(0.1)).press(Color::BLACK.alpha(0.1))
        .press_scale(0.94).motion(motion::SNAPPY).cursor(Cursor::Pointer)
        .focusable(true).role("button").label("Undo").help("Put every episode back as it was")
        .on_press(move |s: &mut App| s.undo_toast(id))
        .child(text("↺").font(th::ui(14.0, 700.0)).color(Color::WHITE))
        .child(text("Undo").font(th::ui(13.5, 650.0)).color(Color::WHITE));
    th::ring(b, 3.0)
}

/// Glass pills that spring up from the bottom edge. A bulk change's pill ends in an Undo
/// button; every other pill lets the pointer through to the page.
pub fn toasts(s: &App) -> El {
    let stack = col().key("toasts").gap(10.0).items_center().children(s.toasts.iter().map(|t| {
        let accent = if t.error { th::rose() } else { th::violet_hi() };
        let undo = t.undo.is_some();
        let mut pill = row().key(format!("toast-{}", t.id)).h(if undo { 52.0 } else { 48.0 }).pl(18.0).pr(if undo { 9.0 } else { 24.0 })
            .gap(12.0).items_center().radius(if undo { 26.0 } else { 24.0 })
            .fill(th::surface_hi().alpha(0.92)).backdrop_blur(20.0)
            .border(1.0, accent.alpha(0.45))
            .shadow(16.0, 44.0, Color::BLACK.alpha(0.5))
            .box_shadow(rune::Shadow { blur: 40.0, color: accent.alpha(0.22), ..Default::default() })
            .role("status").label(t.text.clone())
            .transition(Transition::offset(0.0, 28.0).combined(Transition::scale(0.92)))
            .motion(motion::POP)
            .child(comet(accent))
            .child(text(t.text.clone()).font(th::ui(13.5, 600.0)).color(th::text()).truncate().max_w(560.0));
        if undo {
            pill = pill
                .child(el().w(1.0).h(22.0).ml(4.0).fill(Color::WHITE.alpha(0.12)))
                .child(undo_button(t.id));
        } else {
            pill = pill.inert();
        }
        pill
    }));
    // pinned to the bottom edge, only as tall as its pills, so it never sits over the page
    col().pin(Some(0.0), None, Some(0.0), Some(34.0)).items_center().child(stack)
}

#[cfg(test)]
mod tests {
    use super::palette;

    /// A poster of red and blue gives red and blue light, its strongest first; greys give none.
    #[test]
    fn a_posters_light_is_its_strongest_colours() {
        let (w, h) = (10u32, 10u32);
        let mut px = Vec::new();
        for i in 0..(w * h) {
            let c: [u8; 4] = if i < 60 { [220, 30, 40, 255] } else if i < 90 { [30, 60, 210, 255] } else { [128, 128, 128, 255] };
            px.extend_from_slice(&c);
        }
        let [a, b, _] = palette(&px, w, h);
        let l = super::light(&px, w, h);
        assert!(l.edges[0].r > 0.8 && l.edges[0].b < 0.3, "the red top edge lights red: {:?}", l.edges[0]);
        assert_eq!(l.edges[2], l.main, "a grey bottom edge borrows the main colour");
        assert!(a.r > 0.8 && a.b < 0.3, "red first: {a:?}");
        assert!(b.b > 0.8 && b.r < 0.3, "then blue: {b:?}");
        let grey = vec![128u8; 4 * 100];
        assert_eq!(palette(&grey, 10, 10)[0], crate::theme::violet(), "greys fall back to the theme");
    }
}
