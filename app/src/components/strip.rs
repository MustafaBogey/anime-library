//! Strip: one row that scrolls sideways every way a hand expects. A trackpad or tilt wheel moves
//! it natively; a plain mouse wheel passes through to the page (`page_scroller`), so scrolling
//! down never gets caught on a row; a click-and-drag throws it with a fling (`on_drag`). Add `on_drag` to every pressable item in it too, so a drag never
//! presses one. Small glass arrows page it, each shown only on a side that has more.
//!
//! The season tabs, Home's Continue Watching row and the open dock all use it.

use crate::app::App;
use crate::theme as th;
use rune::tok::motion;
use rune::{Color, Cursor, Drag, El, Icon, Phase, ScrollPos, Spring, Tx, col, el, icon, row};
use std::cell::Cell;
use std::rc::Rc;
use std::time::{Duration, Instant};

pub static I_CHEV_L: Icon = Icon { name: "ar-chev-l", view: 24.0, body: r#"<path d="m14.5 6-6 6 6 6" fill="none" stroke="currentColor" stroke-width="2.2" stroke-linecap="round" stroke-linejoin="round"/>"# };
pub static I_CHEV_R: Icon = Icon { name: "ar-chev-r", view: 24.0, body: r#"<path d="m9.5 6 6 6-6 6" fill="none" stroke="currentColor" stroke-width="2.2" stroke-linecap="round" stroke-linejoin="round"/>"# };

/// One strip's scroll, followed live as it scrolls.
#[derive(Default)]
pub struct Strip {
    /// Offset, max and viewport width.
    pub pos: Rc<Cell<[f32; 3]>>,
    /// It overflows to the left / to the right (its arrows show). `poll` updates these.
    pub edges: (bool, bool),
    drag: Option<Fling>,
}

/// A drag in progress: where it started and the recent travel, for the fling.
struct Fling {
    start: f32,
    samples: Vec<(Instant, f32)>,
}

impl Strip {
    /// Recompute the edges from the live scroll. Returns true when an arrow should show or hide.
    pub fn edges_changed(&mut self) -> bool {
        let [off, max, _] = self.pos.get();
        let e = (max > 1.0 && off > 1.0, max > 1.0 && off < max - 1.0);
        e != std::mem::replace(&mut self.edges, e)
    }
}

/// Which strip in the app state a handler works on.
pub type Pick = fn(&mut App) -> &mut Strip;

/// Click-and-drag with a fling. A press that travels past the click slop is a drag.
fn drag(st: &mut Strip, key: &'static str, g: &mut Drag, tx: &mut Tx) {
    let [off, max, _] = st.pos.get();
    let now = Instant::now();
    match g.phase {
        Phase::Down => {
            st.drag = Some(Fling { start: off, samples: vec![(now, 0.0)] });
        }
        Phase::Move => {
            if let Some(d) = &mut st.drag {
                d.samples.push((now, g.dx));
                d.samples.retain(|(t, _)| now.duration_since(*t) < Duration::from_millis(120));
                // a few points of slop first, so a click doesn't nudge the strip
                if g.dx.abs() > 4.0 || d.start != off {
                    tx.scroll_to_instant(key, (d.start - g.dx).clamp(0.0, max), 0.0);
                }
            }
        }
        Phase::Up => {
            if let Some(d) = st.drag.take()
                && !g.cancelled()
                && let (Some(a), Some(b)) = (d.samples.first(), d.samples.last())
            {
                let dt = b.0.duration_since(a.0).as_secs_f32();
                let fresh = now.duration_since(b.0) < Duration::from_millis(60);
                if dt > 0.012 && fresh {
                    let v = (b.1 - a.1) / dt;
                    if v.abs() > 260.0 {
                        // glide on to where the throw would coast, easing out
                        let x = (d.start - g.dx - v * 0.3).clamp(0.0, max);
                        tx.scroll_to_with(key, x, 0.0, Spring::new(0.8, 0.0));
                    }
                }
            }
        }
    }
    tx.live_only();
}

/// The drag handler for the strip's content and for every pressable item in it.
pub fn on_drag(pick: Pick, key: &'static str) -> impl Fn(&mut App, &mut Drag, &mut Tx) + 'static {
    move |s: &mut App, g: &mut Drag, tx: &mut Tx| drag(pick(s), key, g, tx)
}

/// A strip inside a page that scrolls down: a plain mouse wheel passes through to the page (it
/// never gets caught on the row); the arrows, a drag and a trackpad's sideways swipe move it.
pub fn page_scroller(st: &Strip, key: &'static str, fade: f32) -> El {
    let pos = st.pos.clone();
    col().key(key).scroll_x().scroll_edge_fade(fade)
        .on_scroll_offset(move |p: ScrollPos| pos.set([p.offset[0], p.max[0], p.viewport[0]]))
}

/// How the arrows sit over the strip.
pub struct Arrows {
    /// The button's diameter.
    pub size: f32,
    /// Its top edge, from the strip's top.
    pub top: f32,
    /// Its distance from the strip's left and right edges.
    pub inset: f32,
    /// What a screen reader hears: (left, right).
    pub labels: (&'static str, &'static str),
}

/// An arrow press pages three quarters of the strip's width that way.
fn page(st: &Strip, key: &'static str, tx: &mut Tx, dir: f32) {
    let [off, max, vw] = st.pos.get();
    let x = (off + dir * (vw * 0.75).max(120.0)).clamp(0.0, max);
    tx.scroll_to_with(key, x, 0.0, Spring::new(0.45, 0.0));
}

/// A small glass arrow at one end of the strip, shown only when there is more that way.
fn arrow(pick: Pick, key: &'static str, left: bool, on: bool, a: &Arrows) -> El {
    let d = a.size;
    let b = el().key(format!("{key}-{}", if left { "prev" } else { "next" })).size(d, d).radius(d / 2.0).center()
        .cursor(Cursor::Pointer)
        .fill(th::surface_hi().alpha(0.92)).border(1.0, th::violet_hi().alpha(0.30))
        .shadow(0.0, 16.0, Color::BLACK.alpha(0.55))
        .hover(th::violet().alpha(0.22)).press_scale(0.88)
        .opacity(if on { 1.0 } else { 0.0 }).scale(if on { 1.0 } else { 0.82 }).motion(motion::SNAPPY)
        .role("button").label(if left { a.labels.0 } else { a.labels.1 })
        .on_press_tx(move |s: &mut App, tx: &mut Tx| page(pick(s), key, tx, if left { -1.0 } else { 1.0 }))
        .child(icon(if left { &I_CHEV_L } else { &I_CHEV_R }, d * 0.53).color(th::text()));
    if on { b } else { b.inert() }
}

/// A veil over one end, where more waits: the page's dark, so the arrow reads over the content.
fn veil(left_side: bool, on: bool, w: f32) -> El {
    let (a, b) = if left_side { (th::bg().alpha(0.96), Color::TRANSPARENT) } else { (Color::TRANSPARENT, th::bg().alpha(0.96)) };
    let e = el().w(w).h_full().inert()
        .linear_gradient(std::f32::consts::FRAC_PI_2, [(0.0, a), (0.5, th::bg().alpha(0.62)), (1.0, b)])
        .opacity(if on { 1.0 } else { 0.0 }).motion(motion::SNAPPY);
    if left_side { e.absolute(0.0, 0.0) } else { e.pin(None, Some(0.0), Some(0.0), Some(0.0)) }
}

/// The scroller with its arrows (and, when `veils` gives a width, the end veils). Size the frame
/// the way the scroller should be sized.
pub fn frame(st: &Strip, pick: Pick, key: &'static str, scroller: El, a: Arrows, veils: Option<f32>) -> El {
    let (l, r) = st.edges;
    let mut f = row().key(format!("{key}-wrap")).items_center().child(scroller);
    if let Some(w) = veils {
        f = f.child(veil(true, l, w)).child(veil(false, r, w));
    }
    f.child(el().absolute(a.inset, a.top).child(arrow(pick, key, true, l, &a)))
        .child(el().pin(None, Some(a.top), Some(a.inset), None).child(arrow(pick, key, false, r, &a)))
}
