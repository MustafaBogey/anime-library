//! Small controls in the Violet Eclipse language: pill buttons, glass chips, progress light,
//! kickers, section heads, switches, segmented choices and steppers.

use crate::app::App;
use crate::theme as th;
use rune::tok::motion;
use rune::{Color, Cursor, El, Spring, Transition, Tx, col, el, row, text};
use std::f32::consts::{FRAC_PI_2, PI};

/// Light as feedback: a violet-to-lavender bar that glows.
pub fn progress(frac: f32, w: f32) -> El {
    progress_h(frac, w, 5.0)
}

pub fn progress_h(frac: f32, w: f32, h: f32) -> El {
    let frac = frac.clamp(0.0, 1.0);
    let mut bar = el().w(w).h(h).radius(h / 2.0).fill(Color::WHITE.alpha(0.12));
    if frac > 0.0 {
        bar = bar.child(el().w((w * frac).max(h)).h(h).radius(h / 2.0)
            .linear_gradient(FRAC_PI_2, [(0.0, th::violet()), (1.0, th::sakura())])
            .shadow(0.0, 12.0, th::violet().alpha(0.75)));
    }
    bar
}

/// A small caps line led by a glowing violet dot.
pub fn kicker(label: impl Into<String>) -> El {
    row().gap(10.0).items_center()
        .child(el().size(7.0, 7.0).radius(3.5).fill(th::violet_hi()).shadow(0.0, 10.0, th::violet_hi()))
        .child(text(label.into()).font(th::kicker()).color(th::violet_hi()))
}

pub fn section_head(title: &str, meta: String) -> El {
    row().w_full().items_end().justify_between()
        .child(head_title(title))
        .child(text(meta).font(th::ui(13.0, 400.0)).color(th::text_3()))
}

/// A section head whose count is a badge beside its title.
pub fn section_head_count(title: &str, key: &str, n: usize, reduced: bool) -> El {
    row().w_full().items_center().child(head_title(title).child(count_badge(key, n, reduced)))
}

fn head_title(title: &str) -> El {
    row().gap(12.0).items_center()
        .child(el().w(3.0).h(20.0).radius(1.5).linear_gradient(PI, [(0.0, th::sakura()), (1.0, th::violet())])
            .shadow(0.0, 10.0, th::violet().alpha(0.7)))
        .child(text(title.to_string()).font(th::ui(21.0, 600.0)).color(th::text()))
}

/// A count in a quiet violet pill, a companion to the title rather than a second voice. Its motion has a cause: it springs in when its section appears,
/// and when the number changes the old one rises out as the new one rises in.
pub fn count_badge(key: &str, n: usize, reduced: bool) -> El {
    let label = n.to_string();
    let face = th::ui(13.0, 600.0).features("'tnum' 1");
    let (w, _) = rune::text::measure(&label, &[], face.clone(), None);
    let (pop, roll) = if reduced {
        (Transition::opacity(), Transition::opacity())
    } else {
        (
            Transition::scale(0.4).combined(Transition::opacity()),
            Transition::asymmetric(
                Transition::offset(0.0, 16.0).combined(Transition::opacity()),
                Transition::offset(0.0, -16.0).combined(Transition::opacity()),
            ),
        )
    };
    el().key(key).w((w + 20.0).max(28.0)).h(26.0).radius(13.0)
        .linear_gradient(FRAC_PI_2, [(0.0, th::violet().alpha(0.16)), (1.0, th::violet_lit().alpha(0.16))])
        .border(1.0, th::violet_hi().alpha(0.32)).shadow(0.0, 10.0, th::violet().alpha(0.18))
        .transition(pop).enter_delay(0.2).motion(Spring::new(0.55, 0.4))
        .child(el().absolute(0.0, 0.0).w_full().h_full().clip_rounded(13.0)
            .child(el().key(format!("{key}-{n}")).absolute(0.0, 0.0).w_full().h_full().center()
                .transition(roll).motion(Spring::new(0.6, 0.3))
                .child(text(label).font(face).color(th::lavender()))))
}

