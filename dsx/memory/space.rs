//! One guest process's address space, as its host process holds it.
//!
//! The guest's kernel keeps the process's page tables, as on real hardware. They never reach a
//! processor: each entry the kernel writes becomes a [`Change`], and the guest process applies
//! the changes before its code runs again.
//!
//! An [`AddressSpace`] remembers what is there, and leaves alone what a change finds as it
//! should be: the kernel tells of whole ranges when one page in them changed, as it does of a
//! process that forked. Other threads of the process may run their code meanwhile.
//!
//! A page that only this process uses may be its own memory instead of the pool's. The kernel
//! says so when it maps the page ([`Change::MapOwn`]), has it brought into the pool before
//! anybody else reaches it ([`Change::Bring`]), and says when it is free ([`Change::Drop`]).
//! Such a page stays while it is not mapped: the kernel also unmaps a page to learn whether it
//! is used.
//!
//! What is the same on every host is here: the changes, and which ranges of the guest's
//! addresses hold what. How a host puts a page at a guest address is its own:
//!
//! - On a host with compartments (Windows), the guest's code runs in a compartment, and the
//!   process attaches its memory there ([`Attach`]): pieces of the pool it was given
//!   ([`Change::Give`], [`Change::Take`]), its own pages, and views of files.
//! - On Linux, the guest's code runs in the host process itself, at its own addresses. A page of
//!   the pool is mapped from the pool's file at the guest address, a page of the process's own
//!   is its private memory right there, and a page of a file is mapped from the file. Nothing is
//!   given or taken, and no thread has anything to forget: the host's page tables are the
//!   process's. The guest's code reaches everything in that process, so what decides is in the
//!   kernel's process, and the guest process only makes the calls ([`crate::Calls`]).

pub use crate::attach::{Attach, Memory, Step};
use crate::leaves::Leaves;
use crate::{Access, PAGE, VIEW};

#[cfg_attr(any(windows, target_os = "macos"), path = "space_compartment.rs")]
#[cfg_attr(target_os = "linux", path = "space.linux.rs")]
mod host;
pub use host::*;

/// One change the kernel makes to a process's address space.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Change {
    /// `pages` pages of the pool from `at` appear at `guest`, replacing what was there. The
    /// same change with another `access` is how a page becomes read-only or writable again.
    Map {
        guest: u64,
        pages: u64,
        at: u64,
        access: Access,
    },
    /// `pages` pages of a host file from byte `at` appear at `guest`, replacing what was there.
    /// `file` is this process's handle of the file's memory ([`crate::FileMemory`]).
    MapFile {
        guest: u64,
        pages: u64,
        file: u32,
        at: u64,
        access: Access,
    },
    /// `pages` pages appear at `guest`, replacing what was there, and are this process's own
    /// memory. `at` is where the kernel has them in the pool, whose memory they do not use. The
    /// first time, and after a [`Change::Bring`] or a [`Change::Drop`], they are zeros.
    ///
    /// `own` is where they are in the process's own memory. A host whose page is the guest's
    /// has them where the kernel has them (`own` is `at`). One whose page holds several of the
    /// guest's has them side by side in its own memory, wherever they are in the pool, so that a
    /// page of the host's holds several of them rather than one.
    MapOwn {
        guest: u64,
        pages: u64,
        at: u64,
        own: u64,
        access: Access,
    },
    /// As [`Change::MapOwn`] of new pages, which the kernel's code in the process's compartment attached
    /// itself, where the process had said that there is room ([`Change::Whole`]). All that is left is to know
    /// of them, in their turn among the changes, so nobody waits for it. Or of pages that are attached there
    /// already, which it has the program write to from now on.
    Noted {
        guest: u64,
        pages: u64,
        at: u64,
        own: u64,
        access: Access,
    },
    /// The process is to have room for the whole piece (64 KiB) of its own memory that the page at `own` is
    /// in, and to say so where that page is attached, at `guest` ([`crate::Attach::has_room`]). The kernel gives
    /// the others of the piece to nobody else. Room is what the host promises, and no memory.
    ///
    /// With `filled` the pages behind that one in the piece are to be in memory: the process touches them next, and
    /// the kernel takes the piece back with what is left of it.
    Whole {
        guest: u64,
        at: u64,
        own: u64,
        filled: bool,
    },
    /// Nothing is at `guest` for `pages` pages any more.
    Unmap { guest: u64, pages: u64 },
    /// What the process has in `pages` pages from `guest` it may not write any more. Every page
    /// stays where it is, wherever it comes from, and nothing appears where none is: it is what
    /// a fork does to its maker, told once for a range however its pages lie in the pool.
    ReadOnly { guest: u64, pages: u64 },
    /// As [`Change::ReadOnly`], which the kernel's code in the process's compartment did itself while no thread
    /// but its own was in there. All that is left is to know of it, as with [`Change::Noted`].
    Unwritten { guest: u64, pages: u64 },
    /// As [`Change::Unmap`], which the kernel's code did itself in the same way.
    Taken { guest: u64, pages: u64 },
    /// The process's own pages that the kernel has at `at` move into the pool, with what is in
    /// them. Those that are attached are at `guest`, and stay so, from the pool. The pool's
    /// pages are committed. This comes before anybody but the process uses them, and before
    /// the process ends or runs another program, which its own pages do not outlive. `own` is
    /// where they were in the process's own memory, as [`Change::MapOwn`] says.
    Bring {
        guest: u64,
        pages: u64,
        at: u64,
        own: u64,
    },
    /// The process's own pages that the kernel has at `at` are free, and what is in them is
    /// lost. They are not attached any more. `own` is where they were in its own memory.
    Drop { pages: u64, at: u64, own: u64 },
    /// The opposite of [`Change::Bring`]: the pool's pages at `at`, which this process alone
    /// uses, move into its own memory at `own`, with what is in them. Those that are attached are
    /// at `guest`, and stay so, from its own memory. The kernel does not touch the pages meanwhile.
    Home {
        guest: u64,
        pages: u64,
        at: u64,
        own: u64,
    },
    /// The process's own page that the kernel has at `at`, which is new, holds what its own page at
    /// `from` holds now. The process copies it itself, in its turn among the changes, and nobody
    /// waits for that. The page is mapped by a change after this one, if at all.
    Copy { at: u64, from: u64 },
    /// The process is given the piece of the pool that holds `at` ([`crate::Pool::piece`]):
    /// `handle` is its own handle of it, which it is to close, or on macOS the number it was sent
    /// as ([`crate::Peer::send_piece`]). It comes before any change that has the process reach a
    /// page of that piece.
    ///
    /// With `stays` the kernel's code uses it in the process's compartment, whatever the program has of it:
    /// the process does not say that it has no page there. `there` has a bit for each page of the piece, the
    /// first in the lowest, that is in memory as this is said: the process has its compartment take those up
    /// before that code touches them. It says nothing of the others, which would come to be by that.
    Give {
        at: u64,
        handle: u64,
        stays: bool,
        there: u16,
    },
    /// The process lets go of the piece of the pool that holds `at`. Nothing of it is attached
    /// any more.
    Take { at: u64 },
}

