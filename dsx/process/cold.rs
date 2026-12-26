//! Which processes' own memory the host is asked to put away as the guest comes to rest, and how
//! much of it at once.
//!
//! What a process at rest does not touch stays in the computer's memory for as long as the host has
//! enough of it. Asked to, a host packs such pages, and a page is there again when the process
//! touches it. A host may write them to its disk instead and does not say which it did, so all that is
//! asked for counts as written: there is a most for one rest and for a day.

use crate::priority::State;
use std::collections::VecDeque;
use std::time::{Duration, Instant};

/// The most for one rest, in bytes.
const AT_ONCE: u64 = 32 << 20;
/// The most in any 24 hours.
const IN_A_DAY: u64 = 512 << 20;
const DAY: Duration = Duration::from_secs(24 * 60 * 60);

/// What is known of a process as the guest comes to rest.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Known {
    /// The guest's own manager of its programs says what it is to the user.
    Said(State),
    /// Nobody says it in this guest, whose programs are all alike: whether it ran since the rest before
    /// this one. Such a guest comes to rest when no window of it is open and no terminal.
    Ran(bool),
}

/// Whether the memory of such a process may go. While the guest `sounds`, that of no app does, whichever of
/// them is heard, and in a guest that does not tell them apart that of no process.
pub(crate) fn may_go(known: Known, sounds: bool) -> bool {
    match known {
        Known::Said(State::Front) => false,
        Known::Said(State::Unseen) => true,
        Known::Said(State::Background | State::Cached) => !sounds,
        Known::Ran(ran) => !ran && !sounds,
    }
}

/// What was asked for in the last day, oldest first.
#[derive(Default)]
pub(crate) struct Budget(VecDeque<(Instant, u64)>);

impl Budget {
    /// How many bytes the rest at `now` may still ask for.
    pub(crate) fn left(&mut self, now: Instant) -> u64 {
        while (self.0.front()).is_some_and(|&(at, _)| now.duration_since(at) >= DAY) {
            self.0.pop_front();
        }
        let gone: u64 = self.0.iter().map(|&(_, bytes)| bytes).sum();
        IN_A_DAY.saturating_sub(gone).min(AT_ONCE)
    }

    /// The rest at `now` asked for `bytes`.
    pub(crate) fn spent(&mut self, now: Instant, bytes: u64) {
        if bytes != 0 {
            self.0.push_back((now, bytes));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nfr1_what_the_user_sees_or_hears_keeps_its_memory() {
        for sounds in [false, true] {
            assert!(!may_go(Known::Said(State::Front), sounds));
            assert!(may_go(Known::Said(State::Unseen), sounds));
            assert_eq!(may_go(Known::Said(State::Background), sounds), !sounds);
            assert_eq!(may_go(Known::Said(State::Cached), sounds), !sounds);
            assert!(!may_go(Known::Ran(true), sounds));
            assert_eq!(may_go(Known::Ran(false), sounds), !sounds);
        }
    }

    #[test]
    fn nfr1_no_day_has_more_memory_put_away_than_a_disk_is_to_take() {
        let began = Instant::now();
        let mut budget = Budget::default();
        let mut gone = 0;
        for minute in 0..60 {
            let now = began + Duration::from_secs(60 * minute);
            let left = budget.left(now);
            assert!(left <= AT_ONCE);
            budget.spent(now, left);
            gone += left;
        }
        assert_eq!(gone, IN_A_DAY);
        assert_eq!(budget.left(began + DAY - Duration::from_secs(1)), 0);
        // Only what went a day ago or longer is to be had again.
        assert_eq!(budget.left(began + DAY), AT_ONCE);
        budget.spent(began + DAY, AT_ONCE);
        assert_eq!(budget.left(began + DAY), 0);
    }
}
