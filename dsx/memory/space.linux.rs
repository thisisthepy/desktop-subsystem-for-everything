//! An address space on Linux: the guest's code runs in the host process itself, at the guest's
//! addresses, so a change is a change of the process's own memory map.
//!
//! The guest's code reaches every address of that process, so nothing that decides is there. The
//! address space is in the kernel's process, with all it knows of the runs, of the process's own
//! pages and of the files, and it has the calls made in the guest process ([`crate::Calls`]).
//!
//! The guest's kernel sets aside the only addresses the host may use in the process (`[host]`):
//! everything else is the guest's, and this maps there only what the kernel says. A change that
//! names one of the host's own pages is refused ([`AddressSpace::keep`]). What the address space
//! needs of its own is in a [`Room`] among the host's addresses: a scratch area, and the shelf,
//! which has a place for each page of the pool (`crate::own`). An empty place is a mapping of a
//! file of no bytes: any touch of it fails, from the process and from the kernel's, so it never
//! reads as a page of zeros.
//!
//! - A page of the pool is mapped from the pool's file at the guest address, shared: there is one
//!   page in host memory however many processes map it.
//! - A page of a file is mapped from the file's descriptor: it is the host's cache of the file.
//! - A page of the process's own is its private memory, right at the guest address. The first
//!   time it is fresh zeros from the host. When the kernel takes it away but keeps it (to learn
//!   whether it is used, before it drops it), it stays where it is with no access (parked), and
//!   the guest's code faults on it as on nothing. When the kernel maps it again there, it is
//!   only allowed again; when at another address, it moves there with `mremap`, which copies
//!   nothing.
//! - When the kernel maps something else over a parked page, or over a page of the process's own
//!   that it moves away, the page moves onto its place on the shelf, with its bytes and without
//!   a copy, and stays there until the kernel maps it again, brings it or drops it. The shelf is
//!   among the host's own addresses, so nothing is ever mapped outside them for this. The
//!   kernel's process finds the page there too: a place is the page's number in the pool, and an
//!   empty place cannot be read, so it is told from a page that is at its guest address.
//! - Linux has no way to show one page of private memory at two addresses. When the kernel maps a
//!   page of the process's own at a second address while it is at the first, the page moves into
//!   the pool, at its own place there (one copy), and both addresses, and its place on the shelf,
//!   map it from the pool. The process alone still uses it; the kernel still counts it as the
//!   process's, and when it drops the page, the pool's page is free memory of the kernel's, which
//!   it gives back to the host as it does any.
//! - Bringing a page into the pool writes its bytes there with `pwrite` and maps the pool's page
//!   in its place. Taking a page home reads the pool's bytes into fresh private memory in the
//!   scratch area with `pread`, and moves that over the guest address with `mremap`, which
//!   replaces the pool's page in one step: no thread ever sees zeros there. While the bytes are
//!   copied, the page is read-only: a thread that writes it meanwhile waits for the kernel, as
//!   one that touches a page in the middle of a change does on every host.
//!
//! - A copy of one of the process's own pages is made by the kernel's process, which reads the one and
//!   has the other come with those bytes at the guest address where the next change maps it, which is
//!   nearly always so: a collector of garbage moves what it keeps that way, page after page. One that
//!   is not mapped next goes onto its place on the shelf. Where the host lets nobody put a page into
//!   the process from outside, the copy is made in the scratch area and moved from there.
//!
//! The host's own page tables are the truth for every thread of the process, so no thread has
//! anything to forget, and applying changes needs nothing more once the calls were made.

use super::{Change, Run, Runs, Source};
use crate::calls::{Calls, Shows, NO_ACCESS};
use crate::{Access, PAGE};
use std::borrow::Borrow;
use std::collections::BTreeMap;
use std::io::{Error, ErrorKind, Result};
use std::ops::Range;
use std::os::fd::RawFd;

/// How many pages a page going home moves through the scratch area at once.
const SCRATCH_PAGES: u64 = 16;
const SCRATCH: u64 = SCRATCH_PAGES * PAGE;

/// How many bytes there are to move pages to that go for good ([`Room::away`]).
const AWAY: u64 = 64 * PAGE;

/// What an address space of a guest process keeps among the host's own addresses of the process
/// (`[host]`): the scratch area that pages going home are filled in, then the shelf, a place for
/// each page of the pool, then a place that pages go away to.
///
/// The kernel's process reads and writes a page of the process's own at its guest address, or at
/// its place on the shelf ([`Room::shelf`]) when it is there: it reads the place first, since a
/// place with no page cannot be read at all.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Room {
    at: u64,
    pool_len: u64,
}

impl Room {
    /// The room from `at`, for a pool of `pool_len` bytes. Both are whole pages.
    pub fn new(at: u64, pool_len: u64) -> Self {
        assert!(at % PAGE == 0 && pool_len % PAGE == 0);
        Self { at, pool_len }
    }

    /// How many bytes the room of a pool of `pool_len` bytes takes. They are addresses only: the
    /// room holds memory for the pages on the shelf.
    pub fn len_for(pool_len: u64) -> u64 {
        SCRATCH + pool_len + AWAY
    }

    /// Where the room begins.
    pub fn at(&self) -> u64 {
        self.at
    }

    /// How many bytes it takes.
    pub fn len(&self) -> u64 {
        Self::len_for(self.pool_len)
    }

    /// Whether it takes no bytes. It never does.
    pub fn is_empty(&self) -> bool {
        false
    }

    /// Where the place on the shelf is of the process's own page that the kernel has at byte
    /// `at` of the pool.
    pub fn shelf(&self, at: u64) -> u64 {
        assert!(at < self.pool_len, "the page is not one of the pool's");
        self.at + SCRATCH + at
    }

    /// Where pages that the guest has no more may be moved to from outside, for the process to give them
    /// back to the host in its own time ([`crate::Looked::with_away`]). The process maps it itself.
    pub fn away(&self) -> Range<u64> {
        let from = self.at + SCRATCH + self.pool_len;
        from..from + AWAY
    }

    fn scratch(&self) -> u64 {
        self.at
    }
}

/// Where a page of the process's own is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Place {
    /// At `guest`, as the kernel mapped it, or with no access there (`parked`) after the kernel
    /// took it away and kept it.
    Guest { guest: u64, parked: bool },
    /// On its place on the shelf.
    Shelf,
    /// In the pool, at its own place there, and shown on its place on the shelf.
    Pool,
}

/// The entry of `map` with the greatest key at or below `key`.
fn floor<V: Copy>(map: &BTreeMap<u64, V>, key: u64) -> Option<(u64, V)> {
    (map.range(..=key).next_back()).map(|(&key, &value)| (key, value))
}

/// The entry of `map` with the least key at or above `key`.
fn ceiling<V: Copy>(map: &BTreeMap<u64, V>, key: u64) -> Option<(u64, V)> {
    map.range(key..).next().map(|(&key, &value)| (key, value))
}

/// A value that goes on page by page with the run it is of.
pub(crate) trait Along: Copy {
    fn along(self, bytes: u64) -> Self;
}

impl Along for u64 {
    fn along(self, bytes: u64) -> Self {
        self + bytes
    }
}

impl Along for () {
    fn along(self, _bytes: u64) -> Self {}
}

impl Along for Place {
    fn along(self, bytes: u64) -> Self {
        match self {
            Place::Guest { guest, parked } => Place::Guest {
                guest: guest + bytes,
                parked,
            },
            other => other,
        }
    }
}

/// Runs of pages by where they start: how many, and the value of the first.
///
/// What is in the pages a change names is had one part at a time, each from where the last
/// ended (`*_from`), so that the caller can change the runs between two parts and nothing is
/// collected for it.
pub(crate) struct Ranges<V: Copy>(BTreeMap<u64, (u64, V)>);

