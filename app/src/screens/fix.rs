//! "Match & folders": a glass sheet over the details page for correcting what the library guessed
//! from a torrent folder.
//!
//! - **AniList match.** What the title is matched to now ("Matched to: X · TV · 2015 · 24 eps"),
//!   a search field prefilled with the folder name, and AniList's answers as rows with a small
//!   cover. Pick one, then confirm: the match is pinned (episode titles, synopsis, counts and
//!   skip times follow it, and its cover and banner replace the title's). "Undo pin" goes back to
//!   matching by the folder name. This replaces the old cover switcher, which only cycled the
//!   name's first six AniList answers: the panel shows them all, by name, and pins the one meant.
//! - **Folders.** Each subfolder with videos, with a compact season chooser (Auto, Specials,
//!   1…N). A choice wins over what the scanner detected; the title is rescanned and every episode
//!   keeps its watch state.
//!
//! Every network call goes through the store's worker (`Req::MatchSearch`, `Req::PinMatch`, …),
//! never this thread.

use crate::app::{App, Screen, load_into};
use crate::components::widgets::{glass_button_h, kicker, primary_button};
use crate::data::Req;
use crate::theme as th;
use anime_core::{FolderSeason, MatchCandidate};
use rune::tok::motion;
use rune::{Color, Cursor, El, Key, ScrollSpec, SurfaceFit, Transition, Tx, col, el, row, text, text_input};

/// The open panel's state (the search text lives in `App::fix_query`, which the field edits).
pub struct Fix {
    pub title: i64,
    pub current: Option<MatchCandidate>,
    /// The current match hasn't arrived yet.
    pub current_loading: bool,
    pub current_error: Option<String>,
    pub results: Vec<MatchCandidate>,
    pub searching: bool,
    /// A search has answered (an empty list then means "nothing found").
    pub searched: bool,
    pub search_error: Option<String>,
    /// The search the shown results answer; later ones bump it, so a stale answer is dropped.
    pub seq: u64,
    /// The row picked, waiting for the confirm.
    pub picked: Option<i64>,
    pub pinning: bool,
    pub folders: Option<Vec<FolderSeason>>,
    pub folders_error: Option<String>,
    /// A folder whose new season is being applied (rescan pending).
    pub folder_busy: Option<String>,
    /// Seconds left of a wait AniList asked for, while something here waits on it (`tick`).
    pub wait_s: Option<u64>,
}

/// Open the panel on a title: its match and folders load, and the folder name is searched.
pub fn open(s: &mut App, title: i64) {
    let name = s
        .detail
        .as_ref()
        .filter(|d| d.t.id == title)
        .map(|d| d.t.name.clone())
        .or_else(|| s.title(title).map(|t| t.name.clone()))
        .unwrap_or_default();
    s.fix_query.replace_text(anime_core::artfinder::searchable_name(&name));
    s.menu_open = false;
    s.fix = Some(Fix {
        title,
        current: None,
        current_loading: true,
        current_error: None,
        results: Vec::new(),
        searching: false,
        searched: false,
        search_error: None,
        seq: 0,
        picked: None,
        pinning: false,
        wait_s: None,
        folders: None,
        folders_error: None,
        folder_busy: None,
    });
    s.send(Req::FixOpen(title));
    search(s);
}

pub fn close(s: &mut App) {
    if s.fix.take().is_some() {
        s.send(Req::FixClose);
    }
}

/// Search again now (a headless scene's own query).
pub fn search_now(s: &mut App) {
    search(s);
}

/// Search AniList for what the field says (the folder name when it's empty).
fn search(s: &mut App) {
    let q = s.fix_query.text.trim().to_string();
    let Some(f) = &mut s.fix else { return };
    f.seq += 1;
    f.searching = true;
    f.search_error = None;
    let (title, seq) = (f.title, f.seq);
    s.send(Req::MatchSearch { title, query: (!q.is_empty()).then_some(q), seq });
}

// ------------------------------------------------------------------------------- answers --

pub fn on_current(s: &mut App, title: i64, res: Result<Option<MatchCandidate>, String>) {
    let Some(f) = s.fix.as_mut().filter(|f| f.title == title) else { return };
    f.current_loading = false;
    match res {
        Ok(m) => {
            f.current = m;
            f.current_error = None;
        }
        Err(e) => f.current_error = Some(e),
    }
    load_thumbs(s);
}

