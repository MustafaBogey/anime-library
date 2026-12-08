//! The topbar: wordmark, the glass nav with its flying pill, and the live search field.

use super::eclipse::eclipse_mark;
use crate::app::{self, App, Screen};
use crate::theme as th;
use rune::tok::motion;
use rune::{Color, Cursor, El, Key, Transition, Tx, el, row, text, text_input};

fn wordmark() -> El {
    let w = row().key("wordmark").gap(14.0).items_center().cursor(Cursor::Pointer).focusable(true).role("link").label("Anime Library home")
        .press_scale(0.97).motion(motion::SNAPPY)
        .on_press_tx(|s: &mut App, tx: &mut Tx| app::go(s, Screen::Home, tx))
        .child(eclipse_mark(30.0))
        .child(super::ink::ink("Anime Library", th::display(19.0), false, false));
    th::ring(w, 6.0)
}

fn nav_tab(s: &App, to: Screen, label: &'static str) -> El {
    // Details keeps the tab it came from lit, so you know where Back goes
    let here = match s.screen {
        Screen::Details(_) => s.back,
        other => other,
    };
    let on = here == to;
    let mut tab = el().key(format!("nav-{label}")).px(18.0).h(38.0).center().radius(19.0)
        .cursor(Cursor::Pointer).focusable(true).role("tab").label(label).focus_selected(on)
        .hover(Color::WHITE.alpha(0.05))
        .on_press_tx(move |s: &mut App, tx: &mut Tx| app::go(s, to, tx));
    if on {
        // the pill flies between tabs: one matched element, wherever the active tab is
        let mut pill = el().key("nav-pill").matched("nav-pill").absolute(0.0, 0.0).w_full().h_full().radius(19.0)
            .fill(th::violet().alpha(0.22)).border(1.0, th::violet_hi().alpha(0.38)).shadow(0.0, 18.0, th::violet().alpha(0.28));
        // while a poster lights the page, the pill takes its colour, crossfading in and out
        for lit in &s.glance.lit {
            let Some(l) = s.glance.palettes.get(&lit.spot.title) else { continue };
            pill = pill.child(el().key(format!("nav-tint-{}-{:?}", lit.spot.title, lit.spot.shelf)).absolute(0.0, 0.0).w_full().h_full().inert()
                .child(el().absolute(0.0, 0.0).w_full().h_full().radius(19.0)
                    .fill(l.main.alpha(0.26)).border(1.0, l.main.alpha(0.55)).shadow(0.0, 18.0, l.main.alpha(0.32))
                    .live_opacity(lit.fade.smooth_with(super::ambient::LIT_FADE))));
        }
        tab = tab.child(pill);
    }
    th::ring(tab.child(text(label).font(th::ui(13.5, 600.0)).color(if on { th::text() } else { th::text_2() })), 2.0)
}

/// A magnifier drawn from two shapes, so it matches the type's weight.
fn magnifier(c: Color) -> El {
    el().size(16.0, 16.0)
        .child(el().absolute(0.0, 0.0).size(12.0, 12.0).radius(6.0).border(1.8, c))
        .child(el().absolute(10.0, 10.5).size(6.0, 1.8).radius(0.9).fill(c).rotate(0.785))
}

fn search_field(s: &App) -> El {
    let focused = s.search.focused;
    let has = !s.search.text.is_empty();
    let field = text_input(&s.search, th::ui(13.5, 400.0)).key("search-field").single_line()
        .placeholder("Search your library", th::text_3())
        .caret(th::violet_hi(), th::violet().alpha(0.38))
        .label("Search your library")
        .on_edit(|s: &mut App| &mut s.search)
        // typing re-runs the view; this lets the results reflow on springs instead of jumping
        .animate_edit_layout()
        .on_input_key(|s: &mut App, e, tx| {
            if e.key == Key::Escape {
                tx.blur();
                if s.search.text.is_empty() {
                    // nothing to clear: let Esc mean "back"
                    return false;
                }
                s.search.clear();
                return true;
            }
            false
        })
        .grow(1.0).min_w(0.0);
    let mut bx = row().key("search-box").w(320.0).h(42.0).pl(16.0).pr(8.0).gap(10.0).items_center().radius(21.0)
        .fill(th::surface().alpha(if focused { 0.75 } else { 0.5 }))
        .border(1.0, if focused { th::violet_hi().alpha(0.55) } else { th::line() })
        .shadow(0.0, if focused { 26.0 } else { 0.0 }, th::violet().alpha(if focused { 0.35 } else { 0.0 }))
        .backdrop_blur(16.0).motion(motion::SNAPPY).cursor(Cursor::Text)
        .on_press_tx(|_: &mut App, tx: &mut Tx| tx.focus("search-field", false))
        .child(magnifier(if focused { th::violet_hi() } else { th::text_3() }))
        .child(field);
    if has {
        bx = bx.child(el().key("search-clear").size(26.0, 26.0).radius(13.0).center().cursor(Cursor::Pointer)
            .fill(Color::WHITE.alpha(0.08)).hover(Color::WHITE.alpha(0.12)).press_scale(0.9)
            .role("button").label("Clear search").transition(Transition::scale(0.6))
            .on_press(|s: &mut App| s.search.clear())
            .child(text("✕").font(th::ui(11.0, 600.0)).color(th::text_2())));
    } else {
        bx = bx.child(el().key("search-hint").h(22.0).px(7.0).center().radius(6.0).border(1.0, th::line()).transition(Transition::opacity())
            .child(text("/").font(th::ui(11.5, 600.0)).color(th::text_3())));
    }
    bx
}

/// The topbar is the window's title bar too (`App::titlebar`): pressing its bare parts moves the
/// window, a double press maximizes it, and the window's own controls sit over it, kept clear of
/// the wordmark and the search field: Windows' minimize, maximize and close at the top-right
/// (`insets.trailing`), macOS's traffic lights at the top-left (`insets.leading`).
pub fn topbar(s: &App, insets: rune::ChromeInsets) -> El {
    let pad = |inset: f32| if inset > 0.0 { (inset + 18.0).max(44.0) } else { 44.0 };
    let (left_pad, right_pad) = (pad(insets.leading), pad(insets.trailing));
    // the wordmark's side and the search's side reach equally far in from the window's edges,
    // so the nav stays centred on the window; a narrow window gives that spare width up first
    let left = (320.0 + right_pad - left_pad).max(240.0);
    row().key("topbar").w_full().h(76.0).pl(left_pad).pr(right_pad).items_center().justify_between().window_drag()
        .child(row().w(left).shrink().min_w(left.min(320.0)).child(wordmark()))
        .child(th::glass(row().key("nav").gap(6.0).padding(4.0).radius(23.0).focus_group().role("tablist").no_window_drag(), 0.45)
            .child(nav_tab(s, Screen::Home, "Home"))
            .child(nav_tab(s, Screen::Watched, "Watched"))
            .child(nav_tab(s, Screen::Favorites, "Favorites"))
            .child(nav_tab(s, Screen::Missing, "Missing"))
            .child(nav_tab(s, Screen::Settings, "Settings")))
        .child(search_field(s))
}
