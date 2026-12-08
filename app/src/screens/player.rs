//! The player: mpv's video, full window, under the frosted violet control bar. The bar and the
//! cursor hide after 2 s without real pointer movement and spring back on the next move. While
//! a file loads, the episode's picture (flown in from the row or card that was pressed, by
//! `matched("ep-still-<id>")`) holds the frame until the first real frame is in, then dissolves
//! into the video; the eclipse ring turns over it only when that takes a while. Each file opens
//! with the title card, underlined by the comet, on a soft pool of shadow; when its time is up it
//! shrinks and glides into the compact header (series, episode and title beside Back), which
//! stays up a moment and then hides with the rest of the chrome. Near the end the up-next card
//! counts down on a ring; the last episode ends on a quiet eclipse.
//!
//! When the chrome hides, the frosted bar sinks below the bottom edge (an ease-in, its glass and
//! controls fading in the last third, the controls blurring as they leave) while the header
//! lifts away in step, like a curtain clearing the frame; both spring back on the next move. The
//! bar's glass and its controls are siblings, each with its own fade, so the glass keeps blurring
//! the video while it fades (a fading group would draw it over nothing). See
//! `playback::ChromeMotion`.

use crate::app::{self, App, Screen};
use crate::components::eclipse::eclipse_mark;
use crate::components::widgets::kicker;
use crate::data::PlayEntry;
use crate::playback::{self, CARD_X, End, LOADING_GRACE};
use rune::{Anim, Curve, Easing};
use crate::theme as th;
use anime_mpv::TrackKind;
use rune::tok::motion;
use rune::{Align, AnimExt, Color, Cursor, El, Icon, LineCap, Phase, Shape, Side, SurfaceFit, Transition, Tx, WheelEvent, col, el, icon, row, text};
use std::f32::consts::{FRAC_PI_2, PI, TAU};

const MARGIN: f32 = 28.0;
const BAR_PAD: f32 = 22.0;

// -------------------------------------------------------------------------------------- icons --