/// The primary action: a violet pill with a play glyph.
pub fn primary_button(key: &str, label: impl Into<String>, glyph: Option<&str>) -> El {
    let mut b = row().key(key).h(46.0).px(26.0).gap(10.0).items_center().radius(23.0)
        .linear_gradient(FRAC_PI_2, [(0.0, th::violet()), (1.0, th::violet_lit())])
        .shadow(0.0, 26.0, th::violet().alpha(0.55))
        .hover(Color::WHITE.alpha(0.08)).press(Color::BLACK.alpha(0.08))
        .press_scale(0.96).motion(motion::SNAPPY).cursor(Cursor::Pointer)
        .focusable(true).role("button");
    if let Some(g) = glyph {
        b = b.child(text(g.to_string()).font(th::ui(12.0, 600.0)).color(Color::WHITE));
    }
    let label = label.into();
    th::ring(b.label(label.clone()).child(text(label).font(th::ui(14.0, 600.0)).color(Color::WHITE)), 3.0)
}

/// A secondary glass pill.
pub fn glass_button(key: &str, label: impl Into<String>) -> El {
    glass_button_h(key, label, 46.0)
}

pub fn glass_button_h(key: &str, label: impl Into<String>, h: f32) -> El {
    let label = label.into();
    let b = row().key(key).h(h).px(if h > 40.0 { 24.0 } else { 16.0 }).gap(8.0).items_center().radius(h / 2.0)
        .fill(Color::WHITE.alpha(0.07)).border(1.0, Color::WHITE.alpha(0.14)).backdrop_blur(14.0)
        .hover(Color::WHITE.alpha(0.07)).press(Color::BLACK.alpha(0.1))
        .press_scale(0.96).motion(motion::SNAPPY).cursor(Cursor::Pointer)
        .focusable(true).role("button").label(label.clone())
        .child(text(label).font(th::ui(if h > 40.0 { 14.0 } else { 13.0 }, 600.0)).color(th::text()));
    th::ring(b, 3.0)
}

/// A toggling glass chip; violet when on.
pub fn chip(key: &str, label: impl Into<String>, on: bool) -> El {
    let label = label.into();
    let b = row().key(key).h(38.0).px(16.0).gap(8.0).items_center().radius(19.0)
        .fill(if on { th::violet().alpha(0.22) } else { Color::WHITE.alpha(0.06) })
        .border(1.0, if on { th::violet_hi().alpha(0.5) } else { Color::WHITE.alpha(0.12) })
        .backdrop_blur(14.0)
        .hover(Color::WHITE.alpha(0.06)).press_scale(0.96).motion(motion::SNAPPY).cursor(Cursor::Pointer)
        .focusable(true).role("button").label(label.clone())
        .child(text(label).font(th::ui(13.0, 600.0)).color(if on { th::text() } else { th::text_2() }));
    th::ring(b, 3.0)
}

/// A round glass icon button.
pub fn icon_button(key: &str, glyph: &str, size: f32, label: &str) -> El {
    let b = el().key(key).size(size, size).radius(size / 2.0).center()
        .fill(th::bg().alpha(0.55)).border(1.0, Color::WHITE.alpha(0.16)).backdrop_blur(14.0)
        .hover(Color::WHITE.alpha(0.1)).press_scale(0.92).motion(motion::SNAPPY).cursor(Cursor::Pointer)
        .focusable(true).role("button").label(label.to_string()).help(label.to_string())
        .child(text(glyph.to_string()).font(th::ui(size * 0.42, 600.0)).color(th::text()));
    th::ring(b, 3.0)
}

/// An on/off switch; the knob springs across.
pub fn switch(key: &str, on: bool, label: &str) -> El {
    let knob = el().size(20.0, 20.0).radius(10.0).fill(if on { Color::WHITE } else { th::text_2() })
        .shadow(0.0, if on { 14.0 } else { 6.0 }, if on { th::violet().alpha(0.8) } else { Color::BLACK.alpha(0.4) })
        .offset(if on { 20.0 } else { 0.0 }, 0.0).motion(motion::SNAPPY);
    let track = row().key(key).w(46.0).h(26.0).padding(3.0).radius(13.0).items_center()
        .fill(if on { th::violet() } else { Color::WHITE.alpha(0.1) })
        .border(1.0, if on { th::violet_hi().alpha(0.6) } else { Color::WHITE.alpha(0.14) })
        .motion(motion::SNAPPY).cursor(Cursor::Pointer)
        .focusable(true).role("switch").label(label.to_string())
        .child(knob);
    th::ring(track, 3.0)
}

