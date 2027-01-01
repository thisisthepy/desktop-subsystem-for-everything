//! Which pieces of the kernel's memory one process was given, as the kernel's side keeps it.
//!
//! The process says which pieces it has no page of any more, and only the kernel's side knows
//! whether a change it queued since reaches one of them: a piece is taken back when neither has a
//! use for it.
//!
//! Most of them are pieces that the kernel's code uses in the process's compartment: nearly all that
//! the kernel has in use, once for each process, and they stay whatever the process says. Of those
//! only the number is kept, side by side for neighbours.

use dsx_memory::VIEW;
use std::collections::BTreeMap;

/// A piece that the process was given, and that the kernel's code there does not use.
struct Given {
    /// Its number in the kernel's process ([`dsx_memory::Pool::piece`]).
    made: u64,
    /// The number of the last change in the process's queue that reaches the piece.
    named: u64,
    /// How often the piece is held for the process ([`Pieces::hold`]).
    held: u32,
    /// The process said that it is done with the piece, after the change numbered `named`.
    idle: bool,
}

impl Given {
    fn new(made: u64) -> Self {
        Self {
            made,
            named: 0,
            held: 0,
            idle: false,
        }
    }
}

/// How many neighbours are together in [`Kept`].
const TOGETHER: u64 = 16;

/// The numbers of the pieces in one [`TOGETHER`] of places, and in which of them there is one.
#[derive(Default)]
struct Group {
    has: u16,
    made: [u64; TOGETHER as usize],
}

/// The pieces that the kernel's code uses in the process's compartment ([`Pieces::keep`]): the groups
/// that have any, in order.
#[derive(Default)]
struct Kept(Vec<(u64, Box<Group>)>);

impl Kept {
    /// Which group a piece is in, and which of it.
    fn place(at: u64) -> (u64, usize) {
        let piece = at / VIEW;
        (piece / TOGETHER, (piece % TOGETHER) as usize)
    }

    fn find(&self, group: u64) -> Result<usize, usize> {
        self.0.binary_search_by_key(&group, |&(number, _)| number)
    }

    fn get(&self, at: u64) -> Option<u64> {
        let (group, within) = Self::place(at);
        let group = &self.0[self.find(group).ok()?].1;
        (group.has >> within & 1 != 0).then(|| group.made[within])
    }

    fn put(&mut self, at: u64, made: u64) {
        let (group, within) = Self::place(at);
        let place = self.find(group).unwrap_or_else(|place| {
            self.0.insert(place, (group, Box::default()));
            place
        });
        let group = &mut self.0[place].1;
        group.has |= 1 << within;
        group.made[within] = made;
    }

    fn remove(&mut self, at: u64) {
        let (group, within) = Self::place(at);
        let Ok(place) = self.find(group) else {
            return;
        };
        let group = &mut self.0[place].1;
        group.has &= !(1 << within);
        if group.has == 0 {
            self.0.remove(place);
        }
    }

    fn all(&self) -> impl Iterator<Item = u64> + '_ {
        self.0.iter().flat_map(|(number, group)| {
            (0..TOGETHER)
                .filter(|within| group.has >> within & 1 != 0)
                .map(move |within| (number * TOGETHER + within) * VIEW)
        })
    }
}

/// The pieces a process has, by where each is. One is in one of the two.
#[derive(Default)]
pub(crate) struct Pieces {
    given: BTreeMap<u64, Given>,
    kept: Kept,
}

impl Pieces {
    /// The process has the piece numbered `made` at `at` from now on, and no other there.
    pub(crate) fn give(&mut self, at: u64, made: u64) {
        self.kept.remove(at);
        self.given.insert(at, Given::new(made));
    }

    /// The number of the piece the process has at `at`.
    pub(crate) fn made(&self, at: u64) -> Option<u64> {
        let given = self.given.get(&at).map(|given| given.made);
        given.or_else(|| self.kept.get(at))
    }

    /// Where each piece is.
    pub(crate) fn all(&self) -> Vec<u64> {
        let mut all: Vec<u64> = self.given.keys().copied().chain(self.kept.all()).collect();
        all.sort_unstable();
        all
    }

