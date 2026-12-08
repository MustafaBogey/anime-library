//! Watched, Favorites and Missing: the same wall, filtered as the old app filtered it (the
//! title's Watched flag; titles with at least one ♥ episode, most-loved first), and titles with
//! episodes missing inside the seasons they have (biggest gaps first, less the ones kept off it),
//! with an empty state drawn around the eclipse.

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
        Screen::Missing => ("INCOMPLETE", "Missing", "with episodes missing", Badge::Missing),
        _ => ("FINISHED", "Watched", "marked as watched", Badge::Plain),
    };
    let total = s.wall_ids_unfiltered(screen);
    let kept = if screen == Screen::Missing { s.missing_kept_off() } else { 0 };
    let meta = if searching {
        format!("{} of {} match “{}”", ids.len(), total, s.search.text.trim())
    } else {
        let mut m = format!("{} {} {}", total, if total == 1 { "title" } else { "titles" }, unit);
        if kept > 0 {
            m.push_str(&format!("  ·  {kept} not listed"));
        }
        m
    };
    let mut content = col().w_full().px(PAD).pt(18.0).pb(110.0).gap(30.0).child(screen_head(kick, title, meta));
    if ids.is_empty() {
        let browse = glass_button(&format!("{title}-browse"), "Browse the library").on_press_tx(|s: &mut App, tx: &mut Tx| {
            s.search.clear();
            app::go(s, Screen::Home, tx)
        });
        content = content.child(if searching {
            empty_state("No titles match", "Nothing here has that in its name. Esc clears the search.", None)
        } else if screen == Screen::Missing {
            let (head, body) = missing_empty_copy(kept);
            empty_state(head, &body, Some(browse))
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

/// The empty Missing wall's heading and text. With shows kept off it (`kept`), some seasons
/// aren't whole: it says so, and how to bring one back, rather than "every season is whole".
fn missing_empty_copy(kept: usize) -> (&'static str, String) {
    match kept {
        0 => (
            "Nothing missing",
            "Every season you have is whole. A show with gaps inside a season waits here, with how many it lacks.".into(),
        ),
        n => {
            let shows = if n == 1 { "One show with gaps is".to_string() } else { format!("{n} shows with gaps are") };
            ("Nothing else missing", format!("{shows} kept off this list. “List in Missing again” on a show's page brings it back."))
        }
    }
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
            Screen::Missing => t.listed_missing(),
            _ => true,
        }).count()
    }

    /// Shows with episodes missing that were kept off the Missing wall.
    pub fn missing_kept_off(&self) -> usize {
        if self.force_empty {
            return 0;
        }
        self.titles.iter().filter(|t| t.missing > 0 && t.missing_hidden).count()
    }
}

#[cfg(test)]
mod tests {
    use super::missing_empty_copy;

    #[test]
    fn an_empty_missing_wall_with_shows_kept_off_doesnt_say_every_season_is_whole() {
        assert_eq!(missing_empty_copy(0).0, "Nothing missing");
        let (head, body) = missing_empty_copy(3);
        assert_eq!(head, "Nothing else missing");
        assert!(body.starts_with("3 shows with gaps are kept off") && !body.contains("whole"), "{body}");
        assert!(missing_empty_copy(1).1.starts_with("One show with gaps is kept off"));
    }
}
