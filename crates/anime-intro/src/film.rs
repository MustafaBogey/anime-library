//! The film's timing and geometry, ported line for line from the approved fframes source
//! (`Video/animelibrary-eclipse/src/lib.rs`). Everything here is pure maths in the film's
//! 1920×1080 design space; `draw.rs` turns one moment of it into Rune elements.

use std::f32::consts::TAU;

pub const W: f32 = 1920.0;
pub const H: f32 = 1080.0;
/// The film's length in seconds.
pub const DURATION: f32 = 7.0;

// ---------------------------------------------------------------- geometry --
pub const CX: f32 = 960.0;
pub const CY: f32 = 540.0;
pub const EMBLEM_RISE: f32 = 124.0;
pub const R_RING: f32 = 170.0;
pub const R_CORONA: f32 = 150.0;
pub const R_DISC: f32 = 130.0;
pub const ARC_STEP: f32 = 3.0;
/// The camera pushes in about this point.
pub const CAM_Y: f32 = 585.0;

// ------------------------------------------------------------------- beats --
pub const CONVERGE: f32 = 2.45;
pub const TITLE_IN: f32 = 3.35;
pub const TAG_IN: f32 = 4.35;
pub const EXIT: f32 = 5.90;

// -------------------------------------------------------------- typography --
pub const TAGLINE: &str = "Your anime world awaits.";
pub const TAG_SIZE: f32 = 38.0;
pub const TAG_TRACK: f32 = 4.0;
pub const WORD_CAP_TOP: f32 = 628.0;
pub const WORD_SIZE: f32 = 92.0;
pub const WORD_BASE: f32 = WORD_CAP_TOP + 0.73 * WORD_SIZE;
pub const WORD_TRACK_START: f32 = 0.30 * WORD_SIZE;
pub const WORD_TRACK_END: f32 = 0.05 * WORD_SIZE;
pub const KANA: &str = "アニメライブラリー";
pub const KANA_SIZE: f32 = 26.0;
pub const KANA_BASE: f32 = WORD_BASE + 0.21 * WORD_SIZE + 30.0 + 0.85 * KANA_SIZE;
pub const KANA_TRACK_END: f32 = 0.55 * KANA_SIZE;
pub const KANA_TRACK_START: f32 = KANA_TRACK_END * 1.75;
pub const KANA_DELAY: f32 = 0.30;
pub const TAG_BASE: f32 = KANA_BASE + 71.0;

/// Smooth 0 → 1 between a and b (the film's `env`, a smoothstep).
pub fn env(t: f32, a: f32, b: f32) -> f32 {
    let x = ((t - a) / (b - a)).clamp(0.0, 1.0);
    x * x * (3.0 - 2.0 * x)
}

/// Point on a circle, angle in degrees (0 = +x, growing clockwise on screen).
pub fn pt(cx: f32, cy: f32, r: f32, deg: f32) -> (f32, f32) {
    let a = deg.to_radians();
    (cx + r * a.cos(), cy + r * a.sin())
}

/// The flare's envelope: rises as the arc heads meet, peaks 80 ms after, decays softly.
pub fn flare(t: f32) -> f32 {
    env(t, CONVERGE - 0.08, CONVERGE + 0.08) * (1.0 - env(t, CONVERGE + 0.08, CONVERGE + 0.95))
}