    /// Forgets the piece at `at`, whatever it is.
    pub(crate) fn forget(&mut self, at: u64) {
        if self.given.remove(&at).is_none() {
            self.kept.remove(at);
        }
    }

    /// Forgets the piece at `at` if it is the one numbered `made`, and says whether it was.
    pub(crate) fn gone(&mut self, at: u64, made: u64) -> bool {
        let was = self.made(at) == Some(made);
        if was {
            self.forget(at);
        }
        was
    }

    /// Keeps that the change numbered `number` of the process's queue reaches the piece at `at`.
    pub(crate) fn name(&mut self, at: u64, number: u64) {
        if let Some(given) = self.given.get_mut(&at) {
            given.named = number;
            given.idle = false;
        }
    }

    /// Keeps the piece at `at` with the process, whatever the process says of it, until
    /// [`Pieces::release`] was called as often.
    pub(crate) fn hold(&mut self, at: u64) {
        if let Some(given) = self.given.get_mut(&at) {
            given.held += 1;
        }
    }

    /// Keeps the piece at `at` with the process until it is another one or gone, whatever the process
    /// says of it and whatever program it goes on with: the kernel's code runs in its compartment with
    /// every one of them, and uses the same memory. So nobody asks any more which changes reach it, nor
    /// who holds it.
    pub(crate) fn keep(&mut self, at: u64) {
        if let Some(given) = self.given.remove(&at) {
            self.kept.put(at, given.made);
        }
    }

    /// Undoes one [`Pieces::hold`]. Forgets the piece when the process said meanwhile that it is
    /// done with it, and says whether it did.
    pub(crate) fn release(&mut self, at: u64) -> bool {
        let Some(given) = self.given.get_mut(&at) else {
            return false;
        };
        given.held = given.held.saturating_sub(1);
        let done = given.held == 0 && given.idle;
        if done {
            self.forget(at);
        }
        done
    }

    /// The process says that it had no page of the piece at `at` when it had applied `applied`
    /// changes. Forgets the piece, unless a later change names it or it is held, and says whether
    /// it did.
    pub(crate) fn idle(&mut self, at: u64, applied: u64) -> bool {
        let Some(given) = self.given.get_mut(&at) else {
            return false;
        };
        if given.named > applied {
            return false;
        }
        given.idle = true;
        let done = given.held == 0;
        if done {
            self.forget(at);
        }
        done
    }

    /// The process has nothing of the program's any more, and let go of the pieces at `went`. All that it
    /// still has is for the kernel's code, with whatever program comes next ([`Pieces::keep`]).
    #[cfg_attr(not(windows), allow(dead_code))]
    pub(crate) fn empty(&mut self, went: &[u64]) {
        went.iter().for_each(|&at| self.forget(at));
        for (at, given) in std::mem::take(&mut self.given) {
            self.kept.put(at, given.made);
        }
    }

    /// Forgets the pieces that are not the ones there now, whose numbers `now` says, and returns where they
    /// were: what the kernel freed while the process heard of nothing.
    #[cfg_attr(not(windows), allow(dead_code))]
    pub(crate) fn drop_old(&mut self, now: impl Fn(u64) -> Option<u64>) -> Vec<u64> {
        let mut old = self.all();
        old.retain(|&at| self.made(at) != now(at));
        old.iter().for_each(|&at| self.forget(at));
        old
    }

