//! Watched and Favorites: the same wall, filtered as the old app filtered it (the title's
//! Watched flag; titles with at least one ♥ episode, most-loved first), with an empty state
//! drawn around the eclipse.

use crate::app::{self, App, Screen};
use crate::components::eclipse::{empty_state, screen_head};
use crate::components::poster::{self, Badge, PAD};
use crate::components::widgets::glass_button;
use rune::{El, ScrollPos, ScrollSpec, Tx, col};

pub fn view(s: &App, screen: Screen, width: f32, reduced: bool) -> El {
    let ids = s.wall_ids(screen);
    let searching = !s.query().is_empty();
    let (kick, title, unit, kind) = match screen {
        Screen::Favorites => ("YOUR FAVORITES", "Favorites", "with a ♥ episode", Badge::Count),
        _ => ("FINISHED", "Watched", "marked as watched", Badge::Plain),
    };
    let total = s.wall_ids_unfiltered(screen);
    let meta = if searching {
        format!("{} of {} match “{}”", ids.len(), total, s.search.text.trim())
    } else {
        format!("{} {} {}", total, if total == 1 { "title" } else { "titles" }, unit)
    };
    let mut content = col().w_full().px(PAD).pt(18.0).pb(110.0).gap(30.0).child(screen_head(kick, title, meta));
    if ids.is_empty() {
        let browse = glass_button(&format!("{title}-browse"), "Browse the library").on_press_tx(|s: &mut App, tx: &mut Tx| {
            s.search.clear();
            app::go(s, Screen::Home, tx)
        });
        content = content.child(if searching {
            empty_state("No titles match", "Nothing here has that in its name. Esc clears the search.", None)
        } else if screen == Screen::Favorites {
            empty_state(
                "No favorites yet",
                "Tap the ♥ on any episode you love. Your favorites gather here, one card per show.",
                Some(browse),
            )
        } else {
            empty_state(
                "Nothing watched yet",
                "When you finish a series, mark it Watched from its page. Every finished show orbits here.",
                Some(browse),
            )
        });
    } else {
        content = content.child(poster::wall(s, screen, ids, width, kind, reduced));
    }
    let cell = s.scrolls[screen.wall_index().unwrap_or(1)].clone();
    col().key(screen.scroll_key()).grow(1.0).min_h(0.0).w_full()
        .scroll(ScrollSpec { stick_bottom: false })
        .on_scroll_offset(move |p: ScrollPos| cell.set(p.offset[1]))
        .child(content)
}

impl App {
    /// How many titles a wall holds before the search filters it.
    pub fn wall_ids_unfiltered(&self, screen: Screen) -> usize {
        if self.force_empty {
            return 0;
        }
        self.titles.iter().filter(|t| match screen {
            Screen::Watched => t.watched,
            Screen::Favorites => t.favorites > 0,
            _ => true,
        }).count()
    }
}
