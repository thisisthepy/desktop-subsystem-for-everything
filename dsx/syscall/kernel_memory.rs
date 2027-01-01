//! The memory of the guest's kernel in one compartment: which of its pieces are attached, and the slots
//! of the threads whose calls go to its code there. The same on every processor.

use crate::door::Slot;
use crate::inside::{Cost, Inside, PIECE, SLOTS};
use crate::pages::Pages;
use crate::partition::{Compartment, Error, Hypervisor};
use dsx_memory::Memory;
use std::collections::{btree_map::Entry, BTreeMap};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard};

/// What attaching the kernel's memory fails with when the compartment has no place for it.
pub(crate) const NO_PLACE: Error = Error {
    call: "attaching the kernel's memory where it has no place",
    code: 0,
};

/// A part of the kernel's memory that is attached.
#[derive(Clone, Copy)]
struct Attached {
    /// Where this process has it, and how long it is.
    at: u64,
    len: u64,
    /// Whether it is addresses that pieces come to and go from
    /// ([`KernelMemory::attach_around`]).
    addresses: bool,
}

pub(crate) struct KernelMemory {
    /// Where the kernel is in the compartment.
    pub(crate) inside: Inside,
    // The slots of the threads, a page of the host's for as many as it holds, made when the first of
    // them needs it.
    slots: Mutex<BTreeMap<usize, Pages>>,
    // What of the kernel's memory is attached, by where each part begins in it.
    pieces: Mutex<BTreeMap<u64, Attached>>,
    // The host refused addresses that have no memory yet: each piece is attached by itself.
    piecewise: AtomicBool,
    // Where this process has the kernel's memory, once it said that all its addresses are for that alone
    // ([`KernelMemory::shares`]). 0 before.
    shared: AtomicU64,
}

/// The runs of bits that are set in `pages`: the first of each, and how many there are.
fn runs(pages: u16) -> impl Iterator<Item = (u64, u64)> {
    let mut left = u32::from(pages);
    std::iter::from_fn(move || {
        (left != 0).then(|| {
            let first = left.trailing_zeros();
            let count = (left >> first).trailing_ones();
            left &= !(((1u32 << count) - 1) << first);
            (first.into(), count.into())
        })
    })
}

impl KernelMemory {
    pub(crate) fn new(inside: Inside) -> Self {
        KernelMemory {
            inside,
            slots: Mutex::default(),
            pieces: Mutex::default(),
            piecewise: AtomicBool::new(false),
            shared: AtomicU64::new(0),
        }
    }