macro_rules! stroke_icon {
    ($name:ident, $id:literal, $body:literal) => {
        static $name: Icon = Icon {
            name: $id,
            view: 24.0,
            body: concat!(r#"<g fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round">"#, $body, "</g>"),
        };
    };
}

static I_PLAY: Icon = Icon { name: "ar-play", view: 24.0, body: r#"<path d="M7.2 4.9v14.2a1 1 0 0 0 1.52.85l11.4-7.1a1 1 0 0 0 0-1.7L8.72 4.05A1 1 0 0 0 7.2 4.9Z" fill="currentColor"/>"# };
static I_PAUSE: Icon = Icon { name: "ar-pause", view: 24.0, body: r#"<rect x="6.2" y="4.6" width="4.2" height="14.8" rx="1.3" fill="currentColor"/><rect x="13.6" y="4.6" width="4.2" height="14.8" rx="1.3" fill="currentColor"/>"# };
static I_PREV: Icon = Icon { name: "ar-prev", view: 24.0, body: r#"<path d="M19 5.6v12.8a1 1 0 0 1-1.56.83L8.6 13.1a1.3 1.3 0 0 1 0-2.2l8.84-6.13A1 1 0 0 1 19 5.6Z" fill="currentColor"/><rect x="4.6" y="4.8" width="2.4" height="14.4" rx="1.2" fill="currentColor"/>"# };
// a round arrow back (forward), open at the top, the "10" drawn over its middle (`skip_btn`)
stroke_icon!(I_BACK10, "ar-back10", r#"<path d="M12 5.2a7.6 7.6 0 1 1-7.6 7.6"/><path d="M14.7 2.6 12 5.2l2.7 2.7"/>"#);
stroke_icon!(I_FWD10, "ar-fwd10", r#"<path d="M12 5.2a7.6 7.6 0 1 0 7.6 7.6"/><path d="M9.3 2.6 12 5.2 9.3 7.9"/>"#);
stroke_icon!(I_CHEV_R, "ar-chev-r", r#"<path d="m9 6 6 6-6 6"/>"#);
stroke_icon!(I_CHEV_L, "ar-chev-l", r#"<path d="m15 6-6 6 6 6"/>"#);
static I_NEXT: Icon = Icon { name: "ar-next", view: 24.0, body: r#"<path d="M5 5.6v12.8a1 1 0 0 0 1.56.83l8.84-6.13a1.3 1.3 0 0 0 0-2.2L6.56 4.77A1 1 0 0 0 5 5.6Z" fill="currentColor"/><rect x="17" y="4.8" width="2.4" height="14.4" rx="1.2" fill="currentColor"/>"# };
stroke_icon!(I_VOL, "ar-vol", r#"<path d="M11 5 6 9H2v6h4l5 4V5Z" fill="currentColor"/><path d="M15.5 8.5a5 5 0 0 1 0 7"/><path d="M18.6 5.4a9.2 9.2 0 0 1 0 13.2"/>"#);
stroke_icon!(I_MUTE, "ar-mute", r#"<path d="M11 5 6 9H2v6h4l5 4V5Z" fill="currentColor"/><path d="m22 9-6 6"/><path d="m16 9 6 6"/>"#);
stroke_icon!(I_AUDIO, "ar-audio", r#"<path d="m5 8 6 6"/><path d="m4 14 6-6 2-3"/><path d="M2 5h12"/><path d="M7 2h1"/><path d="m22 22-5-10-5 10"/><path d="M14 18h6"/>"#);
stroke_icon!(I_CC, "ar-cc", r#"<rect x="3" y="5" width="18" height="14" rx="2.5"/><path d="M7 15h4"/><path d="M15 15h2"/><path d="M7 11h2"/><path d="M13 11h4"/>"#);
stroke_icon!(I_FS, "ar-fs", r#"<path d="M8 3H5a2 2 0 0 0-2 2v3"/><path d="M21 8V5a2 2 0 0 0-2-2h-3"/><path d="M3 16v3a2 2 0 0 0 2 2h3"/><path d="M16 21h3a2 2 0 0 0 2-2v-3"/>"#);
stroke_icon!(I_FS_EXIT, "ar-fs-exit", r#"<path d="M8 3v3a2 2 0 0 1-2 2H3"/><path d="M21 8h-3a2 2 0 0 1-2-2V3"/><path d="M3 16h3a2 2 0 0 1 2 2v3"/><path d="M16 21v-3a2 2 0 0 1 2-2h3"/>"#);
stroke_icon!(I_BACK, "ar-back", r#"<path d="M19 12H5"/><path d="m12 19-7-7 7-7"/>"#);

// ---------------------------------------------------------------------------------- helpers --

/// "1:05" or "1:02:05".
pub fn clock(sec: f64) -> String {
    let t = sec.max(0.0) as u64;
    let (h, m, s) = (t / 3600, t / 60 % 60, t % 60);
    if h > 0 { format!("{h}:{m:02}:{s:02}") } else { format!("{m}:{s:02}") }
}

/// "S1 · E3", "SP 2" or "E12" for a playlist entry.
fn entry_label(e: &PlayEntry) -> String {
    let n = app::num(e.number);
    match e.season {
        0 => format!("SP {n}"),
        s if s > 0 => format!("S{s} · E{n}"),
        _ => format!("E{n}"),
    }
}

/// The episode's own title, when the file name carries one.
fn entry_title(e: &PlayEntry) -> Option<String> {
    e.titled.then(|| e.title.clone())
}

/// The card's glide into the header: slow enough to follow, no bounce.
const DOCK_GLIDE: rune::Spring = rune::Spring::new(0.6, 0.0);

pub fn top_visible(s: &App) -> bool {
    s.play.shown || s.play.header_until.is_some()
}

fn back_label(s: &App) -> String {
    match s.play.from {
        Screen::Details(_) => s.play.load.as_ref().map(|l| l.title_name.clone()).unwrap_or_else(|| "series".into()),
        Screen::Watched => "Watched".into(),
        Screen::Favorites => "Favorites".into(),
        Screen::Missing => "Missing".into(),
        Screen::Settings => "Settings".into(),
        _ => "Library".into(),
    }
}

/// Points of an arc around (`c`, `c`) from angle `a0` sweeping `sweep` radians clockwise.
fn arc(c: f32, r: f32, a0: f32, sweep: f32) -> Vec<[f32; 2]> {
    let n = ((sweep.abs() / TAU * 120.0).ceil() as usize).max(2);
    (0..=n).map(|i| {
        let a = a0 + sweep * i as f32 / n as f32;
        [c + r * a.cos(), c + r * a.sin()]
    }).collect()
}

/// A round glass control in the bar.
fn btn(key: &str, ic: &'static Icon, size: f32, enabled: bool, label: &str, f: impl Fn(&mut App, &mut Tx) + 'static) -> El {
    let color = if enabled { th::text() } else { th::text_3().alpha(0.55) };
    let mut b = el().key(key).size(42.0, 42.0).radius(21.0).center().role("button").label(label.to_string())
        .child(icon(ic, size).color(color));
    if enabled {
        b = b.cursor(Cursor::Pointer).hover(Color::WHITE.alpha(0.09)).press_scale(0.88).motion(motion::SNAPPY).help(label.to_string())
            .on_press_tx(move |s: &mut App, tx: &mut Tx| {
                f(s, tx);
                if !tx.by_keys() {
                    tx.blur();
                }
            });
    }
    b
}

/// A ±10 s button: the round arrow with its "10" in the middle.
fn skip_btn(key: &str, ms: i64, enabled: bool) -> El {
    let (ic, label) = if ms < 0 { (&I_BACK10, "Back 10 seconds (J)") } else { (&I_FWD10, "Forward 10 seconds (L)") };
    let color = if enabled { th::text() } else { th::text_3().alpha(0.55) };
    // the arrow's circle sits a little below the icon's middle: the number follows it
    btn(key, ic, 26.0, enabled, label, move |s, _| playback::seek_rel(s, ms))
        .child(el().absolute(0.0, 1.6).w(42.0).h(42.0).center().inert()
            .child(text("10").font(th::ui(8.5, 700.0).features("'tnum' 1")).color(color)))
}

/// A run of skips (`playback::Burst`): a disc of the player's frosted glass, lit violet from
/// within, on that side of the video, the run's total in the middle, each press popping the
/// number in anew. The glass keeps it readable over bright frames.
fn burst(s: &App, w: f32, h: f32) -> Option<El> {
    let b = s.play.burst?;
    let back = b.ms < 0;
    let secs = b.ms.abs() / 1000;
    let d = 132.0;
    let x = if back { w * 0.16 - d / 2.0 } else { w * 0.84 - d / 2.0 };
    let chevs = row().gap(0.0).items_center().children((0..3).map(|i| {
        // the brightest chevron leads, the way the skip goes
        let k = if back { 2 - i } else { i };
        icon(if back { &I_CHEV_L } else { &I_CHEV_R }, 13.0).color(th::text().alpha([1.0, 0.6, 0.3][k]))
    }));
    Some(col().key(format!("pl-burst-{}", b.id)).absolute(x, h * 0.5 - d / 2.0 - 30.0).size(d, d).radius(d / 2.0).center().gap(3.0).inert()
        .fill(th::surface().alpha(0.46)).backdrop_blur(22.0).border(1.0, th::violet_hi().alpha(0.28))
        .shadow(0.0, 40.0, th::violet().alpha(0.45))
        .radial_gradient([0.5, 0.5], d / 2.0, [
            (0.0, th::violet_hi().alpha(0.26)),
            (0.7, th::violet().alpha(0.10)),
            (1.0, th::violet().alpha(0.0)),
        ])
        .transition(Transition::scale(0.8).combined(Transition::opacity())).motion(motion::SNAPPY)
        .child(chevs)
        .child(text(format!("{}{secs}", if back { "−" } else { "+" })).key(format!("pl-burst-n{}", b.ms))
            .font(th::ui(26.0, 700.0).features("'tnum' 1")).color(th::text())
            .transition(Transition::scale(0.82).combined(Transition::opacity())).motion(motion::SNAPPY))
        .child(text("SECONDS").font(th::ui(9.5, 600.0).tracking(2.2)).color(th::text_2())))
}

/// A chapter's name worth showing: not "Chapter 3" or a bare number.
fn chapter_name(t: &str) -> Option<String> {
    let t = t.trim();
    let rest = t.strip_prefix("Chapter").or_else(|| t.strip_prefix("chapter")).unwrap_or(t).trim();
    (!t.is_empty() && !rest.chars().all(|c| c.is_ascii_digit() || c == ' ' || c == '.')).then(|| t.to_string())
}

/// `a` to `b` at `t`, for the seek fill's gradient across its parts.
fn mix(a: Color, b: Color, t: f32) -> Color {
    let t = t.clamp(0.0, 1.0);
    Color { r: a.r + (b.r - a.r) * t, g: a.g + (b.g - a.g) * t, b: a.b + (b.b - a.b) * t, a: a.a + (b.a - a.a) * t }
}

/// The frosted violet glass the player's chrome is made of.
fn glass(e: El, alpha: f32) -> El {
    e.fill(th::surface().alpha(alpha)).backdrop_blur(24.0).border(1.0, th::violet_hi().alpha(0.22))
}

/// A violet progress ring with a glowing head, for the up-next countdown.
fn ring(size: f32, frac: f32) -> El {
    let c = size / 2.0;
    let r = c - 4.0;
    let a0 = -FRAC_PI_2;
    let mut shape = Shape::new().stroke_with(arc(c, r, 0.0, TAU), true, 3.0, LineCap::Round, Color::WHITE.alpha(0.18));
    if frac > 0.003 {
        shape = shape
            .stroke_with(arc(c, r, a0, TAU * frac), false, 8.0, LineCap::Round, th::violet().alpha(0.35))
            .stroke_with(arc(c, r, a0, TAU * frac), false, 3.0, LineCap::Round, th::sakura());
    }
    el().size(size, size).child(el().absolute(0.0, 0.0).size(size, size).shape(shape))
}

// ----------------------------------------------------------------------------------- pieces --

/// The episode's picture, in the video's frame, while the file loads. It carries the matched
/// id of the row or card that was pressed, so that picture flies into place.
fn still(s: &App, w: f32, h: f32) -> El {
    let p = &s.play;
    let ep = p.load.as_ref().map(|l| l.entry.episode_id).unwrap_or(p.start_ep);
    let (vw, vh) = p.snap.video_size.filter(|v| v.0 > 0 && v.1 > 0).map(|(a, b)| (a as f32, b as f32)).unwrap_or((16.0, 9.0));
    let k = (w / vw).min(h / vh);
    let (sw, sh) = (vw * k, vh * k);
    let showing = p.still_showing();
    let mut e = el().key(format!("pl-still-{ep}")).matched(format!("ep-still-{ep}")).absolute((w - sw) / 2.0, (h - sh) / 2.0).w(sw).h(sh)
        .fill(th::bg()).opacity(if showing { 1.0 } else { 0.0 }).motion(motion::SMOOTH)
        .clip_rounded(1.0)
        .transition(Transition::opacity()).inert();
    // while the picture flies in, the frame behind it stays dark (mpv may already be drawing);
    // the picture pushes in slowly, so a slow start reads as motion, not a frozen frame
    match app::episode_picture(s, ep) {
        Some(img) => {
            let pic = el().absolute(0.0, 0.0).w_full().h_full().pixels_fit(img.pixels(), SurfaceFit::Fill).origin(0.5, 0.5)
                .live_scale(p.push.smooth_with(Curve::tween(1.8, Easing::cubic(0.25, 0.1, 0.35, 1.0))));
            e = e.child(pic);
        }
        None => e = e.child(el().absolute(0.0, 0.0).w_full().h_full().radial_gradient([0.5, 0.45], [sw * 0.6, sh * 0.7], [
            (0.0, th::indigo().alpha(0.55)), (1.0, th::bg()),
        ])),
    }
    e
}

/// Black over the video's frame while the still flies in, dissolving with it: the first frames
/// mpv draws stay hidden until the still hands over.
fn still_cover(s: &App, w: f32, h: f32) -> El {
    let p = &s.play;
    let (vw, vh) = p.snap.video_size.filter(|v| v.0 > 0 && v.1 > 0).map(|(a, b)| (a as f32, b as f32)).unwrap_or((16.0, 9.0));
    let k = (w / vw).min(h / vh);
    let (sw, sh) = (vw * k, vh * k);
    el().key("pl-still-cover").absolute((w - sw) / 2.0, (h - sh) / 2.0).w(sw).h(sh).fill(Color::BLACK)
        .opacity(if p.still_showing() { 1.0 } else { 0.0 }).motion(motion::SMOOTH).inert()
}

/// The eclipse ring turning over the still, for starts slower than a blink.
fn loading(s: &App) -> Option<El> {
    let p = &s.play;
    if !p.waiting_for_picture() || p.loading_since.elapsed() < LOADING_GRACE {
        return None;
    }
    let t = p.loading_since.elapsed().as_secs_f32();
    let size = 112.0;
    let c = size / 2.0;
    let r = c - 9.0;
    let a0 = t * 4.4;
    let sweep = 1.3 + 0.5 * (t * 2.1).sin();
    let shape = Shape::new()
        .stroke_with(arc(c, r, 0.0, TAU), true, 5.0, LineCap::Round, Color::WHITE.alpha(0.08))
        .stroke_with(arc(c, r, a0, sweep), false, 13.0, LineCap::Round, th::violet().alpha(0.30))
        .stroke_with(arc(c, r, a0, sweep), false, 5.0, LineCap::Round, th::violet_hi())
        .stroke_with(arc(c, r, a0 + sweep * 0.55, sweep * 0.45), false, 2.0, LineCap::Round, th::lavender());
    let (hx, hy) = (c + r * (a0 + sweep).cos(), c + r * (a0 + sweep).sin());
    let disc = size - 40.0;
    let spinner = el().size(size, size)
        .child(el().absolute(0.0, 0.0).size(size, size).radius(c).shadow(0.0, size * 0.5, th::violet().alpha(0.45)))
        .child(el().absolute(20.0, 20.0).size(disc, disc).radius(disc / 2.0).fill(Color::BLACK).border(1.0, th::violet().alpha(0.35)))
        .child(el().absolute(0.0, 0.0).size(size, size).shape(shape))
        .child(el().absolute(hx - 5.0, hy - 5.0).size(10.0, 10.0).radius(5.0).fill(Color::WHITE).shadow(0.0, 16.0, Color::WHITE.alpha(0.9)));
    let what = p.load.as_ref().map(|l| format!("{}  ·  {}", l.title_name, entry_label(&l.entry))).unwrap_or_else(|| "Opening the episode".into());
    Some(col().key("pl-loading").absolute(0.0, 0.0).w_full().h_full().center().gap(22.0).inert()
        .fill(Color::BLACK.alpha(0.42))
        .transition(Transition::opacity()).motion(motion::SMOOTH)
        .child(spinner)
        .child(text(what).font(th::ui(14.0, 600.0)).color(th::text_2()).shadow(0.0, 18.0, Color::BLACK.alpha(0.9))))
}

/// How the chrome's live values move toward `shown`: a quick spring back, or the slow sink.
fn chrome_anims(shown: bool) -> (Anim, Anim, Anim) {
    if shown {
        (playback::REVEAL.into(), playback::reveal_fade(), playback::reveal_fade())
    } else {
        (playback::sink(), playback::sink_fade(), playback::sink_blur())
    }
}

fn top_chrome(s: &App) -> El {
    let p = &s.play;
    let shown = top_visible(s);
    let (travel, fade, _) = chrome_anims(shown);
    let c = &p.chrome;
    let back = row().key("pl-back").h(42.0).pl(12.0).pr(18.0).gap(10.0).items_center().radius(21.0)
        .cursor(Cursor::Pointer).hover(Color::WHITE.alpha(0.06)).press_scale(0.95).motion(motion::SNAPPY)
        .role("button").label("Back").help("Back (Esc)")
        .on_press_tx(|s: &mut App, tx: &mut Tx| playback::leave(s, tx))
        .child(icon(&I_BACK, 18.0).color(th::text()))
        .child(text(back_label(s)).font(th::ui(13.5, 600.0)).color(th::text()).truncate().max_w(320.0))
        .live_opacity(c.top_fade.smooth_with(fade));
    // the glass and the button over it fade apart, so the glass blurs the video all the way
    let back = el()
        .child(glass(el().absolute(0.0, 0.0).w_full().h_full().radius(21.0), 0.55).inert().live_opacity(c.top_fade.smooth_with(fade)))
        .child(back);
    let mut line = row().gap(14.0).items_center().child(back);
    // the compact title: hidden while the title card shows, fading in as the card docks here
    if let Some(l) = p.load.as_ref() {
        let (op, anim) = if p.info_until.is_some() {
            (0.0, motion::SNAPPY.delay(0.0))
        } else if p.docking.is_some() {
            (1.0, motion::SMOOTH.delay(0.42))
        } else {
            (1.0, motion::SMOOTH.delay(0.0))
        };
        // the episode line in two spans, so the card's title can land exactly on its own words
        let font = th::ui(12.5, 400.0);
        let mut ep = row().max_w(620.0).min_w(0.0).items_center();
        let landing = |t: El| t.key("pl-head-ep-title").on_layout(|s: &mut App, r: [f32; 4]| s.play.head_rect = Some(r));
        ep = match entry_title(&l.entry) {
            Some(t) => ep
                .child(text(format!("{}  —  ", entry_label(&l.entry))).font(font).color(th::text_2()))
                .child(landing(text(t)).font(font).color(th::text_2()).truncate().min_w(0.0)),
            None => ep.child(landing(text(entry_label(&l.entry))).font(font).color(th::text_2())),
        };
        line = line.child(el().min_w(0.0).live_opacity(c.top_fade.smooth_with(fade))
            .child(col().key("pl-head-title").gap(3.0).min_w(0.0).opacity(op).opacity_motion(anim)
                .child(text(l.title_name.clone()).font(th::ui(15.0, 600.0)).color(th::text()).truncate().max_w(620.0))
                .child(ep)));
    }
    let mut top = row().key("pl-top").pin(Some(MARGIN), Some(24.0), Some(MARGIN), None).h(48.0).items_center().window_drag()
        .live_offset(c.top.smooth_with(travel))
        .child(line);
    if !shown {
        top = top.inert();
    }
    top
}

fn seek_bar(s: &App, sw: f32) -> El {
    let p = &s.play;
    let d = p.snap.duration;
    let frac = p.shown_frac();
    let active = p.scrub.is_some() || p.hover.is_some();
    let fill_spring = if p.scrub.is_some() { motion::INSTANT } else { motion::SNAPPY };
    let mut bar = el().key("pl-seek").w(sw).h(24.0).cursor(Cursor::Pointer).role("slider").label("Seek");
    // the file's chapters split the track into its parts (opening, part A, part B, ending), a
    // small gap between each; the part under the pointer grows
    let mut edges = vec![0.0f32];
    if d > 0.0 {
        for c in p.snap.chapters.iter().filter(|c| c.time > 1.0 && c.time < d - 1.0) {
            let x = (sw * (c.time / d) as f32).round();
            if x - edges.last().copied().unwrap_or(0.0) >= 10.0 && sw - x >= 10.0 {
                edges.push(x);
            }
        }
    }
    edges.push(sw);
    let parts = edges.len() - 1;
    const PART_GAP: f32 = 3.0;
    let at = p.scrub.or(p.hover).map(|f| f * sw);
    let px = sw * frac;
    for i in 0..parts {
        let x0 = edges[i] + if i > 0 { PART_GAP / 2.0 } else { 0.0 };
        let x1 = edges[i + 1] - if i + 1 < parts { PART_GAP / 2.0 } else { 0.0 };
        let pw = (x1 - x0).max(1.0);
        let hot = at.is_some_and(|a| a >= edges[i] && (a < edges[i + 1] || i + 1 == parts));
        let th_h = match (hot, parts > 1, active) {
            (true, true, _) => 7.0,
            (_, false, true) => 6.0,
            _ => 4.0,
        };
        let y = (24.0 - th_h) / 2.0;
        bar = bar.child(el().key(format!("pl-part-{i}")).absolute(x0, y).w(pw).h(th_h).radius(th_h / 2.0)
            .fill(Color::WHITE.alpha(if hot && parts > 1 { 0.24 } else { 0.16 })).motion(motion::SNAPPY));
        if let (Some(a), None) = (at, p.scrub) {
            let hw = (a - x0).clamp(0.0, pw);
            if hw > 0.0 {
                bar = bar.child(el().absolute(x0, y).w(hw).h(th_h).radius(th_h / 2.0).fill(Color::WHITE.alpha(0.12)));
            }
        }
        // the watched light runs violet to sakura across the whole track, part by part
        let fw = if parts == 1 { px.max(th_h) } else { (px - x0).clamp(0.0, pw) };
        if fw > 0.0 {
            let (c0, c1) = (mix(th::violet(), th::sakura(), x0 / sw), mix(th::violet(), th::sakura(), (x0 + fw) / sw));
            bar = bar.child(el().key(format!("pl-seek-fill-{i}")).absolute(x0, y).w(fw).h(th_h).radius(th_h / 2.0)
                .linear_gradient(FRAC_PI_2, [(0.0, c0), (1.0, c1)])
                .shadow(0.0, 12.0, th::violet().alpha(0.75)).motion(fill_spring));
        }
    }
    let knob = if active { 14.0 } else { 10.0 };
    bar = bar.child(el().key("pl-knob").absolute(sw * frac - knob / 2.0, 12.0 - knob / 2.0).size(knob, knob).radius(knob / 2.0)
        .fill(Color::WHITE).shadow(0.0, 14.0, th::violet_hi().alpha(0.95)).opacity(if active { 1.0 } else { 0.0 }).motion(fill_spring));
    if let Some(hx) = p.scrub.or(p.hover).filter(|_| d > 0.0) {
        let at = hx as f64 * d;
        let chapter = p.snap.chapters.iter().rev().find(|c| c.time <= at).and_then(|c| c.title.as_deref().and_then(chapter_name));
        let time = clock(at);
        let name_w = chapter.as_ref().map_or(0.0, |c| 8.2 * c.chars().count().min(28) as f32 + 12.0);
        let bw = (30.0 + 7.4 * time.chars().count() as f32 + name_w).clamp(70.0, 340.0);
        // min then max, not clamp: in a window narrower than the bubble the bounds cross
        let bx = (sw * hx - bw / 2.0).min(sw - bw + 6.0).max(-6.0);
        let mut bubble = row().key("pl-bubble").absolute(bx, -44.0).w(bw).h(32.0).px(12.0).gap(10.0).center().radius(16.0)
            .fill(th::surface_hi().alpha(0.94)).border(1.0, th::violet_hi().alpha(0.35)).shadow(8.0, 26.0, Color::BLACK.alpha(0.5)).inert();
        if let Some(c) = chapter {
            bubble = bubble.child(text(c.to_uppercase()).font(th::ui(10.5, 700.0).tracking(1.4)).color(th::violet_hi()).truncate().min_w(0.0));
        }
        bar = bar.child(bubble.child(text(time).font(th::ui(12.5, 600.0).features("'tnum' 1")).color(th::text())));
    }
    bar.on_drag(move |s: &mut App, g: &mut rune::Drag, _tx: &mut Tx| {
        let f = (g.x / g.w.max(1.0)).clamp(0.0, 1.0);
        match g.phase {
            Phase::Down | Phase::Move => {
                s.play.scrub = Some(f);
                s.play.hover = Some(f);
                playback::poke(s);
            }
            Phase::Up => {
                s.play.scrub = None;
                if !g.cancelled() {
                    playback::seek_to(s, f);
                }
            }
        }
    })
    .on_pointer_move_local(move |s: &mut App, e: rune::PointerEvent, _tx: &mut Tx| {
        s.play.hover = Some((e.x / sw).clamp(0.0, 1.0));
        playback::poke(s);
    })
    .on_hover_change(|s: &mut App, on: bool, _tx: &mut Tx| {
        if !on {
            s.play.hover = None;
        }
    })
}

fn volume(s: &App) -> El {
    let p = &s.play;
    let muted = p.snap.muted || p.volume <= 0.0;
    let frac = (p.volume / 100.0).clamp(0.0, 1.0) as f32;
    let w = 92.0;
    let slider = el().key("pl-vol").w(w).h(26.0).cursor(Cursor::Pointer).role("slider").label("Volume").help("Volume (↑ ↓, wheel)")
        .child(el().absolute(0.0, 11.0).w(w).h(4.0).radius(2.0).fill(Color::WHITE.alpha(0.16)))
        .child(el().absolute(0.0, 11.0).w((w * frac).max(4.0)).h(4.0).radius(2.0)
            .linear_gradient(FRAC_PI_2, [(0.0, th::violet()), (1.0, th::sakura())])
            .opacity(if muted { 0.35 } else { 1.0 }).motion(motion::SNAPPY))
        .child(el().absolute(w * frac - 6.0, 7.0).size(12.0, 12.0).radius(6.0).fill(Color::WHITE)
            .shadow(0.0, 10.0, th::violet_hi().alpha(0.8)).motion(motion::SNAPPY))
        .on_drag(|s: &mut App, g: &mut rune::Drag, _tx: &mut Tx| {
            let f = (g.x / g.w.max(1.0)).clamp(0.0, 1.0);
            s.play.vol_drag = g.phase != Phase::Up;
            playback::set_volume(s, f as f64 * 100.0);
        })
        .on_wheel(|s: &mut App, e: WheelEvent, _tx: &mut Tx| {
            playback::wheel(s, e.dy, e.precise && !e.notch);
            true
        });
    row().gap(2.0).items_center()
        .child(btn("pl-mute", if muted { &I_MUTE } else { &I_VOL }, 20.0, true, "Mute (M)", |s, _| playback::toggle_mute(s)))
        .child(slider)
        .child(el().w(40.0).pl(8.0).child(text(format!("{:.0}", p.volume)).font(th::ui(12.0, 600.0).features("'tnum' 1")).color(th::text_3())))
}

fn track_button(s: &App, kind: TrackKind) -> El {
    let (key, ic, label) = match kind {
        TrackKind::Audio => ("pl-audio", &I_AUDIO, "Audio track (A)"),
        _ => ("pl-subs", &I_CC, "Subtitles (S)"),
    };
    let open = s.play.menu == Some(kind);
    let has = s.play.snap.tracks_of(kind).next().is_some();
    let b = btn(key, ic, 20.0, has, label, move |s, _| {
        s.play.menu = if s.play.menu == Some(kind) { None } else { Some(kind) };
        playback::poke(s);
    });
    if open { b.fill(th::violet().alpha(0.30)).border(1.0, th::violet_hi().alpha(0.45)) } else { b }
}

fn bar(s: &App, w: f32) -> El {
    let p = &s.play;
    let shown = p.shown;
    let (travel, fade, blur) = chrome_anims(shown);
    let c = &p.chrome;
    let sw = (w - 2.0 * MARGIN - 2.0 * BAR_PAD).max(120.0);
    let l = p.load.as_ref();
    let (has_prev, has_next) = (l.is_some_and(|l| l.prev.is_some()), l.is_some_and(|l| l.next.is_some()));
    let playing = p.ready() && !p.snap.paused;
    let play = el().key("pl-play").size(52.0, 52.0).radius(26.0).center().cursor(Cursor::Pointer)
        .linear_gradient(FRAC_PI_2, [(0.0, th::violet()), (1.0, th::violet_lit())])
        .shadow(0.0, 24.0, th::violet().alpha(0.6))
        .hover(Color::WHITE.alpha(0.08)).press_scale(0.9).motion(motion::SNAPPY)
        .role("button").label(if playing { "Pause" } else { "Play" }).help(if playing { "Pause (Space)" } else { "Play (Space)" })
        .on_press_tx(|s: &mut App, tx: &mut Tx| {
            playback::toggle_pause(s);
            if !tx.by_keys() {
                tx.blur();
            }
        })
        .child(icon(if playing { &I_PAUSE } else { &I_PLAY }, 22.0).color(Color::WHITE));
    let time = if p.snap.duration > 0.0 {
        let shown_t = p.scrub.or(p.pending_seek.map(|x| x.0)).map(|f| f as f64 * p.snap.duration).unwrap_or(p.time());
        format!("{}  /  {}", clock(shown_t), clock(p.snap.duration))
    } else {
        "–:––  /  –:––".into()
    };
    let label = l.map(|l| format!("{}  ·  {}  ·  {} of {}", l.title_name, entry_label(&l.entry), l.index + 1, l.count)).unwrap_or_default();
    let controls = row().w_full().h(54.0).items_center().gap(4.0)
        .child(btn("pl-prev", &I_PREV, 19.0, has_prev, "Previous episode (P)", |s, _| playback::step(s, -1)))
        .child(skip_btn("pl-back10", -10_000, p.ready()))
        .child(play)
        .child(skip_btn("pl-fwd10", 10_000, p.ready()))
        .child(btn("pl-next", &I_NEXT, 19.0, has_next, "Next episode (N)", |s, _| playback::step(s, 1)))
        .child(el().w(12.0))
        .child(text(time).font(th::ui(13.0, 600.0).features("'tnum' 1")).color(th::text()))
        .child(row().grow(1.0).min_w(0.0).px(18.0).justify_center()
            .child(text(label).font(th::ui(12.5, 400.0)).color(th::text_3()).truncate()))
        .child(volume(s))
        .child(el().w(8.0))
        .child(track_button(s, TrackKind::Audio))
        .child(track_button(s, TrackKind::Sub))
        .child(btn("pl-fs", if p.fullscreen { &I_FS_EXIT } else { &I_FS }, 19.0, true, if p.fullscreen { "Exit full screen (F)" } else { "Full screen (F)" },
            playback::toggle_fullscreen));
    // the frosted glass, on its own: it fades as a leaf, still blurring the video behind it
    let pane = el().absolute(0.0, 0.0).w_full().h_full().radius(26.0).inert()
        .fill(th::indigo().alpha(0.30)).backdrop_blur(26.0).border(1.0, th::violet_hi().alpha(0.26))
        .shadow(16.0, 50.0, Color::BLACK.alpha(0.55))
        .box_shadow(rune::Shadow { blur: 60.0, color: th::violet().alpha(0.18), ..Default::default() })
        .live_opacity(c.bar_fade.smooth_with(fade));
    // the controls fade with it and blur as they leave
    let content = col().w_full().px(BAR_PAD).pt(10.0).pb(10.0).gap(2.0)
        .live_opacity(c.bar_fade.smooth_with(fade))
        .live_blur(c.blur.smooth_with(blur))
        .child(seek_bar(s, sw))
        .child(controls);
    let mut b = col().key("pl-bar").pin(Some(MARGIN), None, Some(MARGIN), Some(24.0)).radius(26.0)
        .live_offset(c.bar.smooth_with(travel))
        .on_background_press(|_: &mut App| {})
        .on_hover_change(|s: &mut App, on: bool, _tx: &mut Tx| s.play.over_bar = on)
        .child(pane)
        .child(content);
    if !shown {
        b = b.inert();
    }
    b
}

fn track_menu(s: &App, kind: TrackKind) -> El {
    let snap = &s.play.snap;
    let anchor = if kind == TrackKind::Audio { "pl-audio" } else { "pl-subs" };
    let current = if kind == TrackKind::Audio { snap.aid } else { snap.sid };
    let item = |key: String, label: String, detail: Option<String>, meta: Option<String>, on: bool, id: Option<i64>| {
        let mut r = row().key(key).w_full().h(if detail.is_some() { 54.0 } else { 44.0 }).px(12.0).gap(12.0).items_center().radius(12.0).cursor(Cursor::Pointer)
            .role("menuitemradio").label(label.clone()).focus_selected(on)
            .hover(th::violet().alpha(0.22)).focus_highlight(th::violet().alpha(0.22))
            .on_press_tx(move |s: &mut App, tx: &mut Tx| {
                playback::set_track(s, kind, id);
                if !tx.by_keys() {
                    tx.blur();
                }
            })
            .child(if on {
                el().size(10.0, 10.0).radius(5.0).fill(th::violet_hi()).shadow(0.0, 12.0, th::violet_hi())
            } else {
                el().size(10.0, 10.0).radius(5.0).border(1.5, th::text_3())
            })
            .child(col().grow(1.0).min_w(0.0).gap(3.0)
                .child(text(label).font(th::ui(13.5, if on { 600.0 } else { 400.0 })).color(if on { th::text() } else { th::text_2() }).truncate())
                .children(detail.map(|d| text(d).font(th::ui(11.5, 400.0)).color(th::text_3()).truncate())));
        if let Some(m) = meta {
            r = r.child(text(m).font(th::ui(11.0, 600.0).tracking(0.8)).color(th::text_3()));
        }
        r
    };
    let mut m = col().key("pl-menu").w(400.0).padding(8.0).gap(2.0).radius(18.0)
        .fill(th::surface_hi().alpha(0.94)).backdrop_blur(24.0).border(1.0, th::violet_hi().alpha(0.24))
        .shadow(18.0, 50.0, Color::BLACK.alpha(0.6))
        .role("menu").focus_group()
        // above the bar, not over its edge (the button sits 42 pt below the bar's top)
        .anchored(anchor, Side::Top, Align::End, 56.0)
        .modal(true, |s: &mut App| s.play.menu = None)
        .transition(Transition::scale(0.94).combined(Transition::offset(0.0, 8.0)))
        .motion(motion::SNAPPY)
        .child(text(if kind == TrackKind::Audio { "AUDIO" } else { "SUBTITLES" }).font(th::kicker()).color(th::violet_hi()).px(14.0).py(8.0));
    if kind == TrackKind::Sub {
        m = m.child(item("pl-t-off".into(), "Off".into(), None, None, current.is_none(), None));
    }
    for t in snap.tracks_of(kind) {
        let mut flags = Vec::new();
        if t.forced {
            flags.push("FORCED");
        }
        if t.external {
            flags.push("EXTERNAL");
        }
        if t.default && flags.is_empty() {
            flags.push("DEFAULT");
        }
        let meta = (!flags.is_empty()).then(|| flags.join(" · "));
        let (name, detail) = playback::track_name(t);
        m = m.child(item(format!("pl-t-{}", t.id), name, Some(detail).filter(|d| !d.is_empty()), meta, current == Some(t.id), Some(t.id)));
    }
    m
}

/// The title card: series, episode and title at the top-left, clear of the subtitles. A soft
/// pool of shadow keeps it readable over the brightest frame (a white manga page). When its time is up it shrinks and glides into the compact header's place (`head`, the
/// header title's rect), fading as the header's own text fades in under it.
fn info(s: &App) -> Option<El> {
    let p = &s.play;
    if p.info_until.is_none() && p.docking.is_none() {
        return None;
    }
    let l = p.load.as_ref()?;
    let docking = p.docking.is_some();
    let comet = row().items_center()
        .child(el().w(240.0).h(2.0).radius(1.0).linear_gradient(FRAC_PI_2, [(0.0, Color::TRANSPARENT), (0.7, th::violet().alpha(0.8)), (1.0, th::sakura())]))
        .child(el().size(9.0, 9.0).radius(4.5).fill(Color::WHITE).shadow(0.0, 14.0, th::sakura())
            .box_shadow(rune::Shadow { blur: 22.0, color: th::sakura().alpha(0.8), ..Default::default() }));
    let (label, title) = match entry_title(&l.entry) {
        Some(t) => (entry_label(&l.entry), t),
        // no title in the file name: "Season 2" over a big "Episode 22"
        None => (if l.entry.season > 0 { format!("Season {}", l.entry.season) } else { "Specials".into() }, l.entry.title.clone()),
    };
    // a soft pool of shadow sized to the words: an ellipse dark over the whole text block,
    // fading out well past its edges, so the title reads over the brightest frame
    let text_w = (title.chars().count() as f32 * 17.5).min(780.0).max(label.chars().count() as f32 * 13.0).max(200.0);
    let lines = if title.chars().count() as f32 * 17.5 > 780.0 { 2.0 } else { 1.0 };
    let (pw, ph) = (text_w + 340.0, 260.0 + 40.0 * lines);
    let pool = el().absolute(-170.0, -80.0).w(pw).h(ph)
        .radial_gradient([0.5, 0.5], [pw * 0.5, ph * 0.5], [
            (0.0, Color::BLACK.alpha(0.78)), (0.45, Color::BLACK.alpha(0.68)), (0.72, Color::BLACK.alpha(0.36)), (1.0, Color::TRANSPARENT),
        ])
        .opacity(if docking { 0.0 } else { 1.0 }).opacity_motion(motion::SNAPPY);
    let y = if docking { p.dock_y } else { playback::card_y(top_visible(s)) };
    let mut card = col().key(format!("pl-info-{}", p.info_rev)).pin(Some(CARD_X), Some(y), None, None).gap(10.0).w(780.0).inert()
        .transition(Transition::offset(-36.0, 0.0).combined(Transition::opacity()))
        .motion(motion::SMOOTH)
        .child(pool)
        // as the card docks, everything but the title dissolves at once: the title alone travels
        .child(kicker(l.title_name.to_uppercase()).opacity(if docking { 0.0 } else { 1.0 }).opacity_motion(rune::Spring::new(0.16, 0.0)))
        .child(text(label).font(th::ui(22.0, 600.0).features("'tnum' 1")).color(th::violet_hi())
            .opacity(if docking { 0.0 } else { 1.0 }).opacity_motion(rune::Spring::new(0.16, 0.0)))
        .child(text(title).font(th::ui(32.0, 600.0).tracking(-0.3)).color(th::text()).max_lines(2).max_w(780.0)
            .key("pl-card-title").on_layout(|s: &mut App, r: [f32; 4]| s.play.card_title_rect = Some(r)))
        .child(el().h(2.0))
        .child(comet.opacity(if docking { 0.0 } else { 1.0 }).opacity_motion(motion::SNAPPY));
    // the handoff (see `playback::Dock`): poll aims it, these bindings run it
    card = card.origin(0.0, 0.0)
        .live_scale(p.dock.scale.smooth(DOCK_GLIDE))
        .live_offset(p.dock.offset.smooth(DOCK_GLIDE))
        .live_opacity(p.dock.fade.smooth_with(rune::Spring::new(0.22, 0.0).delay(0.42)));
    Some(card)
}

fn up_next(s: &App) -> Option<El> {
    let p = &s.play;
    let frac = p.up_next()?;
    let n = p.load.as_ref()?.next.clone()?;
    let left = p.up_next_left().ceil() as i64;
    let mut pic = el().key("pl-up-pic").w(160.0).h(90.0).radius(14.0).clip_rounded(14.0).fill(th::surface_hi()).border(1.0, th::line())
        .cursor(Cursor::Pointer).press_scale(0.96).motion(motion::SNAPPY).role("button").label("Play next episode now")
        .on_press(|s: &mut App| playback::play_next(s));
    if let Some(img) = app::episode_picture(s, n.episode_id) {
        pic = pic.child(el().absolute(0.0, 0.0).w_full().h_full().pixels_fit(img.pixels(), SurfaceFit::Fill));
    }
    pic = pic
        .child(el().absolute(0.0, 0.0).w_full().h_full().fill(Color::BLACK.alpha(0.42)))
        .child(el().absolute(0.0, 0.0).w_full().h_full().center()
            .child(el().size(54.0, 54.0)
                .child(el().absolute(0.0, 0.0).child(ring(54.0, frac)))
                .child(el().absolute(0.0, 0.0).size(54.0, 54.0).center().child(icon(&I_PLAY, 20.0).color(Color::WHITE)))));
    let secondary = |key: &str, label: &str, f: fn(&mut App)| {
        row().key(key).h(32.0).px(14.0).items_center().radius(16.0).cursor(Cursor::Pointer)
            .fill(Color::WHITE.alpha(0.07)).border(1.0, Color::WHITE.alpha(0.14))
            .hover(Color::WHITE.alpha(0.07)).press_scale(0.95).motion(motion::SNAPPY).role("button").label(label)
            .on_press(move |s: &mut App| f(s))
            .child(text(label).font(th::ui(12.5, 600.0)).color(th::text()))
    };
    // the card is up with the ending song: when a preview plays before the next episode, Skip
    // ending lands on it (when nothing does, Play now is the skip)
    let skip = p.ending_now().is_some_and(|e| e.after != playback::After::Nothing);
    let actions = row().gap(8.0).pt(4.0)
        .child(row().key("pl-up-play").h(32.0).px(14.0).gap(6.0).items_center().radius(16.0).cursor(Cursor::Pointer)
            .linear_gradient(FRAC_PI_2, [(0.0, th::violet()), (1.0, th::violet_lit())]).shadow(0.0, 16.0, th::violet().alpha(0.5))
            .hover(Color::WHITE.alpha(0.08)).press_scale(0.95).motion(motion::SNAPPY).role("button").label("Play now")
            .on_press(|s: &mut App| playback::play_next(s))
            .child(text("Play now").font(th::ui(12.5, 600.0)).color(Color::WHITE)))
        .children(skip.then(|| secondary("pl-up-skip-ending", "Skip ending", playback::skip_ending)))
        .child(secondary("pl-up-cancel", "Cancel", playback::cancel_up_next));
    let card = row().key("pl-upnext").pin(None, None, Some(MARGIN + 4.0), Some(if p.shown { 176.0 } else { 40.0 }))
        .w(if skip { 500.0 } else { 440.0 }).padding(12.0).gap(16.0)
        .items_center().radius(22.0)
        .fill(th::surface_hi().alpha(0.80)).backdrop_blur(26.0).border(1.0, th::violet_hi().alpha(0.30))
        .shadow(18.0, 50.0, Color::BLACK.alpha(0.6)).box_shadow(rune::Shadow { blur: 50.0, color: th::violet().alpha(0.22), ..Default::default() })
        .on_background_press(|_: &mut App| {})
        .transition(Transition::offset(40.0, 0.0).combined(Transition::opacity()))
        .motion(motion::SMOOTH)
        .child(pic)
        .child(col().grow(1.0).min_w(0.0).gap(5.0)
            .child(kicker(format!("UP NEXT  ·  {left} S")))
            .child(text(entry_label(&n)).font(th::ui(16.0, 600.0)).color(th::text()))
            .children(entry_title(&n).map(|t| text(t).font(th::ui(12.5, 400.0)).color(th::text_2()).truncate()))
            .child(actions));
    Some(card)
}

/// The series' last episode reached its credits (its finale is queued): the eclipse rises in
/// the up-next card's corner with "Finish series", which leaves for the finale. Leaving any
/// other way plays it too; watching on leaves it be.
fn finish_series(s: &App) -> Option<El> {
    let p = &s.play;
    let f = s.finale.as_ref().filter(|_| p.end.is_none() && p.failed.is_none())?;
    // after its first 10 s it shows only with the controls, clear of a scene after the credits
    if f.tucked && !p.shown {
        return None;
    }
    let mark = el().size(76.0, 76.0).center()
        .child(el().absolute(0.0, 0.0).size(76.0, 76.0).radial_gradient([0.5, 0.5], 38.0, [
            (0.0, th::violet().alpha(0.42)), (0.65, th::indigo().alpha(0.18)), (1.0, Color::TRANSPARENT),
        ]).cycle(rune::Cycle { period: 3.2, phase: 0.0, stops: &[(0.0, 0.6), (0.5, 1.0), (1.0, 0.6)], still: 1.0, fps: 24.0 }))
        .child(eclipse_mark(44.0));
    let finish = row().key("pl-finish").h(34.0).px(16.0).gap(6.0).items_center().radius(17.0).cursor(Cursor::Pointer)
        .linear_gradient(FRAC_PI_2, [(0.0, th::violet()), (1.0, th::violet_lit())]).shadow(0.0, 16.0, th::violet().alpha(0.5))
        .hover(Color::WHITE.alpha(0.08)).press_scale(0.95).motion(motion::SNAPPY).role("button").label("Finish series").focusable(true)
        .on_press_tx(|s: &mut App, tx: &mut Tx| playback::leave(s, tx))
        .child(text("Finish series").font(th::ui(13.0, 600.0)).color(Color::WHITE));
    let card = row().key("pl-finish-card").pin(None, None, Some(MARGIN + 4.0), Some(if p.shown { 176.0 } else { 40.0 })).w(420.0).padding(14.0).gap(16.0)
        .items_center().radius(22.0)
        .fill(th::surface_hi().alpha(0.80)).backdrop_blur(26.0).border(1.0, th::violet_hi().alpha(0.32))
        .shadow(18.0, 50.0, Color::BLACK.alpha(0.6)).box_shadow(rune::Shadow { blur: 50.0, color: th::violet().alpha(0.26), ..Default::default() })
        .on_background_press(|_: &mut App| {})
        .transition(Transition::offset(40.0, 0.0).combined(Transition::opacity()))
        .motion(motion::SMOOTH)
        .child(mark)
        .child(col().grow(1.0).min_w(0.0).gap(6.0)
            .child(kicker("SERIES COMPLETE"))
            .child(text(f.name.clone()).font(th::ui(16.0, 600.0)).color(th::text()).truncate())
            .child(row().pt(4.0).child(th::ring(finish, 3.0))));
    Some(card)
}

/// "Skip intro", while the opening plays: glass in the up-next card's corner, the opening's
/// progress filling it in violet.
fn skip_intro(s: &App) -> Option<El> {
    let (a, b) = s.play.intro_now()?;
    Some(skip_pill(s, "pl-skip-intro", "Skip intro", (a, b), playback::skip_intro))
}

/// "Skip ending", while the ending song plays (`Play::ending_now`) and the up-next card isn't up
/// (a scene follows the song, or the card was cancelled); else the card carries it.
fn skip_ending(s: &App) -> Option<El> {
    let e = s.play.ending_now()?;
    Some(skip_pill(s, "pl-skip-ending", "Skip ending", (e.start, e.end), playback::skip_ending))
}

fn skip_pill(s: &App, key: &str, label: &str, (a, b): (f64, f64), f: fn(&mut App)) -> El {
    const W: f32 = 168.0;
    let p = &s.play;
    let frac = ((p.time() - a) / (b - a)).clamp(0.0, 1.0) as f32;
    // it stays put, clear of the bar: a pointer moving toward it reveals the bar, and a button
    // that rose out of the way then would be missed
    let pill = row().key(key).pin(None, None, Some(MARGIN + 4.0), Some(150.0))
        .w(W).h(48.0).radius(24.0).clip_rounded(24.0).center().cursor(Cursor::Pointer)
        .fill(th::surface_hi().alpha(0.82)).backdrop_blur(24.0).border(1.0, th::violet_hi().alpha(0.36))
        .shadow(14.0, 40.0, Color::BLACK.alpha(0.55))
        .hover(th::violet().alpha(0.18)).press_scale(0.95)
        .role("button").label(label).focusable(true)
        .on_press(move |s: &mut App| f(s))
        .transition(Transition::offset(40.0, 0.0).combined(Transition::opacity()))
        .motion(motion::SMOOTH)
        .child(el().absolute(0.0, 0.0).w(W * frac).h_full().inert()
            .linear_gradient(FRAC_PI_2, [(0.0, th::violet().alpha(0.10)), (1.0, th::violet_lit().alpha(0.30))]))
        .child(row().gap(8.0).items_center().inert()
            .child(text(label).font(th::ui(14.0, 600.0)).color(th::text()))
            .child(icon(&I_NEXT, 15.0).color(th::lavender())));
    th::ring(pill, 3.0)
}

fn pill_button(key: &str, label: String, primary: bool, f: impl Fn(&mut App, &mut Tx) + 'static) -> El {
    let b = row().key(key).h(44.0).px(22.0).gap(8.0).items_center().radius(22.0).cursor(Cursor::Pointer)
        .press_scale(0.96).motion(motion::SNAPPY).role("button").label(label.clone()).focusable(true)
        .on_press_tx(f);
    let b = if primary {
        b.linear_gradient(FRAC_PI_2, [(0.0, th::violet()), (1.0, th::violet_lit())]).shadow(0.0, 24.0, th::violet().alpha(0.55)).hover(Color::WHITE.alpha(0.08))
    } else {
        b.fill(Color::WHITE.alpha(0.07)).border(1.0, Color::WHITE.alpha(0.14)).hover(Color::WHITE.alpha(0.07))
    };
    th::ring(b.child(text(label).font(th::ui(14.0, 600.0)).color(if primary { Color::WHITE } else { th::text() })), 3.0)
}

/// The quiet eclipse at the end of a playlist, after a dismissed up-next, or when a file fails.
fn end_panel(s: &App) -> Option<El> {
    let p = &s.play;
    let l = p.load.as_ref();
    let series = l.map(|l| l.title_name.clone()).unwrap_or_default();
    // (label, what it does: 0 back, 1 watch again, 2 play next)
    type Button = (String, u8);
    let (title, body, primary, secondary): (String, String, Button, Option<Button>) = if let Some(err) = &p.failed {
        ("This episode won't play".into(), err.clone(), (format!("Back to {}", back_label(s)), 0), None)
    } else {
        match p.end? {
            // a first finish leaves for the finale instead (`app::poll`)
            End::Last if s.finale.is_some() => return None,
            End::Last => (
                "That was the last episode".into(),
                format!("You're all caught up on {series}."),
                (format!("Back to {}", back_label(s)), 0),
                Some(("Watch again".into(), 1)),
            ),
            End::Finished => {
                let n = l.and_then(|l| l.next.as_ref()).map(entry_label).unwrap_or_default();
                ("Episode finished".into(), format!("{series}  ·  {n} is next."), (format!("Play {n}"), 2), Some((format!("Back to {}", back_label(s)), 0)))
            }
        }
    };
    let act = |code: u8| move |s: &mut App, tx: &mut Tx| match code {
        0 => playback::leave(s, tx),
        1 => playback::watch_again(s),
        _ => playback::play_next(s),
    };
    let mut buttons = row().gap(12.0).pt(10.0).child(pill_button("pl-end-1", primary.0, true, act(primary.1)));
    if let Some((label, code)) = secondary {
        buttons = buttons.child(pill_button("pl-end-2", label, false, act(code)));
    }
    let glow = el().size(130.0, 130.0).center()
        .child(el().absolute(0.0, 0.0).size(130.0, 130.0).radial_gradient([0.5, 0.5], 65.0, [
            (0.0, th::violet().alpha(0.38)), (0.6, th::indigo().alpha(0.2)), (1.0, Color::TRANSPARENT),
        ]))
        .child(eclipse_mark(64.0));
    let panel = col().key("pl-end").w(540.0).padding(34.0).gap(10.0).items_center().radius(30.0)
        .fill(th::surface().alpha(0.72)).backdrop_blur(28.0).border(1.0, th::violet_hi().alpha(0.24))
        .shadow(24.0, 80.0, Color::BLACK.alpha(0.6))
        .transition(Transition::scale(0.94).combined(Transition::opacity()))
        .motion(motion::POP)
        .child(glow)
        .child(text(title).font(th::ui(26.0, 600.0)).color(th::text()))
        .child(text(body).font(th::ui(14.5, 400.0)).color(th::text_2()).wrap().max_w(460.0).align(Align::Center))
        .child(buttons);
    Some(el().key("pl-end-scrim").absolute(0.0, 0.0).w_full().h_full().center().fill(Color::BLACK.alpha(0.5))
        .transition(Transition::opacity()).motion(motion::SMOOTH)
        .on_background_press(|_: &mut App| {})
        .child(panel))
}

fn note(s: &App) -> Option<El> {
    let (msg, _) = s.play.note.as_ref()?;
    Some(row().key("pl-note").pin(None, Some(28.0), Some(MARGIN), None).h(40.0).px(18.0).gap(10.0).items_center().radius(20.0)
        .fill(th::surface_hi().alpha(0.86)).backdrop_blur(20.0).border(1.0, th::violet_hi().alpha(0.3))
        .shadow(10.0, 30.0, Color::BLACK.alpha(0.5)).inert()
        .transition(Transition::offset(0.0, -10.0).combined(Transition::opacity())).motion(motion::SNAPPY)
        .child(el().size(7.0, 7.0).radius(3.5).fill(th::violet_hi()).shadow(0.0, 10.0, th::violet_hi()))
        .child(text(msg.clone()).font(th::ui(13.0, 600.0).features("'tnum' 1")).color(th::text())))
}

pub fn view(s: &App, w: f32, h: f32, scale: f32) -> El {
    let p = &s.play;
    let shown = p.shown;
    let video = el().key("pl-video").absolute(0.0, 0.0).w_full().h_full()
        .native_surface(&s.engine.surface, SurfaceFit::Fit)
        .on_layout(move |s: &mut App, r: [f32; 4]| {
            playback::set_render_px(s, ((r[2] * scale).round().max(1.0) as u32, (r[3] * scale).round().max(1.0) as u32), scale);
        })
        .on_press(|s: &mut App| playback::toggle_pause(s))
        .on_double_press_tx(|s: &mut App, tx: &mut Tx| playback::toggle_fullscreen(s, tx))
        .on_wheel(|s: &mut App, e: WheelEvent, _tx: &mut Tx| {
            playback::wheel(s, e.dy, e.precise && !e.notch);
            true
        });
    // scrims keep the chrome legible on bright frames; they clear with it, over the whole sink
    let clear = |on: bool| -> Anim { if on { playback::reveal_fade() } else { Curve::tween(playback::SINK_S, Easing::EASE_IN).into() } };
    let top_on = top_visible(s);
    let top_scrim = el().key("pl-top-scrim").pin(Some(0.0), Some(0.0), Some(0.0), None).h(150.0).inert()
        .linear_gradient(PI, [(0.0, Color::BLACK.alpha(0.62)), (1.0, Color::TRANSPARENT)])
        .opacity(if top_on { 1.0 } else { 0.0 }).opacity_motion(clear(top_on));
    let bottom_on = shown || p.info_until.is_some();
    let bottom_scrim = el().key("pl-bottom-scrim").pin(Some(0.0), None, Some(0.0), Some(0.0)).h(300.0).inert()
        .linear_gradient(PI, [(0.0, Color::TRANSPARENT), (0.55, Color::BLACK.alpha(0.35)), (1.0, Color::BLACK.alpha(0.72))])
        .opacity(if bottom_on { 1.0 } else { 0.0 }).opacity_motion(clear(bottom_on));
    let mut root = el().key("player").w_full().h_full().fill(Color::BLACK)
        .cursor(if shown { Cursor::Default } else { Cursor::Hidden })
        .on_pointer_move_local(|s: &mut App, e: rune::PointerEvent, tx: &mut Tx| {
            if !playback::pointer_moved(s, e.window_x, e.window_y) {
                tx.live_only();
            }
        })
        .child(video);
    if !p.warm {
        // a warm start cuts straight to its video: no still at all, since one mounted even at
        // opacity 0 flies out of the pressed card at the card's opacity, a flash over the video
        root = root.child(still_cover(s, w, h)).child(still(s, w, h));
    }
    root = root
        .child(top_scrim)
        .child(bottom_scrim);
    if let Some(l) = loading(s) {
        root = root.child(l);
    }
    if let Some(i) = info(s) {
        root = root.child(i);
    }
    if let Some(b) = burst(s, w, h) {
        root = root.child(b);
    }
    root = root.child(top_chrome(s));
    if let Some(f) = finish_series(s) {
        root = root.child(f);
    } else if let Some(u) = up_next(s) {
        root = root.child(u);
    } else if let Some(k) = skip_intro(s).or_else(|| skip_ending(s)) {
        root = root.child(k);
    }
    if let Some(e) = end_panel(s) {
        root = root.child(e);
    }
    root = root.child(bar(s, w));
    if let Some(kind) = p.menu.filter(|_| shown) {
        root = root.child(track_menu(s, kind));
    }
    if let Some(n) = note(s) {
        root = root.child(n);
    }
    root
}