impl Change {
    /// Whether the kernel's code did it already, and it is only to be known.
    pub(crate) fn is_note(&self) -> bool {
        matches!(
            self,
            Change::Noted { .. } | Change::Unwritten { .. } | Change::Taken { .. }
        )
    }

    /// Refuses a change that is not in whole pages or names pages outside a pool of `pool_len`
    /// bytes. The kernel's process sends neither, so the queue it came from is broken and the
    /// process cannot go on.
    #[cfg_attr(target_os = "linux", allow(dead_code))]
    pub(crate) fn check(&self, pool_len: u64) {
        assert!(
            self.valid(pool_len),
            "the queue holds a change the kernel's process does not make: {self:?}"
        );
    }

    /// Whether the change is in whole pages and names only pages inside a pool of `pool_len`
    /// bytes, as every change the kernel's process sends is.
    pub(crate) fn valid(&self, pool_len: u64) -> bool {
        let in_pool = |at: u64, pages: u64| {
            let end = pages.checked_mul(PAGE).and_then(|len| at.checked_add(len));
            at % PAGE == 0 && pages > 0 && end.is_some_and(|end| end <= pool_len)
        };
        let fits = |guest: u64, pages: u64| {
            (pages.checked_mul(PAGE)).is_some_and(|len| guest.checked_add(len).is_some())
        };
        match *self {
            Change::Map {
                guest, pages, at, ..
            } => guest % PAGE == 0 && in_pool(at, pages) && fits(guest, pages),
            Change::MapFile {
                guest, pages, at, ..
            } => {
                guest % PAGE == 0
                    && at % PAGE == 0
                    && pages > 0
                    && fits(guest, pages)
                    && fits(at, pages)
            }
            Change::MapOwn {
                guest,
                pages,
                at,
                own,
                ..
            }
            | Change::Noted {
                guest,
                pages,
                at,
                own,
                ..
            }
            | Change::Bring {
                guest,
                pages,
                at,
                own,
            }
            | Change::Home {
                guest,
                pages,
                at,
                own,
            } => {
                guest % PAGE == 0 && in_pool(at, pages) && in_pool(own, pages) && fits(guest, pages)
            }
            Change::Whole { guest, at, own, .. } => {
                guest % PAGE == 0 && in_pool(at, 1) && in_pool(own, 1)
            }
            Change::Drop { pages, at, own } => in_pool(at, pages) && in_pool(own, pages),
            Change::Copy { at, from } => in_pool(at, 1) && in_pool(from, 1) && at != from,
            Change::Give { at, .. } | Change::Take { at } => at % VIEW == 0 && at < pool_len,
            Change::Unmap { guest, pages }
            | Change::ReadOnly { guest, pages }
            | Change::Unwritten { guest, pages }
            | Change::Taken { guest, pages } => {
                guest % PAGE == 0 && pages > 0 && fits(guest, pages)
            }
        }
    }
}