/// One row of a settings card: a label and hint on the left, a control on the right.
pub fn setting_row(label: &str, hint: &str, control: El) -> El {
    row().w_full().gap(18.0).items_center().py(12.0)
        .child(col().grow(1.0).min_w(0.0).gap(4.0)
            .child(text(label.to_string()).font(th::ui(14.0, 600.0)).color(th::text()))
            .child(text(hint.to_string()).font(th::ui(12.5, 400.0)).color(th::text_3()).wrap()))
        .child(control)
}

/// A segmented choice whose violet pill flies between options (`matched`).
pub fn segmented<F>(name: &'static str, options: &[(&'static str, &'static str)], current: &str, pick: F) -> El
where
    F: Fn(&mut App, &'static str, &mut Tx) + Clone + 'static,
{
    let pill_id = format!("seg-pill-{name}");
    let mut seg = row().key(format!("seg-{name}")).gap(2.0).padding(3.0).radius(18.0)
        .fill(Color::WHITE.alpha(0.05)).border(1.0, th::line()).focus_group().role("radiogroup");
    for (id, label) in options.iter().copied() {
        let on = id == current;
        let pick = pick.clone();
        let mut opt = el().key(format!("seg-{name}-{id}")).h(32.0).px(14.0).center().radius(16.0)
            .cursor(Cursor::Pointer).focusable(true).role("radio").label(label).focus_selected(on)
            .hover(Color::WHITE.alpha(0.05))
            .on_press_tx(move |s: &mut App, tx: &mut Tx| pick(s, id, tx));
        if on {
            opt = opt.child(el().key(pill_id.as_str()).matched(pill_id.as_str()).absolute(0.0, 0.0).w_full().h_full().radius(16.0)
                .fill(th::violet().alpha(0.32)).border(1.0, th::violet_hi().alpha(0.45)).shadow(0.0, 14.0, th::violet().alpha(0.3)));
        }
        opt = opt.child(text(label).font(th::ui(12.5, 600.0)).color(if on { th::text() } else { th::text_2() }));
        seg = seg.child(th::ring(opt, 2.0));
    }
    seg
}

/// − value + : a glass stepper.
pub fn stepper<F>(key: &'static str, value: String, step: F) -> El
where
    F: Fn(&mut App, i64) + Clone + 'static,
{
    let (dn, up) = (step.clone(), step);
    let btn = |k: String, g: &'static str, f: Box<dyn Fn(&mut App)>| {
        th::ring(el().key(k).size(32.0, 32.0).radius(16.0).center().cursor(Cursor::Pointer)
            .fill(Color::WHITE.alpha(0.06)).hover(Color::WHITE.alpha(0.1)).press_scale(0.9).motion(motion::SNAPPY)
            .focusable(true).role("button").label(if g == "−" { "Decrease" } else { "Increase" })
            .on_press(move |s: &mut App| f(s))
            .child(text(g).font(th::ui(16.0, 600.0)).color(th::text())), 2.0)
    };
    row().key(key).gap(6.0).padding(3.0).items_center().radius(19.0).fill(Color::WHITE.alpha(0.04)).border(1.0, th::line())
        .child(btn(format!("{key}-dn"), "−", Box::new(move |s| dn(s, -1))))
        .child(el().w(64.0).center().child(text(value).font(th::ui(14.0, 600.0).features("'tnum' 1")).color(th::text())))
        .child(btn(format!("{key}-up"), "+", Box::new(move |s| up(s, 1))))
}

/// A glass card with a title, for settings and panels.
pub fn card(key: &str, title: &str, kicker_label: &str) -> El {
    th::glass(col().key(key).w_full().padding(26.0).gap(6.0).radius(24.0), 0.55)
        .shadow(20.0, 60.0, Color::BLACK.alpha(0.35))
        .child(kicker(kicker_label))
        .child(text(title.to_string()).font(th::ui(21.0, 600.0)).color(th::text()))
        .child(el().h(8.0))
}

pub fn divider() -> El {
    el().w_full().h(1.0).fill(th::line())
}
