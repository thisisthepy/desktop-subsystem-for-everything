//! Pages that go back to the host together: the kernel frees a program's memory page by page, and one call
//! to the host takes as long for all the pages that lie side by side as for one.

use std::collections::BTreeMap;

/// Ranges of bytes, each by where it begins and with where it ends. No two of them touch.
#[derive(Default)]
pub(crate) struct Gone(BTreeMap<u64, u64>);

impl Gone {
    /// The `len` bytes from `at` go too, whatever of them went before.
    pub(crate) fn add(&mut self, at: u64, len: u64) {
        let (mut from, mut to) = (at, at + len);
        while let Some((&start, &end)) = self.0.range(..=to).next_back() {
            if end < from {
                break;
            }
            self.0.remove(&start);
            (from, to) = (from.min(start), to.max(end));
        }
        self.0.insert(from, to);
    }

    /// Whether any of the `len` bytes from `at` are among them.
    pub(crate) fn holds(&self, at: u64, len: u64) -> bool {
        (self.0.range(..at.saturating_add(len)).next_back()).is_some_and(|(_, &end)| end > at)
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Each range by where it begins and how long it is, in order.
    pub(crate) fn all(&self) -> impl Iterator<Item = (u64, u64)> + '_ {
        self.0.iter().map(|(&at, &end)| (at, end - at))
    }

    pub(crate) fn clear(&mut self) {
        self.0.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nfr4_ranges_that_touch_are_one_in_whatever_order_they_come() {
        let mut gone = Gone::default();
        for at in [11, 4, 6, 5, 7, 12, 9, 10, 6] {
            gone.add(at, 1);
        }
        assert_eq!(gone.all().collect::<Vec<_>>(), [(4, 4), (9, 4)]);
        for (at, len, there) in [(0, 4, false), (0, 5, true), (8, 1, false), (12, 9, true)] {
            assert_eq!(gone.holds(at, len), there, "{len} from {at}");
        }
        assert!(!gone.holds(13, 1));
        gone.add(8, 1);
        assert_eq!(gone.all().collect::<Vec<_>>(), [(4, 9)]);
        gone.add(2, 20);
        assert_eq!(gone.all().collect::<Vec<_>>(), [(2, 20)]);
        gone.clear();
        assert!(gone.is_empty() && !gone.holds(4, 1));
    }
}