/// What an attached page is a page of.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Source {
    Pool,
    Own,
    File(u32),
}

/// Pages that lie together at the guest's addresses and in what they come from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Run {
    pub(crate) pages: u64,
    pub(crate) from: Source,
    pub(crate) at: u64,
    pub(crate) access: Access,
}

/// By guest address, the ranges that are attached now.
///
/// What goes through the ranges a change names is had one part at a time, each from where the
/// last ended (`*_from`), so that the caller can change the runs between two parts and nothing
/// is collected for it.
#[derive(Default)]
pub(crate) struct Runs(Leaves);

/// The most pages of a run in the map: 16 TiB of them. [`Leaves`] has 32 bits for them.
const LONGEST: u64 = u32::MAX as u64;

/// `run` from `start`, cut to the bytes from `from` to `to`, with where the part starts.
fn part_of(start: u64, run: Run, from: u64, to: u64) -> (u64, Run) {
    let part = Run {
        pages: (to - from) / PAGE,
        at: run.at + (from - start),
        ..run
    };
    (from, part)
}

/// Whether `next` at `after` goes on where `run` at `start` ends, at the guest's addresses and in
/// what both come from.
fn goes_on(start: u64, run: &Run, after: u64, next: &Run) -> bool {
    let len = run.pages * PAGE;
    start + len == after
        && (run.from, run.access) == (next.from, next.access)
        && run.at + len == next.at
        && run.pages + next.pages <= LONGEST
}

impl Runs {
    /// Writes down `run` as attached at `start`, where nothing is now.
    ///
    /// It is one run with those beside it that it goes on from, or that go on from it. The kernel
    /// maps most pages one touch at a time, and a run is memory of this process's own: with them
    /// joined it has one for each piece of what is mapped, however many touches that took.
    pub(crate) fn add(&mut self, start: u64, run: Run) {
        let mut done = 0;
        while done < run.pages {
            let pages = (run.pages - done).min(LONGEST);
            let at = run.at + done * PAGE;
            self.add_one(start + done * PAGE, Run { pages, at, ..run });
            done += pages;
        }
    }

    /// As [`Runs::add`], for a run no longer than [`LONGEST`].
    fn add_one(&mut self, mut start: u64, mut run: Run) {
        if let Some((before, was)) = self.0.floor(start) {
            if goes_on(before, &was, start, &run) {
                run = Run {
                    pages: was.pages + run.pages,
                    ..was
                };
                // It takes the place of the one before in the map.
                start = before;
            }
        }
        let end = start + run.pages * PAGE;
        if let Some((after, next)) = self.0.ceiling(end) {
            if goes_on(start, &run, after, &next) {
                self.0.remove(after);
                run.pages += next.pages;
            }
        }
        self.0.insert(start, run);
    }

