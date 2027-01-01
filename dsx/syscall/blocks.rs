//! Where in a compartment the host's memory is that a guest process has pages of.
//!
//! The host's memory is attached in blocks, and the process's page tables lead to the pages in
//! them ([`crate::tables`]). A block is there from the first page the process has in it until
//! the host lets go of the memory, so a process has far fewer blocks than pages, and what the
//! hypervisor does for each stays cheap. The code reaches no more of a block than the pages the
//! tables lead to.

use std::collections::BTreeMap;

/// The most a block holds.
pub const BLOCK: u64 = 2 << 20;
/// The shortest place. The places of blocks shorter than [`BLOCK`] lie close together, those of
/// one length in a row: the hypervisor's own tables have a page for each 2 MiB of the compartment
/// that anything is in.
const SMALL: u64 = 64 << 10;
/// How many lengths a place has: each twice the one before, from [`SMALL`] to [`BLOCK`].
const LENGTHS: usize = (BLOCK / SMALL).ilog2() as usize + 1;

/// Which of the lengths the place of a block of `len` bytes has.
fn length_of(len: u64) -> usize {
    len.div_ceil(SMALL).next_power_of_two().ilog2() as usize
}

/// The blocks of one compartment.
pub struct Blocks {
    /// Where each is and its length, by the memory it is of and its number in that. An
    /// ordered map: one that hashes would have every guest process ask the host for a random
    /// number, from a library that not every version of Windows loads for a compartment.
    places: BTreeMap<(usize, u64), (u64, u64)>,
    /// The places with no block that no processor remembers, by their length.
    free: [Vec<u64>; LENGTHS],
    /// What blocks gave up and a processor may still remember the way to, with its length.
    left: Vec<(u64, u64)>,
    /// The lowest place that no block had yet, and the end of the last one.
    next: u64,
    end: u64,
}

impl Blocks {
    /// No blocks yet, and room for them from `from` to `end`.
    pub fn new(from: u64, end: u64) -> Self {
        debug_assert!(from % BLOCK == 0);
        Self {
            places: BTreeMap::new(),
            free: Default::default(),
            left: Vec::new(),
            next: from,
            end: end - end % BLOCK,
        }
    }

    /// Where block `index` of the memory at `base` is, and whether it is new there: the caller
    /// then attaches its `len` bytes. `None` when there is no room left.
    pub fn place(&mut self, base: usize, index: u64, len: u64) -> Option<(u64, bool)> {
        if let Some(&(at, there)) = self.places.get(&(base, index)) {
            debug_assert_eq!(there, len, "the memory was not released");
            return Some((at, false));
        }
        let at = self.free_place(length_of(len))?;
        self.places.insert((base, index), (at, len));
        Some((at, true))
    }

    fn free_place(&mut self, length: usize) -> Option<u64> {
        if let Some(at) = self.free[length].pop() {
            return Some(at);
        }
        if length == LENGTHS - 1 {
            let at = self.next;
            (at < self.end).then(|| self.next += BLOCK)?;
            return Some(at);
        }
        let at = self.free_place(LENGTHS - 1)?;
        let len = SMALL << length;
        let places = (0..BLOCK / len).rev();
        self.free[length].extend(places.map(|place| at + place * len));
        self.free[length].pop()
    }

    /// The first `count` blocks of the memory at `base` are not there any more: where those that
    /// were are, and the length of each, for the caller to detach.
    pub fn release(&mut self, base: usize, count: u64) -> Vec<(u64, u64)> {
        // The memory may be as long as the kernel's, with a few blocks there.
        let there: Vec<u64> = (self.places.range((base, 0)..(base, count)))
            .map(|(&(_, index), _)| index)
            .collect();
        let released: Vec<(u64, u64)> = (there.into_iter())
            .filter_map(|index| self.places.remove(&(base, index)))
            .collect();
        self.left.extend(&released);
        released
    }

    /// How many blocks of the memory at `base` are there.
    pub fn count(&self, base: usize) -> usize {
        self.places.range((base, 0)..=(base, u64::MAX)).count()
    }

    /// No processor remembers the way to what was released before.
    pub fn forgotten(&mut self) {
        for (at, len) in self.left.drain(..) {
            self.free[length_of(len)].push(at);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FROM: u64 = 1 << 30;

    #[test]
    fn fr52_a_place_is_another_blocks_only_once_the_first_is_forgotten() {
        let mut blocks = Blocks::new(FROM, FROM + 2 * BLOCK);
        let (first, new) = blocks.place(0x1000, 3, BLOCK).unwrap();
        assert!(new);
        assert_eq!(blocks.place(0x1000, 3, BLOCK), Some((first, false)));
        let (second, new) = blocks.place(0x1000, 4, BLOCK).unwrap();
        assert!(new && second != first);
        assert_eq!(blocks.place(0x2000, 0, BLOCK), None, "there is no room");
        assert_eq!(blocks.release(0x1000, 4), [(first, BLOCK)]);
        assert_eq!(blocks.place(0x2000, 0, BLOCK), None);
        blocks.forgotten();
        assert_eq!(blocks.place(0x2000, 0, BLOCK), Some((first, true)));
    }

    #[test]
    fn nfr1_small_blocks_share_what_the_hypervisor_keeps_for_a_large_one() {
        let mut blocks = Blocks::new(FROM, FROM + 2 * BLOCK);
        for n in 0..32 {
            let (at, _) = blocks.place(n, 0, SMALL).unwrap();
            assert_eq!(at / BLOCK, FROM / BLOCK);
        }
        for n in 32..64 {
            assert!(blocks.place(n, 0, SMALL).is_some());
        }
        assert_eq!(blocks.place(64, 0, SMALL), None);
        assert_eq!(blocks.release(1, 1), [(FROM + SMALL, SMALL)]);
        blocks.forgotten();
        assert_eq!(blocks.place(64, 0, SMALL), Some((FROM + SMALL, true)));
    }

    #[test]
    fn nfr1_blocks_of_every_length_share_what_the_hypervisor_keeps_for_a_large_one() {
        let mut blocks = Blocks::new(FROM, FROM + 2 * BLOCK);
        // Those that end early have a place of the next length, and none reaches another's.
        let lengths = [4 * SMALL, 3 * SMALL + 1, 4 * SMALL - 1, 2 * SMALL + 1];
        let mut last = FROM - 4 * SMALL;
        for (n, len) in lengths.into_iter().cycle().take(8).enumerate() {
            let (at, _) = blocks.place(n, 0, len).unwrap();
            assert_eq!((at / BLOCK, at), (FROM / BLOCK, last + 4 * SMALL));
            last = at;
        }
        let (other, _) = blocks.place(8, 0, SMALL).unwrap();
        assert_eq!(other, FROM + BLOCK);
        assert_eq!(blocks.place(9, 0, 4 * SMALL), None);
        assert_eq!(
            blocks.release(3, 1),
            [(FROM + 12 * SMALL, 2 * SMALL + 1)],
            "as long as it was"
        );
        blocks.forgotten();
        assert_eq!(
            blocks.place(9, 0, 4 * SMALL),
            Some((FROM + 12 * SMALL, true))
        );
    }
}