pub fn on_folders(s: &mut App, title: i64, res: Result<Vec<FolderSeason>, String>) {
    let Some(f) = s.fix.as_mut().filter(|f| f.title == title) else { return };
    match res {
        Ok(v) => {
            // the rescan landed when the folder's files sit where it was set
            if let Some(busy) = &f.folder_busy {
                if v.iter().any(|x| &x.folder == busy && x.override_season.is_none_or(|o| x.season == Some(o))) {
                    f.folder_busy = None;
                }
            }
            f.folders = Some(v);
            f.folders_error = None;
        }
        Err(e) => f.folders_error = Some(e),
    }
}

pub fn on_results(s: &mut App, title: i64, seq: u64, res: Result<Vec<MatchCandidate>, String>) {
    let Some(f) = s.fix.as_mut().filter(|f| f.title == title && f.seq == seq) else { return };
    f.searching = false;
    f.searched = true;
    match res {
        Ok(v) => {
            if !f.picked.is_some_and(|p| v.iter().any(|m| m.anilist_id == p)) {
                f.picked = None;
            }
            f.results = v;
            f.search_error = None;
        }
        Err(e) => f.search_error = Some(e),
    }
    load_thumbs(s);
}

pub fn on_pinned(s: &mut App, title: i64, res: Result<MatchCandidate, String>) {
    match res {
        Ok(m) => {
            s.toast(format!("✓  Pinned to {} — episode titles and the synopsis follow shortly", m.title));
            if let Some(f) = s.fix.as_mut().filter(|f| f.title == title) {
                f.pinning = false;
                f.picked = None;
                for r in f.results.iter_mut() {
                    r.pinned = r.anilist_id == m.anilist_id;
                }
                f.current = Some(m);
            }
            s.send(Req::Library);
            // Req::Title also makes it the worker's refetch target: only while its page is
            // still the open one, or a page opened since would stop refreshing
            if s.screen == Screen::Details(title) {
                s.send(Req::Title(title));
            }
            load_thumbs(s);
        }
        Err(e) => {
            if let Some(f) = s.fix.as_mut().filter(|f| f.title == title) {
                f.pinning = false;
            }
            s.toast_error(format!("Couldn't pin that match: {e}"));
        }
    }
}

/// The small covers of the current match and the results.
fn load_thumbs(s: &mut App) {
    let (Some(cache), Some(f)) = (&s.cache, &s.fix) else { return };
    for m in f.current.iter().chain(f.results.iter()) {
        if let Some(p) = &m.thumb_path {
            load_into(cache, &mut s.match_thumbs, m.anilist_id, p, p, 120.0);
        }
    }
}

// ---------------------------------------------------------------------------------- view --

const SHEET_W: f32 = 860.0;
const THUMB_W: f32 = 46.0;
const THUMB_H: f32 = 64.0;

/// A small cover, or a violet placeholder with the entry's initial.
fn thumb(s: &App, m: &MatchCandidate, w: f32, h: f32) -> El {
    let mut t = el().w(w).h(h).radius(8.0).clip_rounded(8.0).fill(th::surface()).border(1.0, th::line());
    match s.match_thumbs.get(&m.anilist_id) {
        Some((_, img)) => t = t.child(el().absolute(0.0, 0.0).w_full().h_full().pixels_fit(img.pixels(), SurfaceFit::Fill)),
        None => {
            let initial = m.title.chars().next().map(|c| c.to_uppercase().to_string()).unwrap_or_default();
            t = t
                .child(el().absolute(0.0, 0.0).w_full().h_full().linear_gradient(2.5, [(0.0, th::indigo().alpha(0.8)), (1.0, th::surface())]))
                .child(el().absolute(0.0, 0.0).w_full().h_full().center().child(text(initial).font(th::display(w * 0.36)).color(th::violet_hi().alpha(0.55))));
        }
    }
    t
}

/// A small caps tag: "PINNED", "IN USE".
fn tag(label: &str, strong: bool) -> El {
    el().h(20.0).px(8.0).center().radius(10.0)
        .fill(if strong { th::violet().alpha(0.28) } else { Color::WHITE.alpha(0.06) })
        .border(1.0, if strong { th::violet_hi().alpha(0.5) } else { th::line() })
        .child(text(label.to_string()).font(th::ui(10.0, 600.0).tracking(1.2)).color(if strong { th::lavender() } else { th::text_2() }))
}

fn section_title(label: &str, hint: &str) -> El {
    col().gap(4.0)
        .child(text(label.to_string()).font(th::ui(17.0, 600.0)).color(th::text()))
        .child(text(hint.to_string()).font(th::ui(12.5, 400.0)).color(th::text_3()).wrap())
}

