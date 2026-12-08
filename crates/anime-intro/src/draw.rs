//! One moment of the film as Rune elements. The structure follows the fframes SVG tree
//! (`render_frame`) element for element, in the same paint order; comments name the SVG
//! technique each Rune primitive stands in for.

use std::f32::consts::PI;

use rune::color::{Color, srgb_decode};
use rune::{Anim, El, Family, LineCap, Shape, Spring, TextStyle, canvas, el, text};

use crate::film::*;

// ----------------------------------------------------------------- palette --
const ARC: u32 = 0xC2B0FA;
const HEAD: u32 = 0xF6F1FF;
const RING_LO: u32 = 0x9F7CF8;
const RING_HI: u32 = 0xEFEAFF;
const RING_DEEP: u32 = 0x8B5CF6;
const CORONA: u32 = 0xA78BFA;
const DISC_EDGE: u32 = 0xB9A8F2;
const MARKER: u32 = 0xF4EEFF;
const PULSE: u32 = 0xA586FF;
const KANA_INK: u32 = 0xB8A4FF;

pub const TITLE_FAMILY: &str = "Zen Dots";
pub const KANA_FAMILY: &str = "Zen Kaku Gothic New";
pub const TAG_FAMILY: &str = "Montserrat";

/// Font ascent and descent per em, as the faces' metrics give them (Zen Dots and Montserrat use
/// their typo metrics, Zen Kaku Gothic New its hhea metrics). With the line height set to
/// their sum, the baseline sits `ascent` below the text box's top.
const TITLE_METRICS: (f32, f32) = (0.930, 0.270);
const KANA_METRICS: (f32, f32) = (1.160, 0.288);
const TAG_METRICS: (f32, f32) = (0.968, 0.251);

/// The wordmark's gradient box, measured from the film (its `objectBoundingBox`), in ems from
/// the baseline: top at -0.941, bottom at +0.315.
/// The wordmark's light, as the film's `wordGrad`: offsets along `INK_X0`..`INK_X1`, the settled
/// word's ink extents in design pixels ("Anime" ends near 0.42, "Library" starts near 0.47).
const INK_STOPS: [(f32, u32); 4] = [(0.0, 0xFF8ADF), (0.40, 0xE97AF5), (0.53, 0xC46CFF), (1.0, 0x8B55F8)];
const INK_X0: f32 = 529.0;
const INK_X1: f32 = 1387.0;

fn hex(v: u32) -> Color {
    let ch = |s: u32| srgb_decode(((v >> s) & 0xff) as f32 / 255.0);
    Color { r: ch(16), g: ch(8), b: ch(0), a: 1.0 }
}

fn hexa(v: u32, a: f32) -> Color {
    hex(v).alpha(a.clamp(0.0, 1.0))
}

/// Linear-light mix of two sRGB colours given as 0–255 triples, returned as a Rune colour.
fn srgb(c: [f32; 3], a: f32) -> Color {
    let ch = |v: f32| srgb_decode((v / 255.0).clamp(0.0, 1.0));
    Color { r: ch(c[0]), g: ch(c[1]), b: ch(c[2]), a: a.clamp(0.0, 1.0) }
}

/// Where the film's 1920×1080 frame sits in the window: uniformly scaled by `k` points per
/// design pixel and centred.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Fit {
    pub k: f32,
    pub ox: f32,
    pub oy: f32,
    pub w: f32,
    pub h: f32,
}

impl Fit {
    /// The film fills the box, as a 16:9 picture fills a near-16:9 screen: it scales to cover
    /// and crops the excess off two edges rather than standing in black bars (a 1.80:1 window
    /// on a 4K TV showed them down both sides). Up to 12 % larger than fitting, which covers
    /// every window the app allows (its 960 x 600 minimum crops 5 % off each side); the
    /// emblem and words sit well inside that. A box stranger than that gets bars.
    pub fn new(w: f32, h: f32) -> Fit {
        let fit = (w / W).min(h / H);
        let k = (w / W).max(h / H).min(fit * 1.12).max(1e-3);
        Fit { k, ox: (w - W * k) * 0.5, oy: (h - H * k) * 0.5, w, h }
    }
}

/// Text measurements the film took once from the real font layout.
pub struct Metrics {
    /// The tagline's letter left edges (from its left edge, without tracking), plus its width.
    pub tag_edges: Vec<f32>,
}

impl Metrics {
    pub fn measure() -> Metrics {
        let style = tag_style(1.0);
        let mut edges = vec![0.0];
        for (b, c) in TAGLINE.char_indices() {
            let prefix = &TAGLINE[..b + c.len_utf8()];
            edges.push(rune::text::measure(prefix, &[], style, None).0);
        }
        Metrics { tag_edges: edges }
    }
}

fn style(family: &'static str, size: f32, weight: f32, metrics: (f32, f32), tracking: f32) -> TextStyle {
    TextStyle {
        family: Family::Named(family),
        line_height: (metrics.0 + metrics.1) * size,
        tracking,
        ..TextStyle::new(size, weight)
    }
}

fn tag_style(k: f32) -> TextStyle {
    style(TAG_FAMILY, TAG_SIZE * k, 400.0, TAG_METRICS, 0.0)
}