    /// Forgets what is attached in `pages` pages from `guest`.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    pub(crate) fn forget_all(&mut self, guest: u64, pages: u64) {
        let mut next = guest;
        while let Some((start, piece)) = self.forget_from(guest, pages, next) {
            next = start + piece.pages * PAGE;
        }
    }

    /// Every run, by where it starts.
    pub(crate) fn all(&self) -> impl Iterator<Item = (u64, Run)> + '_ {
        self.0.all()
    }

    /// The run that holds the page at `guest`, with where it starts.
    pub(crate) fn holding(&self, guest: u64) -> Option<(u64, Run)> {
        let page = guest - guest % PAGE;
        let (start, run) = self.0.floor(page)?;
        (page < start + run.pages * PAGE).then_some((start, run))
    }

    /// Where the page at `guest` is in what it comes from, and the access, if a page is there.
    pub(crate) fn lookup(&self, guest: u64) -> Option<(u64, Access)> {
        let page = guest - guest % PAGE;
        let (start, run) = self.holding(page)?;
        Some((run.at + (page - start), run.access))
    }

    /// Where the last run before `at`, which none holds, ends, and where the first after it begins:
    /// 0 and the last address for none.
    #[cfg(target_os = "linux")]
    pub(crate) fn beside(&self, at: u64) -> (u64, u64) {
        (
            (self.0.floor(at)).map_or(0, |(start, run)| start + run.pages * PAGE),
            (self.0.ceiling(at)).map_or(u64::MAX, |(start, _)| start),
        )
    }

    /// How many runs there are.
    #[cfg_attr(target_os = "linux", allow(dead_code))]
    pub(crate) fn count(&self) -> usize {
        self.all().count()
    }

    /// How many pages are attached.
    pub(crate) fn pages(&self) -> u64 {
        self.all().map(|(_, run)| run.pages).sum()
    }

    /// The first run that is attached in the bytes from `from` to `end`, with where it starts.
    fn first_in(&self, from: u64, end: u64) -> Option<(u64, Run)> {
        if from >= end {
            return None;
        }
        if let Some((start, run)) = self.0.floor(from) {
            if start + run.pages * PAGE > from {
                return Some((start, run));
            }
        }
        let (start, run) = self.0.ceiling(from)?;
        (start < end).then_some((start, run))
    }

    /// The first part of what is attached in `pages` pages from `guest` at or after `from`,
    /// cut at the ends.
    pub(crate) fn attached_from(&self, guest: u64, pages: u64, from: u64) -> Option<(u64, Run)> {
        let end = guest + pages * PAGE;
        let from = from.max(guest);
        let (start, run) = self.first_in(from, end)?;
        Some(part_of(
            start,
            run,
            start.max(from),
            (start + run.pages * PAGE).min(end),
        ))
    }

    /// What is attached in `pages` pages from `guest`, cut at the ends.
    pub(crate) fn attached(&self, guest: u64, pages: u64) -> impl Iterator<Item = (u64, Run)> + '_ {
        let mut from = guest;
        std::iter::from_fn(move || {
            let (start, part) = self.attached_from(guest, pages, from)?;
            from = start + part.pages * PAGE;
            Some((start, part))
        })
    }

    /// The first part of `wanted` at `guest`, at or after `from`, that is not attached just so
    /// already.
    pub(crate) fn differing_from(&self, guest: u64, wanted: Run, from: u64) -> Option<(u64, Run)> {
        let end = guest + wanted.pages * PAGE;
        let mut from = from.max(guest);
        // Where the runs are looked at from: the part goes on past runs that differ, and ends
        // where one that is the same begins.
        let mut cursor = from;
        while from < end {
            let Some((start, run)) = self.first_in(cursor, end) else {
                return Some(part_of(guest, wanted, from, end));
            };
            let (same_from, same_to) = (start.max(cursor), (start + run.pages * PAGE).min(end));
            let same = (run.from, run.access) == (wanted.from, wanted.access)
                && run.at + (same_from - start) == wanted.at + (same_from - guest);
            if same {
                if from < same_from {
                    return Some(part_of(guest, wanted, from, same_from));
                }
                from = same_to;
            }
            cursor = same_to;
        }
        None
    }

    /// The parts of `wanted` at `guest` that are not attached just so already.
    #[cfg_attr(target_os = "linux", allow(dead_code))]
    pub(crate) fn differing(
        &self,
        guest: u64,
        wanted: Run,
    ) -> impl Iterator<Item = (u64, Run)> + '_ {
        let mut from = guest;
        std::iter::from_fn(move || {
            let (start, part) = self.differing_from(guest, wanted, from)?;
            from = start + part.pages * PAGE;
            Some((start, part))
        })
    }

    /// Forgets the first part of what is attached in `pages` pages from `guest` at or after
    /// `from`, and returns it with where it starts. What the run had outside those pages stays.
    pub(crate) fn forget_from(&mut self, guest: u64, pages: u64, from: u64) -> Option<(u64, Run)> {
        let end = guest + pages * PAGE;
        let from = from.max(guest);
        let (start, run) = self.first_in(from, end)?;
        self.0.remove(start);
        let run_end = start + run.pages * PAGE;
        if start < from {
            let (_, left) = part_of(start, run, start, from);
            self.0.insert(start, left);
        }
        if run_end > end {
            let (_, right) = part_of(start, run, end, run_end);
            self.0.insert(end, right);
        }
        Some(part_of(start, run, start.max(from), run_end.min(end)))
    }
}

/// What a host has of the runs that a change names all at once.
#[cfg_attr(target_os = "linux", allow(dead_code))]
impl Runs {
    /// Takes every run, and leaves none.
    pub(crate) fn take_all(&mut self) -> Runs {
        std::mem::take(self)
    }

    /// How many bytes of this process's memory they take.
    pub(crate) fn bytes(&self) -> usize {
        self.0.bytes()
    }

    /// Forgets what is attached in `pages` pages from `guest`, and returns the pieces that
    /// were, each with where it starts.
    pub(crate) fn forget(&mut self, guest: u64, pages: u64) -> Vec<(u64, Run)> {
        let mut pieces = Vec::new();
        let mut from = guest;
        while let Some((start, piece)) = self.forget_from(guest, pages, from) {
            from = start + piece.pages * PAGE;
            pieces.push((start, piece));
        }
        pieces
    }
}
