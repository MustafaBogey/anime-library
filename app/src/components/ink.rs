//! Ink: display type in the Anime Library logo's light, one continuous sweep from sakura through
//! orchid and purple into violet, the way the intro inks its wordmark. The wordmark and the big
//! screen titles use it; nothing else does.

use crate::theme as th;
use rune::{Color, El, Span, TextStyle, el, rich};

/// The logo's light: offsets along the text's width ("Anime" of "Anime Library" ends near 0.42).
pub const INK: [(f32, &str); 4] = [(0.0, "#FF8ADF"), (0.40, "#E97AF5"), (0.53, "#C46CFF"), (1.0, "#8B55F8")];

fn hex(h: &str) -> Color {
    rune::color::hex(h).unwrap_or(Color::WHITE)
}

fn spans(s: &str, italic: bool) -> Vec<Span> {
    if italic { vec![Span::new(0, s.len()).italic()] } else { Vec::new() }
}

/// `s` in the logo's light. Rune text has one colour, so the text draws in the last stop's colour
/// and each earlier stop lays a copy over it, clipped to end at the next stop and faded linearly
/// across the span between them (source-over of a linear alpha ramp is the linear blend, stop to
/// stop). `italic` leans it (the face's oblique). `glow` sets a soft violet light beneath it.
pub fn ink(s: &str, face: TextStyle, italic: bool, glow: bool) -> El {
    let sp = spans(s, italic);
    let (w, h) = rune::text::measure(s, &sp, face.clone(), None);
    let word = |c: Color| rich(s.to_string(), sp.clone()).font(face.clone()).color(c).absolute(0.0, 0.0);
    // an oblique leans past the advance at the top right; the box leaves it room
    let lean = if italic { face.size * 0.3 } else { 0.0 };
    let mut e = el().size(w + lean, h);
    if glow {
        e = e.child(el().absolute(0.0, 0.0).size(w + lean, h).blur(face.size * 0.32).opacity(0.75).inert()
            .child(word(th::violet())));
    }
    let last = INK.len() - 1;
    e = e.child(word(hex(INK[last].1)));
    for i in (0..last).rev() {
        let (x0, x1) = (INK[i].0 * w, INK[i + 1].0 * w);
        e = e.child(el().absolute(0.0, 0.0).size(x1, h).clip_fade_linear(0.0, 0.0, x1 - x0, 0.0)
            .child(word(hex(INK[i].1))));
    }
    e
}

/// A screen's title: the display face in capitals, leaning, in the logo's light, over its glow.
pub fn title(s: &str, size: f32) -> El {
    ink(&s.to_uppercase(), th::display(size).tracking(size * 0.04), true, true)
}