fn word_style(k: f32, tracking: f32) -> TextStyle {
    style(TITLE_FAMILY, WORD_SIZE * k, 400.0, TITLE_METRICS, tracking * k)
}

fn kana_style(k: f32, tracking: f32) -> TextStyle {
    style(KANA_FAMILY, KANA_SIZE * k, 700.0, KANA_METRICS, tracking * k)
}

/// Positions in one container's coordinates: design pixels relative to `origin`, times `k`.
#[derive(Clone, Copy)]
struct Frame {
    k: f32,
    o: (f32, f32),
}

impl Frame {
    fn v(&self, d: f32) -> f32 {
        d * self.k
    }
    fn x(&self, x: f32) -> f32 {
        (x - self.o.0) * self.k
    }
    fn y(&self, y: f32) -> f32 {
        (y - self.o.1) * self.k
    }
    /// A child container covering the design rect `[x, y, w, h]`, and the frame inside it.
    fn sub(&self, x: f32, y: f32, w: f32, h: f32) -> (El, Frame) {
        let e = el().absolute(self.x(x), self.y(y)).size(self.v(w), self.v(h));
        (e, Frame { k: self.k, o: (x, y) })
    }
    fn square(&self, cx: f32, cy: f32, r: f32) -> El {
        el().absolute(self.x(cx - r), self.y(cy - r)).size(self.v(2.0 * r), self.v(2.0 * r))
    }
    /// A circle filled with a radial gradient (SVG `<circle fill="url(#radial)">`).
    fn glow(&self, cx: f32, cy: f32, r: f32, stops: &[(f32, Color)]) -> El {
        self.square(cx, cy, r).radial_gradient([0.5, 0.5], self.v(r), stops)
    }
    /// A thin horizontal ellipse filled with a horizontal gradient (SVG `<ellipse rx ry
    /// fill="url(#linear)">`): a round-ended bar `2rx × 2ry` with the same gradient along it.
    /// At these thicknesses (≤ 3 px) the bar's ends and the ellipse's taper are the same few
    /// pixels, where the gradient has already faded out.
    fn bar(&self, cx: f32, cy: f32, rx: f32, ry: f32, vertical: bool, stops: &[(f32, Color)]) -> El {
        el().absolute(self.x(cx - rx), self.y(cy - ry))
            .size(self.v(2.0 * rx), self.v(2.0 * ry))
            .radius(self.v(rx.min(ry)))
            .linear_gradient(if vertical { PI } else { PI * 0.5 }, stops)
    }
    fn dot(&self, cx: f32, cy: f32, r: f32, c: Color) -> El {
        self.square(cx, cy, r).radius(self.v(r)).fill(c)
    }
    /// A stroked circle (SVG `<circle fill="none" stroke=..>`): a round box whose border sits
    /// centred on radius `r`.
    fn ring(&self, cx: f32, cy: f32, r: f32, w: f32, c: Color) -> El {
        let ro = r + w * 0.5;
        self.square(cx, cy, ro).radius(self.v(ro)).border(self.v(w), c)
    }
    /// Text whose baseline sits at design `(x, baseline)` (left edge at `x`).
    fn label(&self, s: &str, st: TextStyle, metrics: (f32, f32), x: f32, baseline: f32, c: Color) -> El {
        let top = baseline - metrics.0 * st.size / self.k;
        text(s).font(st).color(c).absolute(self.x(x), self.y(top))
    }
}

/// The wordmark's ink: one horizontal gradient across both words, fixed in space over the settled
/// word (`INK_X0`..`INK_X1`), as the film's `userSpaceOnUse` gradient is. Rune text has one colour,
/// so the word draws in the last stop's colour and each earlier stop lays a copy over it, clipped
/// to end at the next stop and faded linearly to nothing across the span between them:
/// source-over of a linear alpha ramp is the linear blend, stop to stop.
fn ink_sweep(mut into: El, f: Frame, ws: TextStyle, word: &Line, w_anime: f32, o: f32) -> El {
    let xs: Vec<f32> = INK_STOPS.iter().map(|s| INK_X0 + s.0 * (INK_X1 - INK_X0)).collect();
    let (top, h) = (WORD_BASE - 1.2 * WORD_SIZE, 1.8 * WORD_SIZE);
    let words = |fr: Frame, c: Color| {
        [
            fr.label("Anime", ws, TITLE_METRICS, word.left, WORD_BASE, c),
            fr.label(" Library", ws, TITLE_METRICS, word.left + w_anime, WORD_BASE, c),
        ]
    };
    let last = INK_STOPS.len() - 1;
    let base = hexa(INK_STOPS[last].1, o);
    into = into.children(words(f, base));
    for i in (0..last).rev() {
        // the copy reaches from far left to the next stop, fading over [stop i, stop i + 1]
        let left = word.left.min(INK_X0) - 200.0;
        let (band, bf) = f.sub(left, top, xs[i + 1] - left, h);
        into = into.child(band.clip_fade_linear(0.0, 0.0, bf.v(xs[i + 1] - xs[i]), 0.0)
            .children(words(bf, hexa(INK_STOPS[i].1, o))));
    }
    into
}

