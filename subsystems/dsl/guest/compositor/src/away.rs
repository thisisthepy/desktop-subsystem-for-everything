//! Which apps the user sees no window of. The kernel hears it once for each change, and the host gives
//! such an app's process a lower priority until a window of it is seen again. An app with no window at
//! all is no such app: it may be about to open one, or never have any.

use std::collections::{BTreeMap, BTreeSet};

/// The processes that the kernel was told are away.
#[derive(Default)]
pub struct Away(BTreeSet<u32>);

impl Away {
    /// `windows` are all windows there are: the process of each, 0 for one that is not known, and whether
    /// it is hidden. Gives each process that changed, with whether it is away now.
    pub fn now(&mut self, windows: impl IntoIterator<Item = (u32, bool)>) -> Vec<(u32, bool)> {
        let mut hidden = BTreeMap::new();
        for (process, is_hidden) in windows {
            if process != 0 {
                *hidden.entry(process).or_insert(true) &= is_hidden;
            }
        }
        let away: BTreeSet<u32> = (hidden.into_iter())
            .filter_map(|(process, all)| all.then_some(process))
            .collect();
        let back = self.0.difference(&away).map(|process| (*process, false));
        let gone = away.difference(&self.0).map(|process| (*process, true));
        let changed = back.chain(gone).collect();
        self.0 = away;
        changed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn x_fr17_an_app_is_away_while_none_of_its_windows_is_seen_and_that_is_said_once() {
        let mut away = Away::default();
        assert_eq!(away.now([(7, false), (7, true), (8, false)]), []);
        assert_eq!(away.now([(7, true), (7, true), (8, false)]), [(7, true)]);
        assert_eq!(away.now([(7, true), (7, true), (8, false)]), []);
        assert_eq!(
            away.now([(7, true), (7, false), (8, true)]),
            [(7, false), (8, true)]
        );
        // Its last window closed, and it goes on without one.
        assert_eq!(away.now([(7, false)]), [(8, false)]);
        // An app of X11 may not say whose its window is.
        assert_eq!(away.now([(0, true), (7, false)]), []);
    }
}