impl<V: Copy> Default for Ranges<V> {
    fn default() -> Self {
        Self(BTreeMap::new())
    }
}

impl<V: Along> Ranges<V> {
    /// The run that holds the page at `at`, or else the first after it that begins before `end`.
    pub(crate) fn first_in(&self, at: u64, end: u64) -> Option<(u64, u64, V)> {
        if at >= end {
            return None;
        }
        if let Some((start, (count, value))) = floor(&self.0, at) {
            if start + count * PAGE > at {
                return Some((start, count, value));
            }
        }
        let (start, (count, value)) = ceiling(&self.0, at)?;
        (start < end).then_some((start, count, value))
    }

    /// The first part of a run in `pages` pages from `at`, at or after `from`, cut at the ends:
    /// where it begins, how many pages, and the value there.
    fn within_from(&self, at: u64, pages: u64, from: u64) -> Option<(u64, u64, V)> {
        let end = at + pages * PAGE;
        let from = from.max(at);
        let (start, count, value) = self.first_in(from, end)?;
        let (lo, hi) = (start.max(from), (start + count * PAGE).min(end));
        Some((lo, (hi - lo) / PAGE, value.along(lo - start)))
    }

    /// The first part of the pages in `pages` pages from `at`, at or after `from`: of a run, with
    /// its value, or of none, with `None`.
    pub(crate) fn part_from(
        &self,
        at: u64,
        pages: u64,
        from: u64,
    ) -> Option<(u64, u64, Option<V>)> {
        let end = at + pages * PAGE;
        let from = from.max(at);
        if from >= end {
            return None;
        }
        Some(match self.within_from(at, pages, from) {
            Some((lo, count, value)) if lo == from => (lo, count, Some(value)),
            Some((lo, _, _)) => (from, (lo - from) / PAGE, None),
            None => (from, (end - from) / PAGE, None),
        })
    }

    /// Takes away the first part of a run in `pages` pages from `at`, at or after `from`, and
    /// returns it as [`Ranges::within_from`] does. What the run has outside it stays.
    fn cut_from(&mut self, at: u64, pages: u64, from: u64) -> Option<(u64, u64, V)> {
        let (lo, count, value) = self.within_from(at, pages, from)?;
        let (start, (run_count, run_value)) = floor(&self.0, lo)?;
        self.0.remove(&start);
        let (hi, run_end) = (lo + count * PAGE, start + run_count * PAGE);
        if start < lo {
            self.0.insert(start, ((lo - start) / PAGE, run_value));
        }
        if run_end > hi {
            let rest = ((run_end - hi) / PAGE, run_value.along(hi - start));
            self.0.insert(hi, rest);
        }
        Some((lo, count, value))
    }

    /// Takes away what is in `pages` pages from `at`.
    pub(crate) fn cut(&mut self, at: u64, pages: u64) {
        let mut next = at;
        while let Some((lo, count, _)) = self.cut_from(at, pages, next) {
            next = lo + count * PAGE;
        }
    }

    /// Has `pages` pages from `at` be `value` and on, whatever they were.
    pub(crate) fn put(&mut self, at: u64, pages: u64, value: V) {
        self.cut(at, pages);
        self.0.insert(at, (pages, value));
    }

    /// Every run, by where it starts.
    pub(crate) fn all(&self) -> impl Iterator<Item = (u64, u64, V)> + '_ {
        (self.0.iter()).map(|(&start, &(count, value))| (start, count, value))
    }

    /// Where the last run before `at`, which none holds, ends, and where the first after it begins.
    pub(crate) fn beside(&self, at: u64) -> (u64, u64) {
        beside(&self.0, at, |(count, _)| count * PAGE)
    }
}

/// Where the last run of `map` before `at` ends, and where the first after it begins: 0 and the last
/// address for none. `len` is how many bytes a run has.
fn beside<V: Copy>(map: &BTreeMap<u64, V>, at: u64, len: impl Fn(V) -> u64) -> (u64, u64) {
    (
        floor(map, at).map_or(0, |(start, run)| start + len(run)),
        ceiling(map, at).map_or(u64::MAX, |(start, _)| start),
    )
}

/// `runs`, each with its bytes and in their order, with those as one that lie side by side.
pub(crate) fn joined(runs: impl Iterator<Item = (u64, u64)>) -> impl Iterator<Item = (u64, u64)> {
    let mut runs = runs.peekable();
    std::iter::from_fn(move || {
        let (at, mut len) = runs.next()?;
        while let Some((_, more)) = runs.next_if(|&(next, _)| next == at + len) {
            len += more;
        }
        Some((at, len))
    })
}

/// How many bytes of the shelf are looked after at once, from a multiple of it: what one page of the
/// host's page tables is for.
const SHELF_LOOKED: u64 = 512 * PAGE;

/// How many bytes are looked after at once ([`Calls::look_after`]), from a multiple of it, where
/// nothing else is there: about what an allocator takes at a time or more. They are addresses only.
const LOOKED: u64 = 32 << 20;
/// The least that is: for fewer, the process is asked for each page as it comes.
const LOOKED_LEAST: u64 = 16 * PAGE;

/// What is mapped at a guest process's addresses, and from where.
pub struct AddressSpace {
    calls: Box<dyn Calls>,
    room: Room,
    // By guest address, the ranges that are mapped as the kernel said.
    runs: Runs,
    // By their place in the pool, the process's own pages, wherever they are.
    owned: Ranges<Place>,
    // By guest address, the process's own pages that are kept there with no access, each with its
    // place in the pool.
    parked: Ranges<u64>,
    // The host's own pages of the process, by where each run begins, with its bytes.
    kept: BTreeMap<u64, u64>,
    // By guest address, what the process may have mapped itself (`AddressSpace::make_way`).
    apart: Ranges<()>,
    // The pool's page that the kernel shows a process where it reads what it never wrote.
    zeros: Option<u64>,
    // A copy that the last change asked for and that is not made yet: its place in the pool, and that of
    // the page it is of. Only between two changes of one pass.
    copied: Option<(u64, u64)>,
    // None of the process's code runs until the pass is over.
    still: bool,
    // What the last changes of the pass asked for and the host has not been: pages that lie apart in the pool
    // but side by side in the guest take one call for all of them. Whatever is not of the same kind comes
    // after them (`AddressSpace::catch_up`), and none is left when a pass is over.
    closing: Option<Closing>,
    freed: Option<(u64, u64)>,
    moving: Option<Moving>,
    // The last changes, the newest at the end, each with the pass that it came in.
    #[cfg(feature = "history")]
    changed: std::collections::VecDeque<(u64, Change)>,
    #[cfg(feature = "history")]
    passes: u64,
}

/// How many changes are kept to be told of ([`AddressSpace::said_of`]).
#[cfg(feature = "history")]
const CHANGES_KEPT: usize = 1024;

/// Addresses that a change took away, from `guest` to `end`. The process's own pages there may be free with
/// the next changes, which say so page after page, and those before `next` are: they go then, and only the
/// others are kept where they are.
#[derive(Clone, Copy)]
struct Closing {
    guest: u64,
    end: u64,
    next: u64,
}

/// `len` bytes of the process's own pages that are parked at `from` and are to be at `to` with `access`.
#[derive(Clone, Copy)]
struct Moving {
    from: u64,
    to: u64,
    len: u64,
    access: Access,
}