/// An SVG gradient's stops `(offset, #rrggbb, opacity)`, times `o`, resampled for Rune.
/// SVG (Skia) interpolates between stops in unpremultiplied sRGB; Rune interpolates
/// premultiplied, which brightens the mid-band of a glow whose stops fade and change hue at
/// once. Resampling at 12 points with SVG's rule leaves Rune only short, near-straight spans.
fn svg_stops(stops: &[(f32, u32, f32)], o: f32) -> Vec<(f32, Color)> {
    const N: usize = 12;
    let rgb = |v: u32| [((v >> 16) & 0xff) as f32, ((v >> 8) & 0xff) as f32, (v & 0xff) as f32];
    (0..N)
        .map(|i| {
            let t = i as f32 / (N - 1) as f32;
            let j = stops.iter().rposition(|s| s.0 <= t).unwrap_or(0).min(stops.len() - 1);
            let (a, b) = (stops[j], stops[(j + 1).min(stops.len() - 1)]);
            let u = if b.0 > a.0 { ((t - a.0) / (b.0 - a.0)).clamp(0.0, 1.0) } else { 0.0 };
            let (ca, cb) = (rgb(a.1), rgb(b.1));
            let c = [0, 1, 2].map(|k| ca[k] + (cb[k] - ca[k]) * u);
            (t, srgb(c, (a.2 + (b.2 - a.2) * u) * o.clamp(0.0, 1.0)))
        })
        .collect()
}

fn head_glow(o: f32) -> Vec<(f32, Color)> {
    svg_stops(&[(0.0, 0xFFFFFF, 0.95), (0.4, 0xCBB8FF, 0.55), (1.0, 0xCBB8FF, 0.0)], o)
}

fn bead_glow(o: f32) -> Vec<(f32, Color)> {
    svg_stops(&[(0.0, 0xFFFFFF, 0.95), (0.18, 0xE4D9FF, 0.70), (0.45, 0xA98BFF, 0.26), (1.0, 0x7C5CF0, 0.0)], o)
}

fn scale_stops<const N: usize>(mut s: [(f32, Color); N], o: f32) -> [(f32, Color); N] {
    for (_, c) in s.iter_mut() {
        c.a *= o.clamp(0.0, 1.0);
    }
    s
}