/// A quiet line that breathes while something loads.
/// `plain` normally; while AniList has asked for a pause, what goes on once it ends, and when.
fn waiting(f: &Fix, plain: &str, then: &str) -> String {
    match f.wait_s {
        Some(n) => format!("AniList asked for a short pause: {then} in {n} s…"),
        None => plain.to_string(),
    }
}

/// Once a second while the panel waits on AniList: the seconds left of a pause it asked for.
/// True when that changed (the panel redraws).
pub fn tick(s: &mut App) -> bool {
    let Some(f) = s.fix.as_mut() else { return false };
    let busy = f.searching || f.pinning || f.current_loading;
    let wait = busy.then(anime_core::artfinder::anilist_wait).flatten().map(|d| d.as_secs() + 1);
    let changed = wait != f.wait_s;
    f.wait_s = wait;
    changed
}

fn pending(key: &str, label: &str) -> El {
    text(label.to_string()).key(key).font(th::ui(13.0, 400.0)).color(th::text_3())
        .cycle(rune::Cycle { period: 1.6, phase: 0.0, stops: &[(0.0, 0.45), (0.5, 1.0), (1.0, 0.45)], still: 0.8, fps: 30.0 })
}

fn current_card(s: &App, f: &Fix) -> El {
    let mut card = row().key("fix-current").w_full().gap(16.0).padding(14.0).items_center().radius(18.0)
        .fill(th::violet().alpha(0.07)).border(1.0, th::violet_hi().alpha(0.2));
    match (&f.current, f.current_loading) {
        (Some(m), _) => {
            let mut words = col().grow(1.0).min_w(0.0).gap(5.0)
                .child(row().gap(8.0).items_center()
                    .child(text(if m.pinned { "PINNED BY YOU" } else { "FOUND AUTOMATICALLY" }).font(th::kicker()).color(th::violet_hi())))
                .child(text(m.title.clone()).font(th::ui(17.0, 600.0)).color(th::text()).truncate().help_when_truncated(m.title.clone()));
            let facts = m.facts();
            let mut line = row().gap(10.0).items_center();
            if !facts.is_empty() {
                line = line.child(text(facts).font(th::ui(13.0, 400.0)).color(th::text_2()));
            }
            line = line.child(text(format!("AniList {}", m.anilist_id)).font(th::ui(12.0, 400.0).features("'tnum' 1")).color(th::text_3()));
            words = words.child(line);
            card = card.child(thumb(s, m, THUMB_W, THUMB_H)).child(words);
            if m.pinned {
                card = card.child(glass_button_h("fix-unpin", "Undo pin", 34.0)
                    .help("Match by the folder name again")
                    .on_press(|s: &mut App| {
                        let Some(f) = &mut s.fix else { return };
                        let title = f.title;
                        if let Some(c) = &mut f.current {
                            c.pinned = false;
                        }
                        f.current_loading = true;
                        for r in f.results.iter_mut() {
                            r.pinned = false;
                        }
                        s.send(Req::UnpinMatch(title));
                    }));
            }
        }
        (None, true) => card = card.child(pending("fix-current-wait", &waiting(f, "Looking up the current match…", "looking up the current match"))),
        (None, false) => {
            let why = f.current_error.clone().unwrap_or_else(|| "Not matched to AniList yet. Without a match there are no online episode titles, synopsis or season counts — pick the right entry below.".into());
            card = card.child(col().grow(1.0).min_w(0.0).gap(5.0)
                .child(text("NOT MATCHED").font(th::kicker()).color(th::rose().alpha(0.85)))
                .child(text(why).font(th::ui(13.0, 400.0)).color(th::text_2()).wrap()));
        }
    }
    card
}