impl AddressSpace {
    /// An empty address space, in which `calls` has the calls made that it needs, and which keeps
    /// what it needs in the process in `room`.
    ///
    /// The room is among the host's own addresses of the process ([`AddressSpace::keep`]), and the
    /// value's from now on: whatever was mapped there goes. So does whatever is at an address that
    /// a change names.
    pub fn new(calls: Box<dyn Calls>, room: Room) -> Result<Self> {
        let mut space = Self {
            calls,
            room,
            runs: Runs::default(),
            owned: Ranges::default(),
            parked: Ranges::default(),
            kept: BTreeMap::new(),
            apart: Ranges::default(),
            zeros: None,
            copied: None,
            still: false,
            closing: None,
            freed: None,
            moving: None,
            #[cfg(feature = "history")]
            changed: Default::default(),
            #[cfg(feature = "history")]
            passes: 0,
        };
        // The scratch area takes no memory until it is filled.
        space.unmap(room.scratch(), SCRATCH)?;
        space.clear_shelf(0, room.pool_len)?;
        Ok(space)
    }

    /// The pool's page at `at` holds zeros for good, and is what the kernel maps, to be read, where a
    /// process reads memory that it never wrote.
    pub fn zeros_at(&mut self, at: u64) {
        self.zeros = Some(at);
    }

    /// The `len` bytes from `at` hold pages of the host's own from now on: a change that names one
    /// of them is refused.
    pub fn keep(&mut self, at: u64, len: u64) {
        self.kept.insert(at, len);
    }

    /// The host's own pages from `at` ([`AddressSpace::keep`]) are none any more.
    pub fn let_go(&mut self, at: u64) {
        if let Some(len) = self.kept.remove(&at) {
            self.apart.cut(at, len.div_ceil(PAGE));
        }
    }

    /// Refuses `change` when it names an address where one of the host's own pages is.
    fn check_kept(&self, change: &Change) -> Result<()> {
        let (guest, pages) = match *change {
            Change::Map { guest, pages, .. }
            | Change::MapFile { guest, pages, .. }
            | Change::MapOwn { guest, pages, .. }
            | Change::Noted { guest, pages, .. }
            | Change::Unmap { guest, pages }
            | Change::ReadOnly { guest, pages }
            | Change::Unwritten { guest, pages }
            | Change::Taken { guest, pages }
            | Change::Bring { guest, pages, .. }
            | Change::Home { guest, pages, .. } => (guest, pages),
            Change::Whole { guest, .. } => (guest, 1),
            Change::Drop { .. }
            | Change::Copy { .. }
            | Change::Give { .. }
            | Change::Take { .. } => return Ok(()),
        };
        // No run of the host's overlaps another, so the last that begins before the end reaches
        // furthest.
        let end = guest + pages * PAGE;
        match self.kept.range(..end).next_back() {
            Some((&at, &len)) if at + len > guest => Err(Error::new(
                ErrorKind::PermissionDenied,
                format!("the host's own pages at {at:#x} are where {change:?} goes"),
            )),
            _ => Ok(()),
        }
    }

    /// Has a change that names the file `number` ([`Change::MapFile`]) map it from this process's
    /// `file` from now on.
    pub fn give_file(&mut self, number: u32, file: RawFd) -> Result<()> {
        self.calls.give_file(number, file)
    }

    /// Lets go of what [`AddressSpace::give_file`] gave as `number`. The pages already mapped
    /// from it stay: the host keeps the file open for them.
    pub fn take_file(&mut self, number: u32) -> Result<()> {
        self.calls.take_file(number)
    }

    /// Whoever makes the calls, for what the caller has mapped itself among the host's own pages.
    pub fn calls(&mut self) -> &mut dyn Calls {
        &mut *self.calls
    }

    /// The room the address space keeps what it needs of its own in.
    pub fn room(&self) -> Room {
        self.room
    }

    /// Has nothing be at the `len` bytes from `at`: an empty mapping, private, with no access and no
    /// memory behind it, which any touch faults on as on nothing.
    ///
    /// The addresses stay taken so that nothing of the host process's own ever lands on them: in a
    /// guest process every address outside the host's own pages (`[host]`) is the guest's, and the
    /// host's kernel places a mapping that names no address only where the process has nothing. The
    /// host's own pages are then the one place left.
    fn unmap(&mut self, at: u64, len: u64) -> Result<()> {
        self.calls.map(at, len, NO_ACCESS, Shows::Nothing)
    }

    /// Shows the pool's pages from `from` at `at`.
    fn show_pool(&mut self, at: u64, len: u64, access: Access, from: u64) -> Result<()> {
        self.calls.map(at, len, access, Shows::Pool(from))
    }

    /// Empties the places on the shelf from the page at `at` of the pool on: a page there goes back
    /// to the host, with what is in it. No memory is set aside for a place, and a touch of it fails.
    fn clear_shelf(&mut self, at: u64, len: u64) -> Result<()> {
        let place = self.room.at + SCRATCH + at;
        self.calls.map(place, len, NO_ACCESS, Shows::Empty)
    }

    /// Moves the process's own pages at `from` onto their places on the shelf, from the page at
    /// `at` of the pool on. `from` keeps its addresses, with nothing in them.
    fn shelve(&mut self, from: u64, at: u64, len: u64) -> Result<()> {
        let to = self.room.shelf(at);
        self.calls.move_pages(from, len, to)?;
        // The kernel's process reads and writes a page on its place, so it may be written whatever
        // the guest's code had.
        self.calls.protect(to, len, Access::READ_WRITE)
    }

    /// Where the page at `guest` is in what it comes from (the pool, or a file), and the access,
    /// if a page is there.
    pub fn lookup(&self, guest: u64) -> Option<(u64, Access)> {
        self.runs.lookup(guest)
    }