/// What the film shows at `t` seconds, filling a `fit.w × fit.h` box.
pub fn frame(t: f32, fit: Fit, m: &Metrics, dust: &[Mote]) -> El {
    let k = fit.k;
    let stage_frame = Frame { k, o: (0.0, 0.0) };
    let push = push(t);

    // ------------------------------------------------------------------ arcs --
    let sweep = sweep(t);
    let covered = (sweep * 135.0).max(0.0);
    let arc_vis = env(t, 0.70, 0.90);
    let ring_in = if t >= CONVERGE { 0.34 + 0.66 * env(t, CONVERGE, 3.05) } else { 0.0 };

    // ----------------------------------------------------------------- pulse --
    let u = env(t, 2.46, 2.98);
    let ramp_in = env(t, 2.46, 2.60);
    let pulse_r = R_RING + 84.0 * (1.0 - (1.0 - u) * (1.0 - u));
    let pulse_o = 0.40 * (1.0 - u) * ramp_in;
    let pulse_w = 4.6 - 3.4 * u;
    let bump = 0.16 * (1.0 - u) * ramp_in;

    // ----------------------------------------------------------------- flare --
    let fl = flare(t);
    let streak_w = 150.0 + 430.0 * env(t, CONVERGE - 0.02, CONVERGE + 0.70);
    let bead_r = 14.0 + 52.0 * fl;
    let glint_rot = 9.0 * env(t, CONVERGE - 0.08, CONVERGE + 1.0);
    let glint_len = 16.0 + 40.0 * fl;

    // ------------------------------------------------------------------ halo --
    let br_w = env(t, 4.45, 5.05) * (1.0 - env(t, 5.75, 5.95));
    let breathe = (std::f32::consts::TAU * (t - 4.5) / 2.6).sin();
    let glow_kill = 1.0 - env(t, EXIT, 6.35);
    let halo_r = halo_r(t) * (1.0 + 0.05 * breathe * br_w);
    let halo_o = (halo_o(t) + bump + 0.10 * fl + 0.05 * breathe * br_w) * glow_kill;
    let corona_o = (0.62 * fl + 0.30 * env(t, 2.70, 3.30) + 0.07 * breathe * br_w) * glow_kill;

    let core_o = env(t, 0.10, 0.68) * (1.0 - env(t, 2.55, 2.95));
    let core_r = 2.0 + 1.1 * env(t, 0.20, 0.70);
    let ghost_o = env(t, 0.95, 1.70) * (1.0 - env(t, 2.35, 2.85));
    let ey = CY - EMBLEM_RISE * env(t, 3.05, 3.65);
    let ex = CX;

    // ----------------------------------------------------------------- title --
    let reveal = env(t, TITLE_IN, 4.20);
    let mask_w = 40.0 + (1820.0 - 40.0) * reveal;
    let sp_u = ((t - TITLE_IN) / 1.05).clamp(0.0, 1.0);
    let settle = 1.0 - (1.0 - sp_u).powi(3);
    let title_o = env(t, TITLE_IN, 3.72);
    let title_blur = 9.0 * (1.0 - env(t, TITLE_IN, 4.30)).powf(1.4);
    let title_glow = (0.42 * env(t, 3.55, 4.10) - 0.20 * env(t, 4.20, 4.90) + 0.05 * breathe * br_w) * glow_kill;
    let sheen_x = -0.35 + 1.7 * env(t, 3.75, 4.85);
    let sheen_o = 0.55 * env(t, 3.75, 3.95) * (1.0 - env(t, 4.70, 4.85));
    let tag_o = 1.0 - env(t, 6.22, 6.70);

    // ------------------------------------------------------------------ exit --
    let xx = ((t - 6.35) / 0.60).clamp(0.0, 1.0);
    let exit_scale = 1.0 - 0.06 * xx * xx;
    let exit_op = 1.0 - xx * xx;
    let stage_o = env(t, 0.30, 1.30) * (1.0 - env(t, 6.55, 6.92));

    let mut stage = el()
        .key("intro-stage")
        .absolute(fit.ox, fit.oy)
        .size(W * k, H * k)
        .clip_soft(0.0);

    // the stage: near-black with a midnight-indigo undertone that blooms in and dies out
    if stage_o > 0.002 {
        stage = stage.child(
            el().key("bg")
                .absolute(0.0, 0.0)
                .size(W * k, H * k)
                .radial_gradient(
                    [0.5, 0.46],
                    [0.75 * W * k, 0.75 * H * k],
                    [(0.0, hex(0x0D0B1E)), (0.55, hex(0x06060F)), (1.0, hex(0x020206))],
                )
                .opacity(stage_o),
        );
    }

    // violet dust, behind everything, with its own parallax
    let mote_stops = [(0.0, hexa(0xF1EBFF, 1.0)), (0.3, hexa(0xC6B2FF, 0.55)), (1.0, hexa(0x8F6BF5, 0.0))];
    for (i, mo) in dust.iter().enumerate() {
        if let Some(d) = mote_at(mo, t, push, ey) {
            stage = stage.child(
                stage_frame.glow(d.x, d.y, d.r, &scale_stops(mote_stops, d.o)).key(format!("m{i}")),
            );
        }
    }

    // ------------------------------------------------------------- the camera --
    let cam_k = push * exit_scale;
    let mut cam = el()
        .key("cam")
        .absolute(0.0, 0.0)
        .size(W * k, H * k)
        .origin(0.5, CAM_Y / H)
        .scale(cam_k)
        .scale_motion(Anim::INSTANT);
    if exit_op < 0.999 {
        cam = cam.opacity(exit_op.max(0.0));
    }
    let f = stage_frame;

    // atmosphere
    if halo_o > 0.001 {
        let o = halo_o.min(1.0);
        cam = cam.child(
            f.glow(ex, ey, halo_r, &svg_stops(&[
                (0.0, 0x8B5CF6, 0.50),
                (0.38, 0x6D3FD6, 0.24),
                (0.72, 0x4B34B8, 0.11),
                (1.0, 0x3B2A9E, 0.0),
            ], o))
            .key("halo"),
        );
    }

    // corona bloom: a blurred copy of the ring (SVG feGaussianBlur σ 11 → layer blur σ 11)
    if corona_o > 0.002 {
        cam = cam.child(
            f.ring(ex, ey, R_RING, 10.0, hex(RING_DEEP))
                .key("bloom")
                .blur(11.0 * k * cam_k)
                .opacity(corona_o.min(1.0)),
        );
    }

    // restrained depth: two ghost echoes of the circle
    if ghost_o > 0.002 {
        cam = cam
            .child(f.ring(ex, ey, 196.0, 1.2, hexa(0x8F7AE0, ghost_o * 0.55)).key("ghost1"))
            .child(f.ring(ex, ey, 221.0, 1.0, hexa(0x8F7AE0, ghost_o * 0.30)).key("ghost2"));
    }

    // the dark disc of the eclipse
    let disc_o = env(t, 2.55, 3.05);
    if disc_o > 0.002 {
        cam = cam.child(
            f.square(ex, ey, R_DISC)
                .key("disc")
                .radius(f.v(R_DISC))
                .radial_gradient([0.5, 0.42], f.v(0.62 * 2.0 * R_DISC), [(0.0, hexa(0x100C24, disc_o)), (1.0, hexa(0x050310, disc_o))]),
        );
    }
    let edge_o = 0.5 * env(t, 2.70, 3.20);
    if edge_o > 0.002 {
        cam = cam.child(f.ring(ex, ey, R_DISC, 1.3, hexa(DISC_EDGE, edge_o)).key("disc-edge"));
    }
    let hair_o = 0.38 * env(t, 2.80, 3.30);
    if hair_o > 0.002 {
        cam = cam.child(f.ring(ex, ey, R_CORONA, 1.5, hexa(CORONA, hair_o)).key("hairline"));
    }

    // the converging arcs with their fading trails: one stroke per 3° segment, round caps,
    // each with its own width and opacity, as the film draws one SVG arc path per segment
    if t < CONVERGE && arc_vis > 0.004 && covered > 0.5 {
        let box_r = R_RING + 20.0;
        let (host, af) = f.sub(ex - box_r, ey - box_r, 2.0 * box_r, 2.0 * box_r);
        let to = |p: (f32, f32)| [af.x(ex + p.0), af.y(ey + p.1)];
        let mut shape = Shape::new();
        let seg = |shape: Shape, a0: f32, a1: f32, behind: f32| {
            let opacity = (0.26 + 0.74 * (-behind / 62.0).exp()) * arc_vis;
            let width = 1.5 + 1.7 * (-behind / 48.0).exp();
            shape.line(to(pt(0.0, 0.0, R_RING, a0)), to(pt(0.0, 0.0, R_RING, a1)), af.v(width), LineCap::Round, hexa(ARC, opacity))
        };
        let head_a = -90.0 + covered;
        let mut i = 0.0_f32;
        loop {
            let hi = head_a - i * ARC_STEP;
            if hi <= -90.0 {
                break;
            }
            let lo = (hi - ARC_STEP).max(-90.0);
            shape = seg(shape, lo, hi, head_a - (hi + lo) * 0.5);
            i += 1.0;
        }
        let head_b = -90.0 - covered;
        let mut i = 0.0_f32;
        loop {
            let lo = head_b + i * ARC_STEP;
            if lo >= -90.0 {
                break;
            }
            let hi = (lo + ARC_STEP).min(-90.0);
            shape = seg(shape, hi, lo, (hi + lo) * 0.5 - head_b);
            i += 1.0;
        }
        cam = cam.child(host.key("arcs").child(canvas(shape).absolute(0.0, 0.0).size(af.v(2.0 * box_r), af.v(2.0 * box_r))));
        // luminous heads, brightening as they approach each other
        let near = env(t, 2.05, CONVERGE);
        let hr = 4.8 + 5.0 * near;
        for (n, a) in [head_a, head_b].into_iter().enumerate() {
            let (hx, hy) = pt(ex, ey, R_RING, a);
            cam = cam
                .child(f.glow(hx, hy, hr, &head_glow(arc_vis)).key(format!("head-glow{n}")))
                .child(f.dot(hx, hy, 2.1, hexa(HEAD, arc_vis)).key(format!("head{n}")));
        }
    }

    // the completed ring, stroked with a horizontal gradient: a gradient-filled disc with a
    // round hole punched through it (SVG `stroke="url(#ringGrad)"`)
    if ring_in > 0.002 {
        let w = 3.4;
        let ro = R_RING + w * 0.5;
        let ri = R_RING - w * 0.5;
        // a half-point anti-aliased inner edge
        let feather = 0.35;
        cam = cam.child(
            f.square(ex, ey, ro)
                .key("ring")
                .radius(f.v(ro))
                .linear_gradient(PI * 0.5, [(0.0, hex(RING_LO)), (0.5, hex(RING_HI)), (1.0, hex(RING_DEEP))])
                .cutout_circle([f.v(ro), f.v(ro)], f.v(ri) - feather, f.v(ri) + feather)
                .opacity(ring_in.min(1.0)),
        );
    }

    // the diamond ring: the convergence point keeps a small jewel of light
    let jewel_o = (0.55 * env(t, 2.50, 3.00) * glow_kill + 0.15 * breathe * br_w).clamp(0.0, 1.0);
    if jewel_o > 0.002 {
        cam = cam.child(f.glow(ex, ey + R_RING, 12.0, &bead_glow(jewel_o)).key("jewel"));
    }
    let marker_o = 0.95 * env(t, 2.50, 2.85);
    if marker_o > 0.002 {
        cam = cam.child(f.dot(ex, ey + R_RING, 3.1, hexa(MARKER, marker_o)).key("marker"));
    }

    // the flare: bead bloom, anamorphic streak and a turning four-point glint. The SVG ellipses
    // filled with linear gradients become radial gradients stretched to the same ellipses.
    if fl > 0.002 {
        let by = ey + R_RING;
        // the SVG streakGrad and glintGrad, end to end across the ellipse
        let streak = |o: f32| {
            [
                (0.0, hexa(0x7C5CF0, 0.0)),
                (0.3, hexa(0x9C80FA, 0.35 * o)),
                (0.5, hexa(0xF7F3FF, o)),
                (0.7, hexa(0x9C80FA, 0.35 * o)),
                (1.0, hexa(0x7C5CF0, 0.0)),
            ]
        };
        let glint = |o: f32| [(0.0, hexa(0xFFFFFF, 0.0)), (0.5, hexa(0xFFFFFF, o)), (1.0, hexa(0xFFFFFF, 0.0))];
        let gl = glint_len;
        let span = gl.max(gl * 0.45) + 2.0;
        let (gbox, gf) = f.sub(ex - span, by - span, 2.0 * span, 2.0 * span);
        cam = cam
            .child(f.glow(ex, by, bead_r, &bead_glow(fl)).key("flare-bead"))
            .child(f.bar(ex, by, streak_w, 9.0, false, &streak(0.22 * fl)).key("streak-haze"))
            .child(f.bar(ex, by, streak_w, 1.6, false, &streak(0.85 * fl)).key("streak-core"))
            .child(
                gbox.key("glint")
                    .origin(0.5, 0.5)
                    .rotate(glint_rot.to_radians())
                    .rotate_motion(Anim::INSTANT)
                    .child(gf.bar(ex, by, gl, 1.3, false, &glint(0.9 * fl)))
                    .child(gf.bar(ex, by, 1.1, gl * 0.45, true, &glint(0.55 * fl))),
            );
    }

    // hero highlight travelling once across the top of the ring: seven short arcs
    if t > 4.70 && t < 5.55 {
        let v = ((t - 4.75) / 0.70).clamp(0.0, 1.0);
        let mid = 200.0 + 140.0 * (v * v * (3.0 - 2.0 * v));
        let fade = env(t, 4.75, 5.00) * (1.0 - env(t, 5.25, 5.50));
        if fade > 0.004 {
            let box_r = R_RING + 10.0;
            let (host, af) = f.sub(ex - box_r, ey - box_r, 2.0 * box_r, 2.0 * box_r);
            let mut shape = Shape::new();
            for kk in -3..=3 {
                let off = kk as f32 * 7.0;
                let o = fade * (-(off * off) / 130.0).exp() * 0.95;
                // an 8° arc: three chords, close enough to the circle at this size
                let pts: Vec<[f32; 2]> = (0..=3)
                    .map(|j| {
                        let (x, y) = pt(ex, ey, R_RING, mid + off - 4.0 + j as f32 * 8.0 / 3.0);
                        [af.x(x), af.y(y)]
                    })
                    .collect();
                for w in pts.windows(2) {
                    shape = shape.line(w[0], w[1], af.v(4.2), LineCap::Butt, hexa(0xF2EDFF, o));
                }
                // round caps at the two ends, as the SVG stroke-linecap="round"
                for p in [pts[0], pts[3]] {
                    shape = shape.line(p, p, af.v(4.2), LineCap::Round, hexa(0xF2EDFF, o));
                }
            }
            cam = cam.child(host.key("highlight").child(canvas(shape).absolute(0.0, 0.0).size(af.v(2.0 * box_r), af.v(2.0 * box_r))));
        }
    }

    // convergence pulse: one brief, soft violet ring
    if pulse_o > 0.002 {
        cam = cam.child(f.ring(ex, ey, pulse_r, pulse_w, hexa(PULSE, pulse_o)).key("pulse"));
    }

    // the originating point of light
    if core_o > 0.002 {
        cam = cam
            .child(f.glow(ex, ey, 26.0, &svg_stops(&[(0.0, 0xE9DEFD, 0.9), (1.0, 0xE9DEFD, 0.0)], core_o)).key("core-glow"))
            .child(f.dot(ex, ey, core_r, hexa(0xF4EFFF, core_o)).key("core"));
    }

    // ------------------------------------------------------------------ title --
    if t >= TITLE_IN {
        cam = cam.child(title(t, k, cam_k, mask_w, settle, title_o, title_blur, title_glow, sheen_x, sheen_o, f));
    }

    // ---------------------------------------------------------------- tagline --
    if t >= TAG_IN - 0.06 && tag_o > 0.002 {
        cam = cam.child(tagline(t, k, cam_k, tag_o, m, f));
    }

    stage.child(cam)
}