/// CSS `cubic-bezier(x1, y1, x2, y2)` at progress `x`, as fframes' `CubicBezierRuntime` solves it.
fn bezier(x1: f32, y1: f32, x2: f32, y2: f32, x: f32) -> f32 {
    let x = x.clamp(0.0, 1.0);
    let (cx, cy) = (3.0 * x1, 3.0 * y1);
    let (bx, by) = (3.0 * (x2 - x1) - cx, 3.0 * (y2 - y1) - cy);
    let (ax, ay) = (1.0 - cx - bx, 1.0 - cy - by);
    let sx = |u: f32| ((ax * u + bx) * u + cx) * u;
    let dx = |u: f32| (3.0 * ax * u + 2.0 * bx) * u + cx;
    let mut u = x;
    for _ in 0..8 {
        let e = sx(u) - x;
        if e.abs() < 1e-6 {
            break;
        }
        let d = dx(u);
        if d.abs() < 1e-6 {
            break;
        }
        u -= e / d;
    }
    if !(0.0..=1.0).contains(&u) || (sx(u) - x).abs() > 1e-4 {
        let (mut lo, mut hi) = (0.0_f32, 1.0_f32);
        u = x;
        for _ in 0..40 {
            if sx(u) < x { lo = u } else { hi = u }
            u = 0.5 * (lo + hi);
        }
    }
    ((ay * u + by) * u + cy) * u
}

#[derive(Clone, Copy)]
pub enum Ease {
    Out,
    InOut,
}

impl Ease {
    fn at(self, x: f32) -> f32 {
        match self {
            Ease::Out => bezier(0.0, 0.0, 0.58, 1.0, x),
            Ease::InOut => bezier(0.42, 0.0, 0.58, 1.0, x),
        }
    }
}

/// An fframes `timeline!`: tweens between times, holding the previous value in the gaps.
pub fn timeline(t: f32, keys: &[(f32, f32, f32, f32, Ease)]) -> f32 {
    let mut value = keys.first().map(|k| k.2).unwrap_or(0.0);
    for &(a, b, from, to, ease) in keys {
        if t < a {
            return value;
        }
        if t < b {
            return from + (to - from) * ease.at((t - a) / (b - a));
        }
        value = to;
    }
    value
}

/// 0 → 4/3 arc sweep progress: 1.0 = 135°, 4/3 = 180° (converged at `CONVERGE`).
///
/// One move. The film's two (an ease-in-out to 135° at 2.00 s, then an ease-out to 180°) met
/// with the arcs at rest and left at full speed: on screen they stalled at 135° and lurched on.
pub fn sweep(t: f32) -> f32 {
    timeline(t, &[(0.70, CONVERGE, 0.0, 1.333_333_4, Ease::InOut)])
}

pub fn halo_r(t: f32) -> f32 {
    timeline(t, &[
        (0.00, 0.70, 118.0, 152.0, Ease::Out),
        (0.70, 2.55, 152.0, 338.0, Ease::InOut),
        (2.55, 3.05, 338.0, 236.0, Ease::InOut),
    ])
}

pub fn halo_o(t: f32) -> f32 {
    timeline(t, &[
        (0.00, 0.70, 0.0, 0.085, Ease::Out),
        (0.70, 2.55, 0.085, 0.200, Ease::InOut),
        (2.55, 3.05, 0.200, 0.135, Ease::InOut),
    ])
}

/// Slow cinematic push-in of the whole frame.
pub fn push(t: f32) -> f32 {
    timeline(t, &[(0.40, 6.10, 1.0, 1.028, Ease::InOut)])
}

/// One mote of violet dust, in screen space around the frame centre.
pub struct Mote {
    pub x: f32,
    pub y: f32,
    /// Depth 0 (far) .. 1 (near): size, brightness, drift speed and parallax grow with it.
    pub z: f32,
    pub phase: f32,
    pub sway: f32,
    pub birth: f32,
}

/// The film's 72 motes, from the same deterministic LCG.
pub fn motes() -> Vec<Mote> {
    let mut s: u32 = 0x5EC1_1B5E;
    let mut rnd = move || {
        s = s.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        (s >> 8) as f32 / (1u32 << 24) as f32
    };
    let mut out = Vec::new();
    while out.len() < 72 {
        let x = rnd() * 2040.0 - 60.0;
        let y = rnd() * 1180.0 - 50.0;
        let dx = (x - CX) / 760.0;
        let dy = (y - 560.0) / 330.0;
        let z = rnd().powf(1.6);
        if dx * dx + dy * dy < 0.55 && z > 0.45 {
            continue;
        }
        out.push(Mote { x, y, z, phase: rnd() * TAU, sway: 0.6 + rnd() * 0.9, birth: 0.9 + rnd() * 1.1 });
    }
    out
}