    /// Where in the process the bytes of its own pages are that stand for the `len` bytes from byte
    /// `at` of the pool: each address with how many bytes lie there side by side, in their order. It
    /// ends before the first page the process has none of its own for.
    pub fn own_at(&self, at: u64, len: u64) -> impl Iterator<Item = (u64, u64)> + '_ {
        let end = at + len;
        let mut next = at;
        std::iter::from_fn(move || {
            let (address, mut to) = self.own_part(next, end)?;
            while let Some((more, end)) = self.own_part(to, end) {
                if more != address + (to - next) {
                    break;
                }
                to = end;
            }
            let bytes = to - next;
            next = to;
            Some((address, bytes))
        })
    }

    /// Where the process's own page for byte `at` of the pool has that byte, and up to which byte of
    /// the pool, `end` at most, what follows it there goes on.
    fn own_part(&self, at: u64, end: u64) -> Option<(u64, u64)> {
        let page = at - at % PAGE;
        let pages = end.saturating_sub(page).div_ceil(PAGE);
        if at >= end {
            return None;
        }
        let (from, count, place) = self.owned.within_from(page, pages, page)?;
        let address = match place {
            Place::Guest { guest, .. } => guest,
            Place::Shelf | Place::Pool => self.room.shelf(from),
        };
        (from == page).then(|| (address + at % PAGE, (from + count * PAGE).min(end)))
    }

    /// What is known of the page at `guest`, which the kernel has at byte `at` of the pool: where it is, what
    /// the kernel lately had changed of it and of the pages that were there before it, and what was done for
    /// that. For a message about a page that has not what a program wrote.
    #[cfg(feature = "history")]
    pub fn said_of(&self, guest: u64, at: u64) -> String {
        let has = |from: u64, pages: u64, one: u64| one.wrapping_sub(from) < pages * PAGE;
        // The pages that were mapped there, and those that one of them is a copy of or was copied to.
        let mut pages = vec![at];
        for (_, change) in self.changed.iter().rev() {
            match *change {
                Change::Map {
                    guest: to,
                    pages: count,
                    at,
                    ..
                }
                | Change::MapOwn {
                    guest: to,
                    pages: count,
                    at,
                    ..
                } if has(to, count, guest) => pages.push(at + (guest - to)),
                Change::Copy { at, from } if pages.contains(&at) => pages.push(from),
                _ => {}
            }
        }
        pages.sort_unstable();
        pages.dedup();
        let of_them = |from, count| pages.iter().any(|&one| has(from, count, one));
        let its = |change: &Change| match *change {
            Change::Map {
                guest: to,
                pages,
                at,
                ..
            }
            | Change::MapOwn {
                guest: to,
                pages,
                at,
                ..
            }
            | Change::Bring {
                guest: to,
                pages,
                at,
                ..
            }
            | Change::Home {
                guest: to,
                pages,
                at,
                ..
            } => has(to, pages, guest) || of_them(at, pages),
            Change::MapFile {
                guest: to, pages, ..
            }
            | Change::Unmap { guest: to, pages }
            | Change::ReadOnly { guest: to, pages } => has(to, pages, guest),
            Change::Drop { pages, at, .. } => of_them(at, pages),
            Change::Copy { at, from } => of_them(at, 1) || of_them(from, 1),
            _ => false,
        };
        let mapped = self.runs.holding(guest);
        let place = self.owned.within_from(at, 1, at).map(|it| it.2);
        let parked = self.parked.within_from(guest, 1, guest).map(|it| it.2);
        // The most telling at the end, as whoever keeps this may cut its beginning.
        let mut said = String::new();
        for one in &pages {
            let place = self.room.shelf(*one);
            said += &format!(
                "the place of {one:#x}: {}; ",
                self.calls.done_to(place, PAGE)
            );
        }
        said += &format!(
            "pass {}; mapped: {mapped:?}; its own: {place:?}; parked: {parked:?}; {}; {}",
            self.passes,
            self.calls.said_of(guest),
            self.calls.done_to(guest, PAGE),
        );
        said += "; changes:";
        for (pass, change) in self.changed.iter().filter(|(_, change)| its(change)) {
            said += &format!(" [{pass}: {change:?}]");
        }
        said
    }

    /// How many pages are mapped as the kernel said.
    pub fn pages(&self) -> u64 {
        self.runs.pages()
    }

    /// Applies the kernel's changes, in order, to this process's memory map.
    ///
    /// A mapping over pages that are mapped replaces them. Pages the mapping finds already
    /// there, with the same access, stay as they are. When this returns, every thread of the
    /// process sees the changes: the host's page tables are the process's.
    ///
    /// A change that is not in whole pages, or that names pages outside the pool or the host's own
    /// ([`AddressSpace::keep`]), is an error: the kernel makes none, so the process cannot go on.
    /// Nor can it after any other error, as nobody knows which calls after the one that failed
    /// were made.
    pub fn apply(&mut self, changes: impl IntoIterator<Item = impl Borrow<Change>>) -> Result<()> {
        self.apply_where(changes, || false)
    }

    /// As [`AddressSpace::apply`]. `still` says whether none of the process's code runs, which stays so
    /// until this returns: more can be done without the process then.
    pub fn apply_where(
        &mut self,
        changes: impl IntoIterator<Item = impl Borrow<Change>>,
        still: impl Fn() -> bool,
    ) -> Result<()> {
        self.go_through(changes, still)?;
        self.calls.finish()
    }

    /// Whether `changes` do nothing but map pages of the pool or of files where nothing is. Then nobody has to
    /// wait for them but who is to use the pages: a thread that touches one before it is there faults, as it
    /// did before the kernel mapped it, and none loses anything.
    pub fn only_adds(&self, changes: &[Change]) -> bool {
        let nothing_at = |guest, pages| {
            self.runs.attached(guest, pages).next().is_none()
                && self.parked.within_from(guest, pages, guest).is_none()
        };
        let adds = |change: &Change| match *change {
            Change::Map {
                guest, pages, at, ..
            } => self.zeros != Some(at) && nothing_at(guest, pages),
            Change::MapFile { guest, pages, .. } => nothing_at(guest, pages),
            _ => false,
        };
        self.copied.is_none() && !changes.is_empty() && changes.iter().all(adds)
    }

    /// As [`AddressSpace::apply`], for changes that [`AddressSpace::only_adds`] says that of, and without the
    /// last step: the calls were asked for, in their order, and whoever has them made waits for them or has
    /// somebody hear of it ([`Calls::finish`]). The next changes come after them in any case.
    pub fn apply_unfinished(&mut self, changes: &[Change]) -> Result<()> {
        self.go_through(changes, || false)
    }

    fn go_through(
        &mut self,
        changes: impl IntoIterator<Item = impl Borrow<Change>>,
        still: impl Fn() -> bool,
    ) -> Result<()> {
        self.still = still();
        #[cfg(feature = "history")]
        {
            self.passes += 1;
        }
        let done = self.each_of(changes, still);
        self.still = false;
        if done.is_err() {
            // Nobody knows what was made, and nothing of this pass is asked for with the next one.
            (self.closing, self.freed, self.moving, self.copied) = (None, None, None, None);
        }
        done
    }

    fn each_of(
        &mut self,
        changes: impl IntoIterator<Item = impl Borrow<Change>>,
        still: impl Fn() -> bool,
    ) -> Result<()> {
        let mut changes = (changes.into_iter())
            .map(|change| *change.borrow())
            .peekable();
        while let Some(change) = changes.next() {
            if !change.valid(self.room.pool_len) {
                return Err(Error::new(ErrorKind::InvalidData, format!("{change:?}")));
            }
            self.check_kept(&change)?;
            #[cfg(feature = "history")]
            {
                if self.changed.len() == CHANGES_KEPT {
                    self.changed.pop_front();
                }
                self.changed.push_back((self.passes, change));
            }
            self.catch_up(&change)?;
            let maps = |change: &Change| match *change {
                Change::MapOwn {
                    guest,
                    pages: 1,
                    at,
                    ..
                } if self.copied.is_some_and(|(copied, _)| copied == at) => Some(guest),
                _ => None,
            };
            // What the page was a copy of goes from there first, and that is the next change's to do.
            let mapped = match change {
                Change::Unmap { guest, pages: 1 } => changes.peek().and_then(maps) == Some(guest),
                _ => maps(&change).is_some(),
            };
            if !mapped {
                self.shelve_copied()?;
            }
            match change {
                Change::Map {
                    guest,
                    pages,
                    at,
                    access,
                } => self.put(guest, run(pages, Source::Pool, at, access), &still)?,
                Change::MapFile {
                    guest,
                    pages,
                    file,
                    at,
                    access,
                } => self.put(guest, run(pages, Source::File(file), at, access), &still)?,
                Change::MapOwn {
                    guest,
                    pages,
                    at,
                    access,
                    ..
                } => self.put(guest, run(pages, Source::Own, at, access), &still)?,
                Change::Unmap { guest, pages } => match changes.peek() {
                    // The next change does it on its own, in one call to the host.
                    Some(next) if self.unmaps(next, guest, pages) => self.apart.cut(guest, pages),
                    _ if self.parked.within_from(guest, pages, guest).is_none() => {
                        self.closing = Some(Closing {
                            guest,
                            end: guest + pages * PAGE,
                            next: guest,
                        });
                    }
                    _ => self.take(guest, pages)?,
                },
                Change::ReadOnly { guest, pages } => self.read_only(guest, pages)?,
                // The shelf has a place for each page of the pool, at the page's own byte: the
                // kernel's process of this host says `own` is `at`.
                Change::Bring { pages, at, .. } => self.bring(pages, at)?,
                Change::Home {
                    guest, pages, at, ..
                } => self.home(guest, pages, at)?,
                Change::Drop { pages, at, .. } => {
                    if !self.goes_with(at, pages) {
                        self.close()?;
                        self.free_own(at, pages)?;
                    }
                }
                Change::Copy { at, from } => self.copy_own(at, from)?,
                // Every page of the pool is reached through the pool's file: there are no pieces.
                Change::Give { .. } | Change::Take { .. } => {}
                // No code of the kernel's runs beside the program here.
                Change::Noted { .. }
                | Change::Unwritten { .. }
                | Change::Taken { .. }
                | Change::Whole { .. } => return Err(ErrorKind::InvalidData.into()),
            }
        }
        self.close()?;
        self.empty_freed()?;
        self.move_parked()?;
        // The kernel's process looks for it on the shelf from here on.
        self.shelve_copied()
    }

    /// Before `change`: the host is asked for what the changes before it left, unless this one may go with it.
    fn catch_up(&mut self, change: &Change) -> Result<()> {
        if !matches!(change, Change::Drop { .. }) {
            self.close()?;
            self.empty_freed()?;
        }
        if !matches!(change, Change::MapOwn { .. }) {
            self.move_parked()?;
        }
        Ok(())
    }

    /// The first of the process's own pages that are mapped from `from` on, up to `end`: where it is, its place
    /// in the pool, and how many lie side by side there too.
    fn own_mapped(&self, from: u64, end: u64) -> Option<(u64, u64, u64)> {
        let runs = self.runs.attached(from, (end - from) / PAGE);
        let mut own = runs.filter(|(_, run)| run.from == Source::Own);
        own.find_map(|(start, run)| {
            let mut next = run.at;
            while let Some((at, pages, place)) = self.owned.within_from(run.at, run.pages, next) {
                next = at + pages * PAGE;
                let guest = start + (at - run.at);
                let there = Place::Guest {
                    guest,
                    parked: false,
                };
                if place == there {
                    return Some((guest, at, pages));
                }
            }
            None
        })
    }

    /// The process's own pages from `at` are free. Whether they are the next of those whose addresses were
    /// taken away last, so that they go with these.
    fn goes_with(&mut self, at: u64, pages: u64) -> bool {
        let Some(closing) = self.closing else {
            return false;
        };
        let Some((guest, first, count)) = self.own_mapped(closing.next, closing.end) else {
            return false;
        };
        if first != at || count < pages {
            return false;
        }
        self.runs.forget_all(guest, pages);
        self.owned.cut(at, pages);
        let next = guest + pages * PAGE;
        self.closing = Some(Closing { next, ..closing });
        true
    }

    /// Has the addresses go that were taken away last ([`Closing`]).
    fn close(&mut self) -> Result<()> {
        let Some(Closing { guest, end, next }) = self.closing.take() else {
            return Ok(());
        };
        let gone = match self.own_mapped(next, end) {
            Some(_) => next,
            None => end,
        };
        if guest < gone {
            let pages = (gone - guest) / PAGE;
            self.runs.forget_all(guest, pages);
            self.apart.cut(guest, pages);
            self.unmap(guest, gone - guest)?;
        }
        if gone < end {
            self.take(gone, (end - gone) / PAGE)?;
        }
        Ok(())
    }

    /// Nothing is at the `len` bytes from `guest` any more, together with those that were said to be so
    /// before if they lie beside them.
    fn free(&mut self, guest: u64, len: u64) -> Result<()> {
        match &mut self.freed {
            Some((from, bytes)) if *from + *bytes == guest => *bytes += len,
            Some((from, bytes)) if guest + len == *from => (*from, *bytes) = (guest, *bytes + len),
            _ => {
                self.empty_freed()?;
                self.freed = Some((guest, len));
            }
        }
        Ok(())
    }

    fn empty_freed(&mut self) -> Result<()> {
        match self.freed.take() {
            Some((from, len)) => self.unmap(from, len),
            None => Ok(()),
        }
    }

    /// Has the parked pages be where they go ([`Moving`]).
    fn move_parked(&mut self) -> Result<()> {
        let Some(Moving {
            from,
            to,
            len,
            access,
        }) = self.moving.take()
        else {
            return Ok(());
        };
        self.calls.move_pages(from, len, to)?;
        // The guest had nothing at the parked pages' address: it stays so. The empty mapping of any
        // address the process lets go takes the place of the pages' old one, with nothing set aside for it.
        self.unmap(from, len)?;
        self.calls.protect(to, len, access)
    }

    /// Lets go of everything: nothing of the guest is mapped any more, and the process's own
    /// pages are gone. The room stays the address space's.
    pub fn clear(&mut self) -> Result<()> {
        self.calls.leave_all()?;
        let (runs, parked) = (
            std::mem::take(&mut self.runs),
            std::mem::take(&mut self.parked),
        );
        // Pages that were used differently lie side by side, and go together.
        let mut gone: Vec<(u64, u64)> = (runs.all())
            .map(|(start, run)| (start, run.pages * PAGE))
            .chain(parked.all().map(|(guest, pages, _)| (guest, pages * PAGE)))
            .collect();
        gone.sort_unstable();
        for (start, len) in joined(gone.into_iter()) {
            self.unmap(start, len)?;
        }
        self.owned = Ranges::default();
        self.clear_shelf(0, self.room.pool_len)?;
        self.calls.finish()
    }

    /// Has none of the process's own pages be at `pages` pages from `guest`, where the process maps
    /// something itself next that is no page of the kernel's: a thread's own pages of the host's,
    /// or a device's memory. The kernel has nothing mapped there any more, but a page it took away
    /// and still keeps is parked there until it drops it, and it reads and writes it there. Such a
    /// page goes onto its place on the shelf: what is mapped over it would take its bytes, and
    /// dropping it would take what is mapped there.
    ///
    /// The process has done its part once this returns. Where nothing is it has none, and nobody waits
    /// for it: one that was just started may not even run yet.
    ///
    /// The host's own pages ([`AddressSpace::keep`]) are refused.
    pub fn make_way(&mut self, guest: u64, pages: u64) -> Result<()> {
        self.check_kept(&Change::Unmap { guest, pages })?;
        let parked = self.parked.within_from(guest, pages, guest).is_some();
        self.shelve_parked(guest, pages, |_, _| false)?;
        self.calls.leave_alone(guest, pages * PAGE)?;
        self.apart.put(guest, pages, ());
        // Every change was made as it was applied, and of these pages only what is kept there moves now.
        if parked {
            self.calls.finish()?;
        }
        Ok(())
    }

    /// Maps what of `wanted` is not at `guest` yet.
    fn put(&mut self, guest: u64, wanted: Run, still: &impl Fn() -> bool) -> Result<()> {
        // Something else comes where pages are still to leave or to arrive.
        let end = guest + wanted.pages * PAGE;
        let meets = |at: u64, len: u64| at < end && guest < at + len;
        if (self.moving).is_some_and(|it| meets(it.from, it.len) || meets(it.to, it.len)) {
            self.move_parked()?;
        }
        let mut next = guest;
        while let Some((start, run)) = self.runs.differing_from(guest, wanted, next) {
            next = start + run.pages * PAGE;
            if self.stays_for_copy(start, run)? {
                continue;
            }
            let len = run.pages * PAGE;
            // The same pages with another access: only the access changes.
            let same = {
                let mut gone = self.runs.attached(start, run.pages);
                match (gone.next(), gone.next()) {
                    (Some((at, was)), None) => {
                        at == start
                            && (was.from, was.at, was.pages) == (run.from, run.at, run.pages)
                    }
                    _ => false,
                }
            };
            let mut gone = start;
            while let Some((from, was)) = self.runs.forget_from(start, run.pages, gone) {
                gone = from + was.pages * PAGE;
                self.clear_own(start, run, from, was)?;
            }
            self.shelve_parked(start, run.pages, |guest, at| stays(start, run, guest, at))?;
            self.apart.cut(start, run.pages);
            match run.from {
                Source::Pool | Source::File(_) if same => {
                    self.calls.protect(start, len, run.access)?
                }
                Source::Pool if self.shows_zeros(start, run, still)? => {}
                Source::Pool => self.show_pool(start, len, run.access, run.at)?,
                Source::File(number) => {
                    let shows = Shows::File { number, at: run.at };
                    self.calls.map(start, len, run.access, shows)?
                }
                Source::Own => self.place_own(start, run)?,
            }
            self.runs.add(start, run);
        }
        Ok(())
    }

    /// Where a copy goes to the place of the page it is of, which nobody may write: that page is the copy
    /// from now on, as the two hold the same, and one with its bytes takes its place on the shelf. The
    /// process has no part in it. Whether it was so.
    fn stays_for_copy(&mut self, start: u64, run: Run) -> Result<bool> {
        let Some((at, from)) = self.copied else {
            return Ok(false);
        };
        let there = Place::Guest {
            guest: start,
            parked: false,
        };
        let is_there = (self.owned.within_from(from, 1, from)).is_some_and(|it| it.2 == there);
        if run.from != Source::Own || run.pages != 1 || run.at != at || !is_there {
            return Ok(false);
        }
        let aside = self.room.shelf(from);
        self.look_after_shelf(from)?;
        if !self.calls.leave_copy(start, aside, run.access)? {
            return Ok(false);
        }
        self.copied = None;
        self.runs.forget_all(start, 1);
        self.apart.cut(start, 1);
        self.owned.put(from, 1, Place::Shelf);
        self.owned.put(at, 1, there);
        self.runs.add(start, run);
        Ok(true)
    }

    /// Has the places on the shelf around that of the page at `at` of the pool looked after, where nothing
    /// is.
    fn look_after_shelf(&mut self, at: u64) -> Result<()> {
        let place = self.room.shelf(at);
        let Some((from, end)) = self.calls.unlooked_place(place)? else {
            return Ok(());
        };
        let first = self.room.shelf(0);
        let whole = at - at % SHELF_LOOKED;
        let mut from = whole.max(from.saturating_sub(first));
        let mut end = (whole + SHELF_LOOKED)
            .min(self.room.pool_len)
            .min(end - first);
        let pages = (end - from) / PAGE;
        let (start, mut next) = (from, from);
        while let Some((part, count, held)) = self.owned.within_from(start, pages, next) {
            next = part + count * PAGE;
            if matches!(held, Place::Guest { .. }) {
                continue;
            }
            if part > at {
                end = part;
                break;
            }
            from = next;
        }
        if end - from < LOOKED_LEAST {
            return Ok(());
        }
        let place = self.room.shelf(from);
        // The kernel's process looks for pages on their places whether the process's code runs or not, so
        // no place may be read or written before it is looked after.
        self.calls.look_after(place, end - from, false)
    }

    /// Has the host's page of zeros be at `start` in place of the pool's that `run` shows there, if that
    /// is one of zeros too and the process has no part in it. Whether it is there.
    fn shows_zeros(&mut self, start: u64, run: Run, still: &impl Fn() -> bool) -> Result<bool> {
        let zeros = self.zeros == Some(run.at) && run.pages == 1 && run.access == Access::READ;
        if !zeros || !still() {
            return Ok(false);
        }
        self.look_after(start, PAGE, start, PAGE)?;
        self.calls.show_zeros(start, PAGE)
    }

    /// Has the process write nothing of what is mapped in `pages` pages from `guest`. Pages side by
    /// side that may be used alike then take one call to the host, wherever they come from.
    fn read_only(&mut self, guest: u64, pages: u64) -> Result<()> {
        let mut together: Option<(u64, u64, Access)> = None;
        let mut next = guest;
        while let Some((start, run)) = self.runs.attached_from(guest, pages, next) {
            next = start + run.pages * PAGE;
            if !run.access.write {
                continue;
            }
            if run.from == Source::Own && run.access == Access::READ_WRITE {
                self.take_in(start, run)?;
            }
            let access = run.access.unwritten();
            self.runs.forget_from(start, run.pages, start);
            self.runs.add(start, Run { access, ..run });
            match &mut together {
                Some((_, to, same)) if *to == start && *same == access => *to = next,
                last => {
                    if let Some((from, to, access)) = last.replace((start, next, access)) {
                        self.calls.protect(from, to - from, access)?;
                    }
                }
            }
        }
        together.map_or(Ok(()), |(from, to, access)| {
            self.calls.protect(from, to - from, access)
        })
    }

    /// The process's own pages of `run` at `start` that are there have their right to write taken from here
    /// from now on: they came there in a way that needed the process.
    fn take_in(&mut self, start: u64, run: Run) -> Result<()> {
        let mut next = run.at;
        while let Some((at, pages, place)) = self.owned.within_from(run.at, run.pages, next) {
            next = at + pages * PAGE;
            let guest = start + (at - run.at);
            let there = Place::Guest {
                guest,
                parked: false,
            };
            if place == there {
                self.calls.take_in(guest, pages * PAGE)?;
            }
        }
        Ok(())
    }

    /// Moves the process's own pages that were mapped at `from` (`was`), where `run` goes at
    /// `start`, and that are not the ones that go there, onto their places on the shelf.
    fn clear_own(&mut self, start: u64, run: Run, from: u64, was: Run) -> Result<()> {
        if was.from != Source::Own {
            return Ok(());
        }
        let mut next = was.at;
        while let Some((at, pages, place)) = self.owned.within_from(was.at, was.pages, next) {
            next = at + pages * PAGE;
            let guest = from + (at - was.at);
            let mapped = Place::Guest {
                guest,
                parked: false,
            };
            if place != mapped || stays(start, run, guest, at) {
                continue;
            }
            // What goes there next takes the place of the empty mapping left. Another thread of the
            // guest may be using the address: until the next page is there it faults, where it would
            // read zeros from the empty mapping and write into it.
            self.calls.close(guest, pages * PAGE)?;
            self.shelve(guest, at, pages * PAGE)?;
            self.owned.put(at, pages, Place::Shelf);
        }
        Ok(())
    }

    /// Moves the process's own pages that are parked in `count` pages from `start` onto their
    /// places on the shelf, but for those that `stay`, by their guest address and their place in
    /// the pool.
    fn shelve_parked(
        &mut self,
        start: u64,
        count: u64,
        stay: impl Fn(u64, u64) -> bool,
    ) -> Result<()> {
        let mut next = start;
        while let Some((guest, pages, at)) = self.parked.within_from(start, count, next) {
            next = guest + pages * PAGE;
            if stay(guest, at) {
                continue;
            }
            self.shelve(guest, at, pages * PAGE)?;
            self.parked.cut(guest, pages);
            self.owned.put(at, pages, Place::Shelf);
        }
        Ok(())
    }

    /// Has the process's own pages of `run` be at `start`, where nothing else of its own is.
    fn place_own(&mut self, start: u64, run: Run) -> Result<()> {
        if let Some((at, from)) = (self.copied).take_if(|(at, _)| *at == run.at && run.pages == 1) {
            self.move_parked()?;
            self.copy_to(from, start, run.access)?;
            let place = Place::Guest {
                guest: start,
                parked: false,
            };
            self.owned.put(at, 1, place);
            return Ok(());
        }
        let mut next = run.at;
        while let Some((at, pages, place)) = self.owned.part_from(run.at, run.pages, next) {
            next = at + pages * PAGE;
            let (to, len) = (start + (at - run.at), pages * PAGE);
            if !matches!(place, Some(Place::Guest { guest, parked: true }) if guest != to) {
                self.move_parked()?;
            }
            match place {
                None => {
                    self.look_after(start, run.pages * PAGE, to, len)?;
                    self.calls.map(to, len, run.access, Shows::Fresh)?
                }
                Some(Place::Guest { guest, parked }) if guest == to => {
                    self.calls.protect(to, len, run.access)?;
                    if parked {
                        self.parked.cut(to, pages);
                    }
                }
                Some(Place::Guest {
                    guest,
                    parked: true,
                }) => {
                    match &mut self.moving {
                        Some(it)
                            if (it.from + it.len, it.to + it.len, it.access)
                                == (guest, to, run.access) =>
                        {
                            it.len += len;
                        }
                        _ => {
                            self.move_parked()?;
                            self.moving = Some(Moving {
                                from: guest,
                                to,
                                len,
                                access: run.access,
                            });
                        }
                    }
                    self.parked.cut(guest, pages);
                }
                Some(Place::Guest { guest, .. }) => {
                    // The page is mapped at `guest` and is to be at `to` as well.
                    self.hold_in_pool(at, pages, guest)?;
                    self.show_pool(to, len, run.access, at)?;
                    continue;
                }
                Some(Place::Shelf) => {
                    // The pages take their access along, so no thread writes one at `to` that it may
                    // only read. The places keep an empty private mapping, which the file of no bytes
                    // then takes the place of.
                    let from = self.room.shelf(at);
                    self.calls.protect_to_move(from, len, run.access)?;
                    self.calls.move_pages(from, len, to)?;
                    self.clear_shelf(at, len)?;
                }
                Some(Place::Pool) => {
                    self.show_pool(to, len, run.access, at)?;
                    continue;
                }
            }
            let place = Place::Guest {
                guest: to,
                parked: false,
            };
            self.owned.put(at, pages, place);
        }
        Ok(())
    }

    /// Has the addresses around the `len` bytes from `to` looked after, where nothing is, as fresh pages
    /// go there. They are part of the `whole` bytes from `start` that something is mapped at now.
    fn look_after(&mut self, start: u64, whole: u64, to: u64, len: u64) -> Result<()> {
        let Some((mut from, mut end)) = self.calls.unlooked(to)? else {
            return Ok(());
        };
        // What goes to the rest of the whole may be there already, and is written down after.
        from = from.max(if to > start { to } else { to - to % LOOKED });
        end = end.min(if to + len < start + whole {
            to + len
        } else {
            (to + len).next_multiple_of(LOOKED)
        });
        for (before, after) in [
            self.runs.beside(to),
            self.parked.beside(to),
            self.apart.beside(to),
            beside(&self.kept, to, |len| len),
        ] {
            from = from.max(before);
            end = end.min(after);
        }
        if end - from < LOOKED_LEAST {
            return Ok(());
        }
        self.calls.look_after(from, end - from, self.still)
    }

    /// Moves the process's own pages from `at`, which are mapped at `guest`, into the pool at
    /// their place there, mapped from the pool at `guest` as they were and on the shelf.
    fn hold_in_pool(&mut self, at: u64, pages: u64, guest: u64) -> Result<()> {
        let len = pages * PAGE;
        let access = (self.runs.holding(guest)).map_or(Access::READ_WRITE, |(_, run)| run.access);
        // Read-only while they are copied, so no thread writes what is copied; the pool's page then
        // replaces each.
        self.calls.protect(guest, len, Access::READ)?;
        self.calls.save(guest, len, at)?;
        self.show_pool(guest, len, access, at)?;
        self.show_pool(self.room.shelf(at), len, Access::READ_WRITE, at)?;
        self.owned.put(at, pages, Place::Pool);
        Ok(())
    }

    /// Whether `next` leaves nothing of what is mapped in `pages` pages from `guest`: something else is
    /// mapped at all of them.
    fn unmaps(&self, next: &Change, guest: u64, pages: u64) -> bool {
        match *next {
            Change::Map {
                guest: to,
                pages: count,
                ..
            }
            | Change::MapFile {
                guest: to,
                pages: count,
                ..
            }
            | Change::MapOwn {
                guest: to,
                pages: count,
                ..
            } => (to, count) == (guest, pages),
            _ => false,
        }
    }

    /// Takes away what is mapped in `pages` pages from `guest`. The process's own pages stay
    /// there, parked.
    fn take(&mut self, guest: u64, pages: u64) -> Result<()> {
        // What the process mapped there at the kernel's word and keeps no account of (a device's
        // memory, `Spaces::map_file`, which the kernel names once it is to go) goes too: every
        // part that no run holds and that holds no parked page of the process's own.
        let end = guest + pages * PAGE;
        self.apart.cut(guest, pages);
        let mut next = guest;
        loop {
            let found = self.runs.attached_from(guest, pages, next);
            let gap_end = found.map_or(end, |(start, _)| start);
            if next < gap_end {
                self.unmap_unparked(next, gap_end)?;
            }
            let Some((start, run)) = found else {
                break;
            };
            next = start + run.pages * PAGE;
        }
        // Those side by side that stay, wherever in the pool they are.
        let mut stay: Option<(u64, u64)> = None;
        let mut next = guest;
        while let Some((start, run)) = self.runs.forget_from(guest, pages, next) {
            next = start + run.pages * PAGE;
            if run.from != Source::Own {
                self.unmap(start, run.pages * PAGE)?;
                continue;
            }
            let mut part = run.at;
            while let Some((at, count, place)) = self.owned.part_from(run.at, run.pages, part) {
                part = at + count * PAGE;
                let here = start + (at - run.at);
                let mapped = Some(Place::Guest {
                    guest: here,
                    parked: false,
                });
                if place == mapped {
                    // The page stays, and the guest's code faults on it as on nothing.
                    match &mut stay {
                        Some((from, len)) if *from + *len == here => *len += count * PAGE,
                        last => {
                            if let Some((from, len)) = last.replace((here, count * PAGE)) {
                                self.calls.protect(from, len, NO_ACCESS)?;
                            }
                        }
                    }
                    let parked = Place::Guest {
                        guest: here,
                        parked: true,
                    };
                    self.owned.put(at, count, parked);
                    self.parked.put(here, count, at);
                } else {
                    // A page of the pool (one the process holds there, or one brought) has its
                    // bytes in the pool.
                    self.unmap(here, count * PAGE)?;
                }
            }
        }
        match stay {
            Some((from, len)) => self.calls.protect(from, len, NO_ACCESS),
            None => Ok(()),
        }
    }

    /// Unmaps the parts of the guest's addresses from `from` to `to` that hold no parked page.
    fn unmap_unparked(&mut self, from: u64, to: u64) -> Result<()> {
        let pages = (to - from) / PAGE;
        let mut next = from;
        while let Some((start, count, parked)) = self.parked.part_from(from, pages, next) {
            next = start + count * PAGE;
            if parked.is_none() {
                self.unmap(start, count * PAGE)?;
            }
        }
        Ok(())
    }

    /// The process's own pages from `at` are free: they go, with what is in them.
    fn drop_own(&mut self, at: u64, pages: u64) -> Result<()> {
        self.free_own(at, pages)?;
        self.empty_freed()
    }

    /// As [`AddressSpace::drop_own`], but those at the guest's addresses may go with the next that do.
    fn free_own(&mut self, at: u64, pages: u64) -> Result<()> {
        let mut next = at;
        while let Some((part, count, place)) = self.owned.cut_from(at, pages, next) {
            next = part + count * PAGE;
            let len = count * PAGE;
            match place {
                Place::Guest { guest, parked } => {
                    if !parked {
                        self.runs.forget_all(guest, count);
                    }
                    self.parked.cut(guest, count);
                    self.free(guest, len)?;
                }
                // The pool's page is the kernel's again, which gives it back with its free memory.
                Place::Shelf | Place::Pool => self.clear_shelf(part, len)?,
            }
        }
        Ok(())
    }

    /// Moves the process's own pages from `at` into the pool, with what is in them. Those that
    /// are mapped stay so, from the pool.
    fn bring(&mut self, pages: u64, at: u64) -> Result<()> {
        let mut next = at;
        while let Some((part, count, place)) = self.owned.part_from(at, pages, next) {
            next = part + count * PAGE;
            let len = count * PAGE;
            match place {
                // A page the process was told of and never had is zeros, with no memory behind.
                None => self.calls.zero(part, len)?,
                Some(Place::Guest { guest, parked }) => {
                    // Read-only while they are copied, so no thread writes what is copied.
                    self.calls.protect(guest, len, Access::READ)?;
                    self.calls.save(guest, len, part)?;
                    if parked {
                        // The guest had nothing there.
                        self.unmap(guest, len)?;
                        self.parked.cut(guest, count);
                        continue;
                    }
                    let mut mapped = guest;
                    while let Some((start, run)) = self.runs.forget_from(guest, count, mapped) {
                        mapped = start + run.pages * PAGE;
                        // The pool's pages replace them in one step.
                        self.show_pool(start, run.pages * PAGE, run.access, run.at)?;
                        let from = Source::Pool;
                        self.runs.add(start, Run { from, ..run });
                    }
                }
                Some(Place::Shelf) => {
                    self.calls.save(self.room.shelf(part), len, part)?;
                    self.clear_shelf(part, len)?;
                }
                // Its bytes are in the pool already.
                Some(Place::Pool) => self.clear_shelf(part, len)?,
            }
        }
        self.owned.cut(at, pages);
        Ok(())
    }

    /// The process's own page at `at` of the pool, which is new, is to have what the one at `from` has.
    /// The change that maps it comes next, nearly always, and has the copy made where it goes.
    fn copy_own(&mut self, at: u64, from: u64) -> Result<()> {
        // A page the process has of its own there already has the other's bytes after.
        self.drop_own(at, 1)?;
        self.copied = Some((at, from));
        Ok(())
    }

    /// Has a copy that no change mapped made on its place on the shelf.
    fn shelve_copied(&mut self) -> Result<()> {
        let Some((at, from)) = self.copied.take() else {
            return Ok(());
        };
        let place = self.room.shelf(at);
        let from = self.address_of(from);
        let came = match from {
            Some(from) => self.calls.come_as(from, place, Access::READ_WRITE)?,
            None => false,
        };
        if !came {
            self.calls
                .map(place, PAGE, Access::READ_WRITE, Shows::Fresh)?;
            if let Some(from) = from {
                self.calls.copy(from, place)?;
            }
        }
        self.owned.put(at, 1, Place::Shelf);
        Ok(())
    }

    /// Where the process has its own page at `at` of the pool. `None` when it was told of the page and
    /// never had it: it is zeros, as a fresh page is.
    fn address_of(&self, at: u64) -> Option<u64> {
        self.own_part(at, at + PAGE).map(|(address, _)| address)
    }

    /// Has a page of the process's own come at the guest's address `to`, where none of its own is, with
    /// what is in the one that is at `from` of the pool.
    fn copy_to(&mut self, from: u64, to: u64, access: Access) -> Result<()> {
        self.look_after(to, PAGE, to, PAGE)?;
        let Some(from) = self.address_of(from) else {
            return self.calls.map(to, PAGE, access, Shows::Fresh);
        };
        if self.calls.come_as(from, to, access)? {
            return Ok(());
        }
        // Made where nobody looks, so no thread sees another thing at `to` than nothing or the copy.
        let scratch = self.room.scratch();
        self.calls
            .map(scratch, PAGE, Access::READ_WRITE, Shows::Fresh)?;
        self.calls.copy(from, scratch)?;
        self.calls.protect_to_move(scratch, PAGE, access)?;
        self.calls.move_pages(scratch, PAGE, to)
    }

    /// Moves the pool's pages from `at` into the process's own memory, with what is in them.
    /// Those that are mapped from the pool at `guest` are the process's own there after; the
    /// others go onto their places on the shelf.
    fn home(&mut self, guest: u64, pages: u64, at: u64) -> Result<()> {
        // Pages the process has of its own there already have the pool's bytes after.
        self.drop_own(at, pages)?;
        // Whether the run from `start` maps the pool's pages that go home, each where it goes.
        let mapped =
            |start: u64, run: &Run| run.from == Source::Pool && run.at == at + (start - guest);
        let attached = self.runs.attached(guest, pages);
        for (start, run) in attached.filter(|(start, run)| mapped(*start, run)) {
            // Read-only while the bytes are copied, so no thread writes what is copied.
            self.calls.protect(start, run.pages * PAGE, Access::READ)?;
        }
        // Where each page goes: its guest address and access, or its place on the shelf.
        let target = |runs: &Runs, page: u64| {
            let to = guest + (page - at);
            (runs.holding(to))
                .filter(|(start, run)| run.from == Source::Pool && run.at + (to - start) == page)
                .map(|(_, run)| (to, run.access))
        };
        let scratch = self.room.scratch();
        let mut chunk = at;
        while chunk < at + pages * PAGE {
            let len = SCRATCH.min(at + pages * PAGE - chunk);
            // Fresh private memory in the scratch area.
            self.calls
                .map(scratch, len, Access::READ_WRITE, Shows::Fresh)?;
            self.calls.load(chunk, len, scratch)?;
            let mut page = chunk;
            while page < chunk + len {
                // Pages that go side by side to the same kind of place, with the same access.
                let first = target(&self.runs, page);
                let mut end = page + PAGE;
                while end < chunk + len {
                    let next = target(&self.runs, end);
                    let together = match (first, next) {
                        (Some((from, access)), Some((to, more))) => {
                            to == from + (end - page) && access == more
                        }
                        (None, None) => true,
                        _ => false,
                    };
                    if !together {
                        break;
                    }
                    end += PAGE;
                }
                let (from, count) = (scratch + (page - chunk), (end - page) / PAGE);
                match first {
                    Some((to, access)) => {
                        // The bytes take the place of the pool's page at the guest address in one
                        // step, and the scratch area keeps an empty mapping.
                        self.calls.protect_to_move(from, end - page, access)?;
                        self.calls.move_pages(from, end - page, to)?;
                        let place = Place::Guest {
                            guest: to,
                            parked: false,
                        };
                        self.owned.put(page, count, place);
                    }
                    None => {
                        self.shelve(from, page, end - page)?;
                        self.owned.put(page, count, Place::Shelf);
                    }
                }
                page = end;
            }
            chunk += len;
        }
        let mut next = guest;
        while let Some((start, run)) = self.runs.attached_from(guest, pages, next) {
            next = start + run.pages * PAGE;
            if mapped(start, &run) {
                self.runs.forget_all(start, run.pages);
                let from = Source::Own;
                self.runs.add(start, Run { from, ..run });
            }
        }
        Ok(())
    }
}

/// Whether the page of the pool at `at` is the one that `run`, which goes at `start`, has at
/// `guest`.
fn stays(start: u64, run: Run, guest: u64, at: u64) -> bool {
    run.from == Source::Own && run.at + (guest - start) == at
}

fn run(pages: u64, from: Source, at: u64, access: Access) -> Run {
    Run {
        pages,
        from,
        at,
        access,
    }
}