/// One line of the title lockup, placed centred on the ring's axis.
struct Line {
    left: f32,
    width: f32,
}

/// Rune's measured width includes the tracking after the last letter; the film's SVG
/// `text-anchor="middle"` centres without it, so centre on the width less one `tracking`.
fn centred(s: &str, st: TextStyle, k: f32) -> Line {
    let width = rune::text::measure(s, &[], st, None).0 / k;
    let ink = width - st.tracking / k;
    Line { left: CX - ink * 0.5, width }
}

#[allow(clippy::too_many_arguments)]
fn title(
    t: f32,
    k: f32,
    cam_k: f32,
    mask_w: f32,
    settle: f32,
    title_o: f32,
    title_blur: f32,
    title_glow: f32,
    sheen_x: f32,
    sheen_o: f32,
    f: Frame,
) -> El {
    // the wordmark: "Anime Library", tracking settling from 0.30 em to 0.05 em
    let tracking = WORD_TRACK_START - (WORD_TRACK_START - WORD_TRACK_END) * settle;
    let ws = word_style(k, tracking);
    let w_anime = rune::text::measure("Anime", &[], ws, None).0 / k;
    let w_lib = rune::text::measure(" Library", &[], ws, None).0 / k;
    let word = Line { left: CX - (w_anime + w_lib - tracking) * 0.5, width: w_anime + w_lib };

    // the katakana line trails by 0.30 s on its own clock
    let ku = ((t - TITLE_IN - KANA_DELAY) / 1.05).clamp(0.0, 1.0);
    let ksettle = 1.0 - (1.0 - ku).powi(3);
    let ktrack = KANA_TRACK_START - (KANA_TRACK_START - KANA_TRACK_END) * ksettle;
    let ks = kana_style(k, ktrack);
    let kana = centred(KANA, ks, k);
    let kana_o = env(t, TITLE_IN + KANA_DELAY, TITLE_IN + KANA_DELAY + 0.45);

    // the centre-out wipe: an SVG mask rect with 12 % linear feathers → a soft linear clip
    let (wx, wy, ww, wh) = (CX - mask_w * 0.5, 590.0, mask_w, 280.0);
    let (wipe, wf) = f.sub(wx, wy, ww, wh);
    let feather = f.v(0.12 * mask_w);
    let mut wipe = wipe.key("wipe").clip_fade_linear(feather, 0.0, feather, 0.0);

    // everything inside the wipe lays out in a block around the title
    let block = (300.0, 560.0, 1320.0, 300.0);

    // a soft violet glow beneath the letters, lit by the eclipse (σ 16)
    if title_glow > 0.002 {
        let (g, gf) = wf.sub(block.0, block.1, block.2, block.3);
        let c = hex(0x8B5CF6);
        let mut g = g.key("title-glow").blur(16.0 * k * cam_k).opacity(title_glow.min(1.0));
        g = ink_sweep(g, gf, ws, &word, w_anime, 1.0);
        if kana_o > 0.002 {
            g = g.child(gf.label(KANA, ks, KANA_METRICS, kana.left, KANA_BASE, c.alpha(kana_o)));
        }
        wipe = wipe.child(g);
    }

    if title_o > 0.002 {
        let (ink, inf) = wf.sub(block.0, block.1, block.2, block.3);
        let mut ink = ink.key("title-ink");
        if title_o < 0.999 {
            ink = ink.opacity(title_o);
        }
        // the letters sharpen out of a soft blur (SVG feGaussianBlur → layer blur)
        let (sharp, sf) = inf.sub(block.0, block.1, block.2, block.3);
        let mut sharp = sharp.key("title-sharp");
        if title_blur > 0.01 {
            sharp = sharp.blur(title_blur * k * cam_k);
        }
        // the ink: one continuous sweep of the Anime Library logo's light, sakura through orchid
        // and purple into violet (SVG linearGradient in user space over the settled word)
        sharp = ink_sweep(sharp, sf, ws, &word, w_anime, 1.0);
        if kana_o > 0.002 {
            sharp = sharp.child(sf.label(KANA, ks, KANA_METRICS, kana.left, KANA_BASE, hexa(KANA_INK, kana_o)));
        }
        ink = ink.child(sharp);

        // one pass of lavender sheen across the settled letters: a white copy clipped to a
        // band with linear feathers (the SVG sheenGrad's 0 → 0.85 → 0 stops)
        if sheen_o > 0.002 {
            let sheen_band = |s: &str, st: TextStyle, metrics: (f32, f32), x: f32, base: f32, line: &Line, o: f32| -> Option<El> {
                let sx = line.left + sheen_x * line.width;
                let half = 0.10 * line.width;
                if sx + half < line.left || sx - half > line.left + line.width {
                    return None;
                }
                let top = base - metrics.0 * st.size / k - 10.0;
                let h = (metrics.0 + metrics.1) * st.size / k + 20.0;
                let (band, bf) = inf.sub(sx - half, top, 2.0 * half, h);
                Some(
                    band.clip_fade_linear(bf.v(half), 0.0, bf.v(half), 0.0)
                        .child(bf.label(s, st, metrics, x, base, Color::WHITE.alpha((0.85 * sheen_o * o).min(1.0)))),
                )
            };
            let mut sheen = el().absolute(0.0, 0.0).key("sheen");
            for e in [
                sheen_band("Anime", ws, TITLE_METRICS, word.left, WORD_BASE, &word, 1.0),
                sheen_band(" Library", ws, TITLE_METRICS, word.left + w_anime, WORD_BASE, &word, 1.0),
                (kana_o > 0.002).then(|| sheen_band(KANA, ks, KANA_METRICS, kana.left, KANA_BASE, &kana, kana_o)).flatten(),
            ]
            .into_iter()
            .flatten()
            {
                sheen = sheen.child(e);
            }
            ink = ink.child(sheen);
        }
        wipe = wipe.child(ink);
    }
    wipe
}

