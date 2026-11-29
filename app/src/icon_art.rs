// The eclipse mark as pixels: a violet ring around a black disc, with the diamond-ring bead of
// light at its base and a soft violet corona. One function feeds both the tray icon (at run time)
// and the exe's multi-size .ico (`build.rs` includes this file), so they can never drift apart.
// No inner doc comments here: `build.rs` pulls this file in with `include!`.

/// Straight-alpha RGBA rows, `size × size × 4` bytes.
pub fn eclipse_icon(size: u32) -> Vec<u8> {
    let n = size as usize;
    let u = size as f32;
    let (cx, cy) = (u * 0.5, u * 0.47);
    let ring_r = u * 0.385;
    let ring_w = u * if size <= 20 { 0.11 } else { 0.085 };
    let disc_r = ring_r - ring_w * 0.5;
    let bead_r = u * if size <= 20 { 0.11 } else { 0.085 };
    let (bx, by) = (cx, cy + ring_r);
    // supersample small sizes harder: their edges are most of the picture
    let ss: usize = if size <= 32 { 6 } else { 4 };
    let mut out = vec![0u8; n * n * 4];
    let lerp = |a: [f32; 3], b: [f32; 3], t: f32| [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t, a[2] + (b[2] - a[2]) * t];
    let violet_hi = [0.722, 0.643, 1.0];
    let violet = [0.545, 0.361, 0.965];
    let lavender = [0.886, 0.855, 0.984];
    for y in 0..n {
        for x in 0..n {
            // premultiplied accumulation over the subsamples
            let mut acc = [0.0f32; 4];
            for sy in 0..ss {
                for sx in 0..ss {
                    let px = x as f32 + (sx as f32 + 0.5) / ss as f32;
                    let py = y as f32 + (sy as f32 + 0.5) / ss as f32;
                    let d = ((px - cx).powi(2) + (py - cy).powi(2)).sqrt();
                    let db = ((px - bx).powi(2) + (py - by).powi(2)).sqrt();
                    // layers, back to front: corona, disc, ring, bead glow, bead
                    let mut c = [0.0f32; 3];
                    let mut a = 0.0f32;
                    let mut over = |col: [f32; 3], alpha: f32| {
                        let alpha = alpha.clamp(0.0, 1.0);
                        for i in 0..3 {
                            c[i] = col[i] * alpha + c[i] * (1.0 - alpha);
                        }
                        a = alpha + a * (1.0 - alpha);
                    };
                    let outside = (d - (ring_r + ring_w * 0.5)).max(0.0) / (u * 0.07);
                    over(violet, 0.55 * (-outside * outside).exp() * if d > ring_r { 1.0 } else { 0.0 });
                    if d <= disc_r {
                        // an off-centre midnight disc, lit faintly from below like the film's
                        let t = ((py - (cy - disc_r)) / (2.0 * disc_r)).clamp(0.0, 1.0);
                        over(lerp([0.0, 0.0, 0.0], [0.07, 0.045, 0.14], t * t), 1.0);
                    }
                    if (d - ring_r).abs() <= ring_w * 0.5 {
                        // the ring: violet_hi at the top warming to violet, lavender near the bead
                        let t = ((py - (cy - ring_r)) / (2.0 * ring_r)).clamp(0.0, 1.0);
                        let base = lerp(violet_hi, violet, t);
                        let near = (1.0 - db / (u * 0.3)).clamp(0.0, 1.0);
                        over(lerp(base, lavender, near * 0.7), 1.0);
                    }
                    let g = db / (u * 0.16);
                    over(lavender, 0.85 * (-g * g).exp());
                    if db <= bead_r {
                        over([1.0, 1.0, 1.0], 1.0);
                    }
                    for i in 0..3 {
                        acc[i] += c[i];
                    }
                    acc[3] += a;
                }
            }
            let k = (ss * ss) as f32;
            let a = acc[3] / k;
            let o = (y * n + x) * 4;
            if a > 0.0 {
                for i in 0..3 {
                    out[o + i] = ((acc[i] / k / a).clamp(0.0, 1.0) * 255.0).round() as u8;
                }
            }
            out[o + 3] = (a.clamp(0.0, 1.0) * 255.0).round() as u8;
        }
    }
    out
}