fn search_box(s: &App) -> El {
    let focused = s.fix_query.focused;
    let field = text_input(&s.fix_query, th::ui(14.0, 400.0)).key("fix-query").single_line()
        .placeholder("Search AniList by name", th::text_3())
        .caret(th::violet_hi(), th::violet().alpha(0.38))
        .label("Search AniList")
        .on_edit(|s: &mut App| &mut s.fix_query)
        .on_input_key(|s: &mut App, e, _tx| {
            if e.key == Key::Enter {
                search(s);
                return true;
            }
            false
        })
        .grow(1.0).min_w(0.0);
    let bx = row().key("fix-search-box").grow(1.0).min_w(0.0).h(44.0).px(16.0).gap(10.0).items_center().radius(22.0)
        .fill(th::surface().alpha(if focused { 0.85 } else { 0.6 }))
        .border(1.0, if focused { th::violet_hi().alpha(0.55) } else { th::line() })
        .shadow(0.0, if focused { 22.0 } else { 0.0 }, th::violet().alpha(if focused { 0.3 } else { 0.0 }))
        .motion(motion::SNAPPY).cursor(Cursor::Text)
        .on_press_tx(|_: &mut App, tx: &mut Tx| tx.focus("fix-query", false))
        .child(field);
    row().w_full().gap(10.0).items_center()
        .child(bx)
        .child(glass_button_h("fix-search", "Search", 44.0).on_press(|s: &mut App| search(s)))
}

fn result_row(s: &App, f: &Fix, m: &MatchCandidate) -> El {
    let id = m.anilist_id;
    let current = f.current.as_ref().is_some_and(|c| c.anilist_id == id);
    // the entry already in use is no choice: it carries a tag, not a pick ring
    let in_use = current || m.pinned;
    let on = f.picked == Some(id) && !in_use;
    let mut words = col().grow(1.0).min_w(0.0).gap(4.0)
        .child(text(m.title.clone()).font(th::ui(14.5, 600.0)).color(th::text()).truncate().help_when_truncated(m.title.clone()));
    if let Some(r) = &m.romaji {
        words = words.child(text(r.clone()).font(th::ui(12.0, 400.0)).color(th::text_3()).truncate().help_when_truncated(r.clone()));
    }
    let facts = m.facts();
    words = words.child(text(if facts.is_empty() { "—".to_string() } else { facts }).font(th::ui(12.5, 400.0)).color(th::text_2()));
    let mut r = row().key(format!("fix-r-{id}")).w_full().h(84.0).px(12.0).gap(14.0).items_center().radius(16.0)
        .fill(if on { th::violet().alpha(0.2) } else { th::surface().alpha(0.45) })
        .border(1.0, if on { th::violet_hi().alpha(0.6) } else { th::line() })
        .shadow(0.0, if on { 18.0 } else { 0.0 }, th::violet().alpha(if on { 0.35 } else { 0.0 }))
        .hover(Color::WHITE.alpha(0.04)).press_scale(0.99).motion(motion::SNAPPY).cursor(Cursor::Pointer)
        .focusable(true).role("radio").focus_selected(on).label(format!("{} {}", m.title, m.facts()))
        .on_press(move |s: &mut App| {
            if let Some(f) = &mut s.fix
                && !in_use
            {
                f.picked = if f.picked == Some(id) { None } else { Some(id) };
            }
        })
        .child(thumb(s, m, THUMB_W, THUMB_H))
        .child(words);
    if m.pinned {
        r = r.child(tag("PINNED", true));
    } else if current {
        r = r.child(tag("IN USE", false));
    }
    if in_use {
        return th::ring(r.child(el().w(28.0)), 2.0);
    }
    // the pick's mark: a ring that fills
    let mark = if on {
        el().size(22.0, 22.0).radius(11.0).center().fill(th::violet()).border(1.5, th::violet_hi()).shadow(0.0, 14.0, th::violet().alpha(0.8))
            .child(text("✓").font(th::ui(11.0, 700.0)).color(Color::WHITE))
    } else {
        el().size(20.0, 20.0).radius(10.0).border(1.6, th::text_3())
    };
    th::ring(r.child(el().w(28.0).center().child(mark)), 2.0)
}

fn results(s: &App, f: &Fix) -> El {
    let mut list = col().key("fix-results").w_full().gap(8.0);
    if f.searching && f.results.is_empty() {
        return list.child(pending("fix-searching", &waiting(f, "Searching AniList…", "searching")));
    }
    if let Some(e) = &f.search_error {
        list = list.child(text(e.clone()).font(th::ui(13.0, 400.0)).color(th::rose().alpha(0.85)).wrap());
    }
    if f.searched && f.results.is_empty() && f.search_error.is_none() {
        list = list.child(text("AniList found nothing by that name. Try the English or the romaji title.").font(th::ui(13.0, 400.0)).color(th::text_3()));
    }
    for m in &f.results {
        list = list.child(result_row(s, f, m));
    }
    list
}