fn tagline(t: f32, k: f32, cam_k: f32, tag_o: f32, m: &Metrics, f: Frame) -> El {
    let n = TAGLINE.chars().count();
    let edges = &m.tag_edges;
    let centres: Vec<f32> = (0..n).map(|i| (edges[i] + edges[i + 1]) * 0.5 + TAG_TRACK * i as f32).collect();
    let tag_w = edges[n] + TAG_TRACK * (n as f32 - 1.0);
    let tag_left = CX - tag_w * 0.5;
    let base = TAG_BASE;

    // the comet: eased so it leaves gently and arrives gently, but never crawls
    let w_u = ((t - TAG_IN) / 0.95).clamp(0.0, 1.0);
    let w_e = 0.45 * w_u + 0.55 * w_u * w_u * (3.0 - 2.0 * w_u);
    let (path_a, path_b) = (tag_left - 46.0, tag_left + tag_w + 34.0);
    let head_x = path_a + (path_b - path_a) * w_e;
    let head_y = base + 15.0;
    let head_o = env(t, TAG_IN - 0.04, TAG_IN + 0.10) * (1.0 - env(t, TAG_IN + 0.88, TAG_IN + 1.10));
    let shimmer_x = (tag_left - 90.0) + (tag_w + 180.0) * env(t, 5.45, 6.10);
    let shimmer_on = env(t, 5.40, 5.55) * (1.0 - env(t, 5.95, 6.15));
    let (ink_lo, ink_hi) = ([226.0_f32, 218.0, 251.0], [255.0_f32, 255.0, 255.0]);

    let block = (300.0, 760.0, 1320.0, 120.0);
    let (group, gf) = f.sub(block.0, block.1, block.2, block.3);
    let mut group = group.key("tagline");
    if tag_o < 0.999 {
        group = group.opacity(tag_o);
    }
    let st = tag_style(k);
    let (halo_box, hf) = gf.sub(block.0, block.1, block.2, block.3);
    let mut halos: Vec<El> = Vec::new();
    let mut letters: Vec<El> = Vec::new();
    for (i, ch) in TAGLINE.chars().enumerate() {
        if ch == ' ' {
            continue;
        }
        let cx = tag_left + centres[i];
        let u = ((head_x - cx + 14.0) / 70.0).clamp(0.0, 1.0);
        let alpha = env(u, 0.0, 0.35);
        let flash = if u > 0.0 { (-((u - 0.28) / 0.20).powi(2)).exp() } else { 0.0 };
        let lift = -3.0 * (PI * u).sin();
        let shimmer = 0.45 * shimmer_on * (-((cx - shimmer_x) / 60.0).powi(2)).exp();
        let bright = (0.95 * flash + shimmer).min(1.0);
        let c = [0, 1, 2].map(|j| (ink_lo[j] + (ink_hi[j] - ink_lo[j]) * bright).round());
        let glow = ((0.9 * flash + 0.6 * shimmer) * alpha).min(1.0);
        let x = tag_left + edges[i] + TAG_TRACK * i as f32;
        let s = ch.to_string();
        if alpha > 0.002 {
            letters.push(gf.label(&s, st, TAG_METRICS, x, base + lift, srgb(c, alpha)).key(format!("l{i}")));
        }
        if glow > 0.004 {
            halos.push(hf.label(&s, st, TAG_METRICS, x, base + lift, hexa(0x9B7BFF, glow)).key(format!("h{i}")));
        }
    }
    // a soft violet halo under the igniting letters (SVG tagGlow, σ 6)
    if !halos.is_empty() {
        group = group.child(halo_box.key("tag-halo").blur(6.0 * k * cam_k).children(halos));
    }
    group = group.children(letters);

    // the comet's fading trail: short round-capped segments behind the head
    if head_o > 0.004 {
        let mut shape = Shape::new();
        for kk in 0..34 {
            let x1 = head_x - 6.0 * kk as f32;
            let x0 = x1 - 6.0;
            if x1 < path_a {
                break;
            }
            let behind = 6.0 * kk as f32 + 3.0;
            let o = (0.08 + 0.85 * (-behind / 46.0).exp()) * head_o * (1.0 - (behind / 204.0)).max(0.0);
            let w = 0.9 + 1.6 * (-behind / 40.0).exp();
            shape = shape.line(
                [gf.x(x0.max(path_a)), gf.y(head_y)],
                [gf.x(x1), gf.y(head_y)],
                gf.v(w),
                LineCap::Round,
                hexa(ARC, o),
            );
        }
        group = group
            .child(canvas(shape).key("comet-trail").absolute(0.0, 0.0).size(gf.v(block.2), gf.v(block.3)))
            .child(gf.glow(head_x, head_y, 9.0, &head_glow(head_o)).key("comet-glow"))
            .child(gf.dot(head_x, head_y, 2.2, hexa(HEAD, head_o)).key("comet"));
    }
    group
}