/// A mote as drawn at time `t`: centre, radius of its glow and opacity.
pub struct MoteDraw {
    pub x: f32,
    pub y: f32,
    pub r: f32,
    pub o: f32,
}

/// Violet dust: three depths drifting upward, twinkling, parallaxed by the push, lit by the
/// flare as a wave travelling outward from the convergence point.
pub fn mote_at(m: &Mote, t: f32, push: f32, emblem_cy: f32) -> Option<MoteDraw> {
    let (fx, fy) = (CX, CY + R_RING);
    let exit = 1.0 - env(t, 6.10, 6.85);
    let vis = env(t, m.birth, m.birth + 1.1) * exit;
    if vis < 0.003 {
        return None;
    }
    let speed = 6.0 + 16.0 * m.z;
    let x0 = m.x + (m.phase + t * 0.35 * m.sway).sin() * (4.0 + 10.0 * m.z);
    let y0 = m.y - speed * t;
    let k = 1.0 + (push - 1.0) * (0.4 + 2.2 * m.z);
    let x = CX + (x0 - CX) * k;
    let y = CY + (y0 - CY) * k;
    let dist = ((x - fx).powi(2) + (y - fy).powi(2)).sqrt();
    let wave = flare(t - dist / 1400.0) * (1.0 - (dist / 1300.0).min(1.0));
    let twinkle = 0.72 + 0.28 * (m.phase * 3.0 + t * (1.4 + 1.6 * m.sway)).sin();
    let o = (0.10 + 0.42 * m.z) * twinkle * vis + 0.55 * wave * vis;
    let r = 0.9 + 2.3 * m.z;
    let de = ((x - CX).powi(2) + (y - emblem_cy).powi(2)).sqrt();
    let o = o * env(de, R_DISC - 10.0, R_RING + 40.0);
    if o < 0.004 {
        return None;
    }
    Some(MoteDraw { x, y, r: r * 3.2, o: o.min(1.0) })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn eases_match_css() {
        assert!((Ease::InOut.at(0.5) - 0.5).abs() < 1e-4);
        assert!(Ease::Out.at(0.0).abs() < 1e-6 && (Ease::Out.at(1.0) - 1.0).abs() < 1e-6);
        // ease-out at 0.25 is about 0.39 for cubic-bezier(0, 0, .58, 1)
        assert!((Ease::Out.at(0.25) - 0.39).abs() < 0.02, "{}", Ease::Out.at(0.25));
    }

    #[test]
    fn timelines_hold_between_keys() {
        assert_eq!(push(0.0), 1.0);
        assert!((push(7.0) - 1.028).abs() < 1e-6);
        assert!((sweep(CONVERGE) - 1.333_333_4).abs() < 1e-5);
        assert!((halo_r(5.0) - 236.0).abs() < 1e-4);
    }

    /// The arcs never stall on their way round: from soon after they start until just before
    /// they meet, their speed changes smoothly and never drops near zero.
    #[test]
    fn the_arcs_sweep_without_a_stall() {
        let dt = 1.0 / 240.0;
        let speed = |t: f32| (sweep(t + dt) - sweep(t)) / dt;
        let (mut t, mut last) = (0.95_f32, speed(0.95));
        while t < CONVERGE - 0.15 {
            let v = speed(t);
            assert!(v > 0.2, "stalled at {t:.3} s ({v:.3}/s)");
            assert!((v - last).abs() < 0.05, "lurched at {t:.3} s ({last:.3} -> {v:.3}/s)");
            last = v;
            t += dt;
        }
    }

    #[test]
    fn dust_has_seventy_two_motes() {
        assert_eq!(motes().len(), 72);
    }
}