/// The season choices of one folder: Auto, Specials, 1…`n`.
fn chooser(f: &FolderSeason, n: i64, busy: bool) -> El {
    let folder = f.folder.clone();
    let mut seg = row().key(format!("fix-seg-{}", f.folder)).gap(2.0).padding(3.0).radius(16.0)
        .fill(Color::WHITE.alpha(0.04)).border(1.0, th::line()).focus_group().role("radiogroup")
        .label(format!("Season of {}", f.display));
    let mut opts: Vec<(Option<i64>, String, String)> = vec![(None, "Auto".into(), "Let the scanner decide".into()), (Some(0), "SP".into(), "Specials".into())];
    opts.extend((1..=n).map(|k| (Some(k), k.to_string(), format!("Season {k}"))));
    for (value, label, help) in opts {
        let on = f.override_season == value;
        let folder = folder.clone();
        let mut opt = el().key(format!("fix-seg-{}-{}", f.folder, label)).h(26.0).px(if label.len() > 2 { 10.0 } else { 8.0 }).min_w(28.0).center().radius(13.0)
            .cursor(Cursor::Pointer).focusable(true).role("radio").label(help.clone()).help(help).focus_selected(on)
            .hover(Color::WHITE.alpha(0.06))
            .on_press(move |s: &mut App| {
                let Some(fx) = &mut s.fix else { return };
                let title = fx.title;
                if let Some(list) = &mut fx.folders {
                    if let Some(x) = list.iter_mut().find(|x| x.folder == folder) {
                        if x.override_season == value {
                            return;
                        }
                        x.override_season = value;
                    }
                }
                fx.folder_busy = Some(folder.clone());
                s.send(Req::SetFolderSeason { title, folder: folder.clone(), season: value });
            });
        if on {
            opt = opt.fill(th::violet().alpha(if busy { 0.18 } else { 0.32 })).border(1.0, th::violet_hi().alpha(0.45));
        }
        opt = opt.child(text(label).font(th::ui(11.5, 600.0).features("'tnum' 1")).color(if on { th::text() } else { th::text_2() }));
        seg = seg.child(th::ring(opt, 2.0));
    }
    seg
}

fn season_word(season: Option<i64>) -> String {
    match season {
        Some(0) => "Specials".into(),
        Some(n) => format!("Season {n}"),
        None => "not indexed".into(),
    }
}

fn folders(f: &Fix) -> El {
    let mut list = col().key("fix-folders").w_full().gap(6.0);
    let Some(v) = &f.folders else {
        return list.child(match &f.folders_error {
            Some(e) => text(e.clone()).font(th::ui(13.0, 400.0)).color(th::rose().alpha(0.85)).wrap(),
            None => pending("fix-folders-wait", "Reading the show's folders…"),
        });
    };
    if v.is_empty() {
        return list.child(text("All of this show's files sit directly in its folder: there are no subfolders to set.").font(th::ui(13.0, 400.0)).color(th::text_3()));
    }
    let top = v.iter().filter_map(|x| x.season.max(x.override_season)).max().unwrap_or(1);
    let n = (top + 1).max(v.len() as i64).clamp(2, 12);
    for x in v {
        let busy = f.folder_busy.as_deref() == Some(x.folder.as_str());
        let mut now = format!("{} {}  ·  now {}", x.files, if x.files == 1 { "file" } else { "files" }, season_word(x.season));
        if busy {
            now.push_str("  ·  rescanning…");
        }
        list = list.child(row().key(format!("fix-f-{}", x.folder)).w_full().min_h(56.0).px(14.0).py(8.0).gap(16.0).items_center().radius(14.0)
            .fill(th::surface().alpha(0.4)).border(1.0, if x.override_season.is_some() { th::violet_hi().alpha(0.3) } else { th::line() })
            .child(col().grow(1.0).min_w(0.0).gap(3.0)
                .child(text(x.display.clone()).font(th::ui(13.5, 600.0)).color(th::text()).truncate_middle())
                .child(text(now).font(th::ui(12.0, 400.0)).color(if busy { th::violet_hi() } else { th::text_3() })))
            .child(chooser(x, n, busy)));
    }
    list
}