    /// The process reads another queue from now on, whose changes are counted from the first. It
    /// says anew which pieces it has no page of, and never the one it reads the queue in.
    pub(crate) fn renew(&mut self) {
        for given in self.given.values_mut() {
            *given = Given::new(given.made);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nfr1_a_piece_is_taken_back_only_when_no_later_change_reaches_it() {
        let mut pieces = Pieces::default();
        pieces.give(0, 7);
        pieces.name(0, 5);
        assert!(!pieces.idle(0, 4), "change 5 maps a page of it");
        assert_eq!(pieces.made(0), Some(7));
        assert!(pieces.idle(0, 5));
        assert_eq!(pieces.made(0), None);
        assert!(!pieces.idle(0, 5), "the process has none there");
    }

    #[test]
    fn nfr1_a_held_piece_is_taken_back_once_nobody_holds_it() {
        let mut pieces = Pieces::default();
        pieces.give(0, 7);
        pieces.hold(0);
        pieces.hold(0);
        assert!(!pieces.idle(0, 9));
        assert!(!pieces.release(0));
        assert!(pieces.release(0), "the process was done with it before");

        pieces.give(0, 8);
        pieces.hold(0);
        assert!(!pieces.idle(0, 9));
        pieces.name(0, 10);
        assert!(!pieces.release(0), "a change since maps a page of it");
        assert!(pieces.idle(0, 10));
    }

    #[test]
    fn nfr1_another_queue_counts_its_changes_from_the_first() {
        let mut pieces = Pieces::default();
        pieces.give(0, 7);
        pieces.name(0, 500);
        pieces.renew();
        assert!(pieces.idle(0, 0));
    }

    #[test]
    fn x_fr33_a_piece_the_kernels_code_uses_stays_with_the_next_program_until_it_is_gone() {
        let mut pieces = Pieces::default();
        for at in [0, VIEW] {
            pieces.give(at, 7);
            pieces.hold(at);
        }
        pieces.keep(0);
        pieces.renew();
        assert!(!pieces.idle(0, 0));
        assert!(pieces.idle(VIEW, 0), "it was for the last program alone");
        pieces.hold(0);
        assert!(!pieces.release(0));
        assert_eq!(pieces.made(0), Some(7));
        assert!(pieces.gone(0, 7), "the kernel freed it");
        // What comes there next is not the one that was used.
        pieces.give(0, 8);
        assert!(pieces.idle(0, 0));
    }

    #[test]
    fn x_fr23_an_empty_process_has_what_the_kernels_code_uses_until_the_kernel_frees_it() {
        let mut pieces = Pieces::default();
        for at in [0, VIEW, 2 * VIEW, 3 * VIEW] {
            pieces.give(at, 7);
            pieces.keep(at);
        }
        // One that the program had pages of, and one that is given for the kernel's code only now.
        pieces.give(4 * VIEW, 7);
        pieces.give(5 * VIEW, 7);
        pieces.hold(5 * VIEW);
        // What the process says of pieces that it never had changes nothing.
        pieces.empty(&[VIEW, 4 * VIEW, 9 * VIEW]);
        assert_eq!(pieces.all(), [0, 2 * VIEW, 3 * VIEW, 5 * VIEW]);
        assert!(!pieces.idle(5 * VIEW, 0));
        // The kernel freed one and has none there, and another one where the last is.
        let now = |at| match at {
            0 | VIEW => Some(7),
            at if at == 2 * VIEW => None,
            _ => Some(if at == 3 * VIEW { 8 } else { 7 }),
        };
        assert_eq!(pieces.drop_old(now), [2 * VIEW, 3 * VIEW]);
        assert_eq!(pieces.all(), [0, 5 * VIEW]);
        assert_eq!(pieces.drop_old(now), []);
    }

    #[test]
    fn nfr1_what_the_kernels_code_uses_is_as_it_was_given_in_little_memory() {
        let mut pieces = Pieces::default();
        // Every second piece is the kernel's own, as between the memory of programs.
        let all: Vec<u64> = (0..4096).map(|piece| piece * VIEW).collect();
        for &at in all.iter().rev() {
            pieces.give(at, at + 3);
            if at / VIEW % 2 == 0 {
                pieces.keep(at);
            }
        }
        assert_eq!(pieces.all(), all);
        assert!(all.iter().all(|&at| pieces.made(at) == Some(at + 3)));
        // Of 2048 there is no more than 24 bytes for each, and what finds them.
        let groups = pieces.kept.0.len();
        assert_eq!(groups, 4096 / TOGETHER as usize);
        assert!(groups * (size_of::<Group>() + size_of::<(u64, Box<Group>)>()) <= 2048 * 24);

        // Another one in the same place is not the kernel's until it is used too.
        pieces.give(0, 9);
        assert_eq!(pieces.made(0), Some(9));
        assert!(pieces.idle(0, 0));
        assert_eq!(pieces.made(0), None);
        for &at in &all[1..] {
            assert!(!pieces.gone(at, at + 4), "another one is there by now");
            assert!(pieces.gone(at, at + 3));
        }
        assert_eq!(pieces.all(), []);
        assert!(pieces.kept.0.is_empty(), "nothing is left of the groups");
    }
}