/// The root every frame hangs from: black, fills its parent, and lands every change at once.
pub fn root(fit: Option<Fit>, content: Option<El>, fade: f32) -> El {
    let mut root = el()
        .key("anime-intro")
        .w_full()
        .h_full()
        .fill(Color::BLACK)
        .instant_changes()
        .motion(Spring::NONE);
    if let (Some(_), Some(c)) = (fit, content) {
        let c = if fade < 0.999 { el().key("intro-fade").w_full().h_full().opacity(fade.max(0.0)).child(c) } else { c };
        root = root.child(c);
    }
    root
}

#[cfg(test)]
mod fit_tests {
    use super::{Fit, H, W};

    /// No black bars: the film covers a near-16:9 window, cropping a sliver of two edges.
    #[test]
    fn the_film_fills_a_near_widescreen_window() {
        for (w, h) in [(1626.0, 902.5), (1920.0, 1080.0), (1600.0, 1000.0), (960.0, 600.0)] {
            let f = Fit::new(w, h);
            assert!(f.ox <= 0.001 && f.oy <= 0.001, "{w}x{h}: bars ({}, {})", f.ox, f.oy);
            assert!(W * f.k >= w - 0.01 && H * f.k >= h - 0.01, "{w}x{h}: not covered");
        }
        // a window far from 16:9 is cropped at most 12 % past fitting, then gets bars
        let tall = Fit::new(1000.0, 1000.0);
        assert!((tall.k - 1000.0 / W * 1.12).abs() < 1e-4);
    }
}