    fn pieces(&self) -> MutexGuard<'_, BTreeMap<u64, Attached>> {
        self.pieces.lock().unwrap_or_else(|held| held.into_inner())
    }

    /// Attaches `len` bytes at `memory` to `host` as the kernel's own from byte `from` of its memory on,
    /// in whole pieces ([`PIECE`]). What holds code or read-only data is given for reading alone.
    ///
    /// # Safety
    /// `memory` stays valid until it is detached or the compartment is dropped.
    pub(crate) unsafe fn attach<H: Hypervisor>(
        &self,
        host: &Compartment<H>,
        from: u64,
        memory: *mut u8,
        len: usize,
    ) -> Result<(), Error> {
        let at = self.inside.place(from, len as u64).ok_or(NO_PLACE)?;
        let write = !self.inside.is_constant(from, len as u64);
        let mut pieces = self.pieces();
        // SAFETY: the caller's contract is this method's own.
        unsafe { host.attach(at, memory, len, write)? };
        let attached = Attached {
            at: memory as u64,
            len: len as u64,
            addresses: false,
        };
        pieces.insert(from, attached);
        Ok(())
    }

    /// Attaches the piece from byte `from` of the kernel's memory, which this process has at `base`, and
    /// with it the addresses of the others near it that are data too, where the host takes addresses.
    ///
    /// # Safety
    /// The addresses of the kernel's memory from `base` on are reserved for it until the compartment is
    /// dropped: also while nothing is there, they are nobody else's.
    #[cfg_attr(target_os = "macos", allow(dead_code))]
    pub(crate) unsafe fn attach_around<H: Hypervisor>(
        &self,
        host: &Compartment<H>,
        from: u64,
        base: *mut u8,
    ) -> Result<(), Error> {
        let mut pieces = self.pieces();
        // SAFETY: the caller's contract is this method's own.
        if unsafe { self.attach_addresses(host, &mut pieces, from, base) }? {
            return Ok(());
        }
        drop(pieces);
        // SAFETY: as above.
        unsafe { self.attach(host, from, base.wrapping_add(from as usize), PIECE as usize) }
    }

    /// Attaches the addresses near the piece from byte `from`, its own among them. `false` where that piece
    /// is one that is attached by itself.
    ///
    /// # Safety
    /// As for [`KernelMemory::attach_around`].
    unsafe fn attach_addresses<H: Hypervisor>(
        &self,
        host: &Compartment<H>,
        pieces: &mut BTreeMap<u64, Attached>,
        from: u64,
        base: *mut u8,
    ) -> Result<bool, Error> {
        let all = self.inside.around(from).ok_or(NO_PLACE)?;
        let len = all.end - all.start;
        if len == PIECE || self.piecewise.load(Ordering::Relaxed) {
            return Ok(false);
        }
        let at = self.inside.place(all.start, len).ok_or(NO_PLACE)?;
        let memory = base.wrapping_add(all.start as usize);
        // SAFETY: the caller's contract is this method's own.
        if unsafe { host.attach_addresses(at, memory, len as usize) }.is_err() {
            self.piecewise.store(true, Ordering::Relaxed);
            return Ok(false);
        }
        let attached = Attached {
            at: memory as u64,
            len,
            addresses: true,
        };
        pieces.insert(all.start, attached);
        Ok(true)
    }

    /// Has the program's pages of the kernel's memory be led to where that is in the compartment
    /// ([`KernelMemory::there`]). This process has it from `base` on.
    ///
    /// # Safety
    /// As for [`KernelMemory::attach_around`], from now on.
    pub(crate) unsafe fn shares(&self, base: *mut u8) {
        self.shared.store(base as u64, Ordering::Release);
    }

    /// Where the `len` bytes at `at` of `memory` are in the compartment as a part of the kernel's memory,
    /// whose addresses are attached for it if they are not yet. `None` for what is not of the kernel's
    /// memory, and for what of it is attached by itself: a program has that at a place of its own.
    ///
    /// The host looks at each piece it has for every further one, and each takes it a call as it comes and
    /// one as it goes. With this a page of the kernel's takes neither: most of the addresses are attached
    /// for the kernel's code already.
    pub(crate) fn there<H: Hypervisor>(
        &self,
        host: &Compartment<H>,
        memory: Memory,
        at: u64,
        len: u64,
    ) -> Option<u64> {
        let base = self.shared.load(Ordering::Acquire);
        if base == 0 || !memory.write || len == 0 {
            return None;
        }
        let from = (memory.base as u64).checked_sub(base)?.checked_add(at)?;
        let piece = from - from % PIECE;
        let place = self.inside.place(piece, PIECE)? + from % PIECE;
        let mut pieces = self.pieces();
        let holds = |pieces: &BTreeMap<u64, Attached>| {
            let (start, near) = pieces.range(..=piece).next_back()?;
            (piece - start < near.len).then_some((near.addresses, start + near.len))
        };
        if holds(&pieces).is_none() {
            // SAFETY: what [`KernelMemory::shares`] was promised.
            unsafe { self.attach_addresses(host, &mut pieces, piece, base as *mut u8) }.ok()?;
        }
        match holds(&pieces)? {
            (true, end) if from + len <= end => Some(place),
            _ => None,
        }
    }

    /// Has the compartment take up the pages of `pieces` that each names, a bit for each, the first in the
    /// lowest. Those that are not attached, and code and constants, are left out.
    #[cfg_attr(target_os = "macos", allow(dead_code))]
    pub(crate) fn take_up<H: Hypervisor>(&self, host: &Compartment<H>, pieces: &[(u64, u16)]) {
        const PAGE: u64 = PIECE / 16;
        let mut ranges = Vec::new();
        for &(from, pages) in pieces {
            let at = self.inside.place(from, PIECE);
            let Some(at) = at.filter(|_| self.has(from) && !self.inside.is_constant(from, PIECE))
            else {
                continue;
            };
            ranges.extend(runs(pages).map(|(first, count)| (at + first * PAGE, count * PAGE)));
        }
        host.take_up_now(&ranges);
    }

    /// Whether the piece of the kernel's memory from byte `from` on is attached, or its addresses are.
    pub(crate) fn has(&self, from: u64) -> bool {
        (self.pieces().range(..=from).next_back())
            .is_some_and(|(start, attached)| from - start < attached.len)
    }

    /// Takes away what one [`KernelMemory::attach`] attached from byte `from` on.
    pub(crate) fn detach<H: Hypervisor>(
        &self,
        host: &Compartment<H>,
        from: u64,
        len: usize,
    ) -> Result<(), Error> {
        let at = self.inside.place(from, len as u64).ok_or(NO_PLACE)?;
        let mut pieces = self.pieces();
        host.detach(at, len as u64)?;
        pieces.remove(&from);
        Ok(())
    }

    /// Takes away every piece of the kernel's that is in `memory`, which is to go. Addresses that were
    /// attached with others stay, and the kernel's code has the piece until its memory goes from them.
    pub(crate) fn let_go_of<H: Hypervisor>(
        &self,
        host: &Compartment<H>,
        memory: Memory,
    ) -> Result<(), Error> {
        let (first, end) = (memory.base as u64, memory.base as u64 + memory.len);
        let gone: Vec<(u64, u64)> = (self.pieces().iter())
            .filter(|(_, it)| match it.addresses {
                true => first <= it.at && it.at + it.len <= end,
                false => it.at < end && first < it.at + it.len,
            })
            .map(|(&from, it)| (from, it.len))
            .collect();
        for (from, len) in gone {
            self.detach(host, from, len as usize)?;
        }
        Ok(())
    }

    /// What the kernel's memory costs `host` now.
    pub(crate) fn cost<H: Hypervisor>(&self, host: &Compartment<H>) -> Cost {
        let attached = host.attached_from(self.inside.at());
        self.inside.cost(attached.into_iter())
    }

    /// The first byte of the piece of the kernel's memory that has its place at `at` of the compartment.
    /// `None` for what is not the kernel's.
    pub(crate) fn piece_at(&self, at: u64) -> Option<u64> {
        self.inside.has(at).then(|| {
            let from = self.inside.byte_at(at);
            from - from % PIECE
        })
    }

    /// Nothing is left in the slots of any thread but the one in `place`. No other thread is there.
    #[cfg_attr(not(windows), allow(dead_code))]
    pub(crate) fn blank_slots(&self, place: usize) {
        let slots = self.slots.lock().unwrap_or_else(|held| held.into_inner());
        for (page, pages) in slots.iter() {
            let in_page = pages.len() / size_of::<Slot>();
            for at in (0..in_page).filter(|at| page * in_page + at != place) {
                // SAFETY: the page holds that many slots, and none is a thread's.
                unsafe { (pages.start.cast::<Slot>().add(at)).write_volatile(Slot::default()) };
            }
        }
    }

    /// The slot of the thread in `place`. It is there as long as this is, and so as `host`.
    pub(crate) fn slot<H: Hypervisor>(
        &self,
        host: &Compartment<H>,
        place: usize,
    ) -> Result<*mut Slot, Error> {
        let in_page = H::GRAIN as usize / size_of::<Slot>();
        let mut slots = self.slots.lock().unwrap_or_else(|held| held.into_inner());
        let page = place / in_page;
        let pages = match slots.entry(page) {
            Entry::Occupied(there) => there.into_mut(),
            Entry::Vacant(room) => {
                let pages = Pages::new(H::GRAIN as usize);
                let at = SLOTS + page as u64 * H::GRAIN;
                // SAFETY: the compartment keeps the page for longer than its host's part.
                unsafe { host.attach(at, pages.start, pages.len(), true)? };
                // The processor writes there what an exception broke off.
                host.on_way_to_handler(at, H::GRAIN, true);
                room.insert(pages)
            }
        };
        let slot = pages.start.cast::<Slot>();
        // SAFETY: the page holds that many slots.
        Ok(unsafe { slot.add(place % in_page) })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn x_nfr4_the_pages_that_are_there_of_a_piece_are_taken_up_run_by_run() {
        let runs = |pages| runs(pages).collect::<Vec<_>>();
        assert_eq!(runs(0), []);
        assert_eq!(runs(0xFFFF), [(0, 16)]);
        assert_eq!(runs(0b1000_0000_0110_0001), [(0, 1), (5, 2), (15, 1)]);
    }
}
