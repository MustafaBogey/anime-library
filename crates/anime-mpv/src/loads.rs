//! Which load an mpv event belongs to.
//!
//! Each `Player::load_with` gets a serial. Its `loadfile` command's reply names the playlist
//! entry mpv made for it; `START_FILE` and `END_FILE` name the entry they are about. Events
//! between a `START_FILE` and the next one (`FILE_LOADED`, the clock, `eof-reached`) belong to
//! the load that started. So a `FileLoaded` or an `Ended(Error)` is tied to its own load, not
//! guessed from the path: loading the same file twice, or an earlier file failing late, can't
//! be mistaken for the latest load.

use std::collections::HashMap;

#[derive(Default, Debug)]
pub(crate) struct Loads {
    /// The last serial handed out.
    issued: u64,
    /// `loadfile` command userdata → its load, until the reply arrives.
    by_command: HashMap<u64, u64>,
    /// mpv playlist entry id → its load.
    by_entry: HashMap<i64, u64>,
    /// The load the open file belongs to (0: none yet).
    current: u64,
}

impl Loads {
    /// A new load's serial.
    pub fn next(&mut self) -> u64 {
        self.issued += 1;
        self.issued
    }

    pub fn issued(&self) -> u64 {
        self.issued
    }

    pub fn current(&self) -> u64 {
        self.current
    }

    /// The load's `loadfile` went out as command `userdata`.
    pub fn sent(&mut self, userdata: u64, load: u64) {
        self.by_command.insert(userdata, load);
    }

    /// A command reply; for a `loadfile`, `entry` is its playlist entry. Returns the load the
    /// command belonged to, if it was a `loadfile`.
    pub fn reply(&mut self, userdata: u64, entry: Option<i64>) -> Option<u64> {
        let load = self.by_command.remove(&userdata)?;
        if let Some(e) = entry {
            self.by_entry.insert(e, load);
        }
        Some(load)
    }

    /// `START_FILE` for `entry`. An entry this side never heard of (a libmpv too old to say, or
    /// a reply still on its way) counts as the latest load.
    pub fn started(&mut self, entry: Option<i64>) -> u64 {
        self.current = entry.and_then(|e| self.by_entry.get(&e).copied()).unwrap_or(self.issued);
        // an older load's file ended before this one started (or never started): done
        let current = self.current;
        self.by_entry.retain(|_, l| *l >= current);
        current
    }

    /// `END_FILE` for `entry`: the load it ends.
    pub fn ended(&mut self, entry: Option<i64>) -> u64 {
        match entry.and_then(|e| self.by_entry.remove(&e)) {
            Some(l) => l,
            None => self.current,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The sequence libmpv produces for `load(a)` then `load(a)` again, with the first load's
    /// `END_FILE` (an error, say) arriving after the second was issued.
    #[test]
    fn events_follow_their_own_load() {
        let mut l = Loads::default();
        let first = l.next();
        l.sent(10, first);
        assert_eq!(l.reply(10, Some(1)), Some(first));
        assert_eq!(l.started(Some(1)), first);
        assert_eq!(l.current(), first, "FileLoaded now belongs to the first load");

        let second = l.next();
        l.sent(20, second);
        // the first file's end, reported before the second load's reply
        assert_eq!(l.ended(Some(1)), first, "a stale end names the old load");
        assert_eq!(l.reply(20, Some(2)), Some(second));
        assert_eq!(l.current(), first, "until the new file starts, events are the old load's");
        assert_eq!(l.started(Some(2)), second);
        assert_eq!(l.current(), second);
        assert_eq!(l.ended(Some(2)), second);
    }

    #[test]
    fn a_load_mpv_skipped_never_owns_events() {
        // two loads before mpv started either: only the second's entry ever starts
        let mut l = Loads::default();
        let a = l.next();
        l.sent(1, a);
        let b = l.next();
        l.sent(2, b);
        l.reply(1, Some(5));
        l.reply(2, Some(6));
        assert_eq!(l.ended(Some(5)), a, "the replaced entry's end is the first load's");
        assert_eq!(l.started(Some(6)), b);
    }

    #[test]
    fn unknown_entries_fall_back_to_the_latest_load() {
        let mut l = Loads::default();
        assert_eq!(l.current(), 0);
        let a = l.next();
        l.sent(1, a);
        assert_eq!(l.started(None), a, "old libmpv: no entry ids");
        assert_eq!(l.ended(None), a);
        // other commands are not loads
        assert_eq!(l.reply(99, None), None);
    }
}
