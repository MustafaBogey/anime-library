//! Violet Eclipse: AnimeRune's design tokens, carried over from the intro film.
//! Midnight black, luminous violet, indigo undertones, lavender highlights.

use rune::tok::TextStyle;
use rune::{Color, Family};

fn hex(s: &str) -> Color {
    rune::color::hex(s).unwrap_or(Color::BLACK)
}

pub fn bg() -> Color { hex("#07060D") }
pub fn surface() -> Color { hex("#110F1F") }
pub fn surface_hi() -> Color { hex("#1A1630") }
pub fn line() -> Color { hex("#C8BCF0").alpha(0.10) }
pub fn text() -> Color { hex("#F4F0FF") }
pub fn text_2() -> Color { hex("#B6ADD6") }
pub fn text_3() -> Color { hex("#7C739E") }
pub fn violet() -> Color { hex("#8B5CF6") }
pub fn violet_hi() -> Color { hex("#B8A4FF") }
pub fn lavender() -> Color { hex("#E2DAFB") }
pub fn indigo() -> Color { hex("#2A1F66") }
/// Errors and missing files: a warm rose that still sits inside the violet night.
pub fn rose() -> Color { hex("#FF7AB8") }
/// The sakura accent, from the Anime Library logo: pink only at the bright ends of things (where
/// a progress bar's light has reached, a comet's head, the bead, a heart). Never a surface.
pub fn sakura() -> Color { hex("#FF85DD") }
/// The orchid end of a primary button's gradient: violet warming toward sakura.
pub fn violet_lit() -> Color { hex("#D45AF7") }
/// A favorite.
pub fn heart() -> Color { sakura() }

/// Glass: a surface tint over a backdrop blur with a hairline border.
pub fn glass(e: rune::El, alpha: f32) -> rune::El {
    e.fill(surface().alpha(alpha)).border(1.0, line()).backdrop_blur(18.0)
}
/// Tooltips (a cut-short title's whole text on hover): a dark violet card with a lavender
/// hairline and a soft glow, fading up from just under full size.
pub fn help_look() -> rune::HelpLook {
    rune::HelpLook::system(true)
        .fill(surface_hi().alpha(0.97))
        .ink(text())
        .ring(1.0, violet_hi().alpha(0.30))
        .radius(9.0)
        .padding(11.0, 7.0)
        .font(ui(13.0, 500.0).lh(18.0))
        .max_width(Some(440.0))
        .gap(8.0)
        .margin(10.0)
        .delay(0.45)
        .skip_delay(0.35)
        .fade(0.14, 0.10, 0.96)
        .shadows([
            rune::Shadow { y: 10.0, blur: 28.0, color: Color::BLACK.alpha(0.55), ..Default::default() },
            rune::Shadow { blur: 22.0, color: violet().alpha(0.20), ..Default::default() },
        ])
}
/// The keyboard focus ring every control shares.
pub fn ring(e: rune::El, radius_offset: f32) -> rune::El {
    e.focus_ring(2.0, radius_offset, violet_hi())
}

pub const DISPLAY: &str = "Zen Dots";
pub const KANA: &str = "Zen Kaku Gothic New";

/// The wordmark and big display moments.
pub fn display(size: f32) -> TextStyle {
    TextStyle::new(size, 400.0).family(Family::Named(DISPLAY))
}
pub fn ui(size: f32, weight: f32) -> TextStyle {
    TextStyle::new(size, weight)
}
/// Small, widely tracked caps: section kickers.
/// Japanese and CJK display text.
#[allow(dead_code)]
pub fn kana(size: f32) -> TextStyle {
    TextStyle::new(size, 700.0).family(Family::Named(KANA))
}
pub fn kicker() -> TextStyle {
    TextStyle::new(11.5, 600.0).tracking(2.4)
}

pub static FONTS: &[&[u8]] = &[
    include_bytes!("../assets/fonts/Montserrat-Regular.ttf"),
    include_bytes!("../assets/fonts/Montserrat-SemiBold.ttf"),
    include_bytes!("../assets/fonts/ZenDots-Regular.ttf"),
    include_bytes!("../assets/fonts/ZenKakuGothicNew-Bold.ttf"),
];
pub const FAMILIES: (&str, &str) = ("Montserrat, Zen Kaku Gothic New", "ui-monospace");