/// The bar under the sheet's scroll: what the confirm will do, and the confirm.
fn footer(f: &Fix) -> El {
    let picked = f.picked.and_then(|p| f.results.iter().find(|m| m.anilist_id == p));
    let (note, ready) = match picked {
        Some(m) if m.pinned => (format!("“{}” is already pinned.", m.title), false),
        Some(m) => (format!("Pin “{}”: its cover, banner, episode titles and seasons replace the current ones.", m.title), true),
        None => ("Pick the right entry above, then pin it.".to_string(), false),
    };
    let note = match (f.pinning, f.wait_s) {
        (true, Some(n)) => format!("AniList asked for a short pause: pinning in {n} s…"),
        _ => note,
    };
    let bar = row().key("fix-footer").w_full().px(28.0).py(16.0).gap(18.0).items_center()
        .fill(th::bg().alpha(0.35))
        .child(text(note).font(th::ui(12.5, 400.0)).color(th::text_2()).wrap().grow(1.0).min_w(0.0));
    let label = if f.pinning { "Pinning…".to_string() } else { "Pin this match".to_string() };
    let mut confirm = primary_button("fix-confirm", label, None);
    if ready && !f.pinning {
        let (title, id) = (f.title, picked.map(|m| m.anilist_id).unwrap_or_default());
        confirm = confirm.on_press(move |s: &mut App| {
            if let Some(f) = &mut s.fix {
                f.pinning = true;
            }
            s.send(Req::PinMatch { title, anilist_id: id });
        });
    } else {
        confirm = confirm.dim(0.4).inert();
    }
    bar.child(confirm)
}

/// The panel over the whole window: a dimmed, blurred page and the glass sheet.
pub fn layer(s: &App, width: f32, height: f32, reduced: bool) -> El {
    let Some(f) = &s.fix else { return el() };
    let name = s.detail.as_ref().filter(|d| d.t.id == f.title).map(|d| d.t.name.clone())
        .or_else(|| s.title(f.title).map(|t| t.name.clone())).unwrap_or_default();
    let w = SHEET_W.min(width - 80.0);
    let h = (height - 96.0).clamp(420.0, 1900.0);
    let close_btn = th::ring(el().key("fix-close").size(36.0, 36.0).radius(18.0).center().cursor(Cursor::Pointer)
        .fill(Color::WHITE.alpha(0.06)).border(1.0, Color::WHITE.alpha(0.12)).hover(Color::WHITE.alpha(0.1)).press_scale(0.92).motion(motion::SNAPPY)
        .focusable(true).role("button").label("Close").help("Close (Esc)")
        .on_press(close)
        .child(text("✕").font(th::ui(13.0, 600.0)).color(th::text_2())), 2.0);
    let head = row().key("fix-head").w_full().px(28.0).pt(24.0).pb(16.0).gap(16.0).items_start()
        .child(col().grow(1.0).min_w(0.0).gap(8.0)
            .child(kicker("MATCH & FOLDERS"))
            .child(text(name).font(th::ui(24.0, 600.0).tracking(-0.3)).color(th::text()).truncate()))
        .child(close_btn);
    let body = col().key("fix-scroll").grow(1.0).min_h(0.0).w_full()
        .scroll(ScrollSpec { stick_bottom: false })
        .child(col().w_full().px(28.0).pb(24.0).gap(14.0)
            .child(section_title("AniList match", "Episode titles, the synopsis, season counts and skip times all come from this entry. If it's the right show, there's nothing to do here; if not, search and pin the right one."))
            .child(current_card(s, f))
            .child(search_box(s))
            .child(results(s, f))
            .child(el().w_full().h(1.0).my(10.0).fill(th::line()))
            .child(section_title("Folders", "Which season each folder is. Auto lets the scanner decide; a choice wins over it, and every episode keeps its watch state."))
            .child(folders(f)));
    let sheet = col().key("fix-sheet").w(w).h(h).radius(28.0).clip_rounded(28.0)
        .fill(th::surface_hi().alpha(0.96)).backdrop_blur(28.0)
        .border(1.0, th::violet_hi().alpha(0.22))
        .shadow(30.0, 90.0, Color::BLACK.alpha(0.7))
        .box_shadow(rune::Shadow { blur: 120.0, color: th::violet().alpha(0.22), ..Default::default() })
        .role("dialog").label("Match & folders")
        .modal(true, close)
        .transition(if reduced { Transition::opacity() } else { Transition::scale(0.96).combined(Transition::opacity()) })
        .motion(motion::SNAPPY)
        .child(head)
        .child(body)
        .child(el().w_full().h(1.0).fill(th::line()))
        .child(footer(f));
    el().key("fix-layer").absolute(0.0, 0.0).w_full().h_full().center()
        .fill(th::bg().alpha(0.62)).backdrop_blur(10.0)
        .transition(Transition::opacity())
        .child(sheet)
}
