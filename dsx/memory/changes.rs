//! The queue of changes the kernel has made to one process's address space and the process
//! has not applied yet.
//!
//! It lives in pages of the pool that the kernel sets aside for the process, so it needs no
//! memory or handle of its own. One side writes (the kernel's process) and one side reads
//! (the guest process, before its code runs again).
//!
//! The kernel's process reaches the queue through its view of the pool ([`Changes::new`]). On
//! Linux both ends are there: a guest process can reach neither the queue nor the pool, and the
//! kernel's process applies the changes to it from outside.
//!
//! Where a process is given pieces of the pool (Windows), the last words of the queue's pages go
//! the other way: the process names the pieces it has no page of any more ([`Changes::tell_idle`]),
//! and the kernel's process, which alone knows what it queued since, takes them back.
//!
//! Where the kernel's code runs in the process's own compartment, it queues the simplest changes itself
//! ([`Changes::shared`]). Then two sides write, one at a time: whoever has the word
//! [`Changes::turn`], a lock of the kernel's.

use crate::{Access, Change, Pool, PAGE};
#[cfg(windows)]
use std::sync::atomic::AtomicBool;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::Arc;

// Two counters, each of which counts changes since the queue was made. Then, for a queue that the
// kernel's code writes too, the lock and beside it whether that code may ([`Changes::open`]), and how many
// changes the queue holds, and how many were queued up to the last that is more than a note
// ([`Changes::hold`]), and how many up to the last with which that code gave pages back
// ([`Changes::drops_applied`]). Behind them is who is in the compartment ([`Changes::visits`]). Then the
// records. The kernel has the same as `struct hosted_queue`.
const HEADER: u64 = 10;
/// The last of those words.
const NEEDED: u64 = 4;
const DROPPED: u64 = 5;
#[cfg(windows)]
const VISITS: u64 = 6;
const RECORD: u64 = 4;
const WORD: u64 = 8;

/// How many pieces the process can name before the kernel's process heard of them. One that finds
/// no room is named when there is some again.
const NOTES: u64 = if cfg!(windows) { 32 } else { 0 };
/// Two counters, then where each piece is and how many changes the process had applied.
const NOTE_HEADER: u64 = 2;
const NOTE: u64 = 2;
const NOTE_WORDS: u64 = if NOTES == 0 {
    0
} else {
    NOTE_HEADER + NOTES * NOTE
};

/// How many places the kernel's process offers the kernel's code in a process's compartment for new pages, on
/// a host whose processes keep their own pages in slots ([`crate::slots`]): `HOSTED_OFFERS`. They follow the
/// records as `struct hosted_offers`: how many were taken, and a word for each.
pub const OFFERS: usize = if cfg!(target_os = "macos") { 64 } else { 0 };
const OFFER_WORDS: u64 = if OFFERS == 0 { 0 } else { OFFERS as u64 + 1 };

const READ: u64 = 1;
const WRITE: u64 = 1 << 1;
const EXECUTE: u64 = 1 << 2;
const MAP: u64 = 1 << 8;
// The pages are a file's, whose handle is in the upper half of the flags.
const FILE: u64 = 1 << 9;
// The pages are the process's own.
const OWN: u64 = 1 << 10;
const BRING: u64 = 1 << 11;
const DROP: u64 = 1 << 12;
// A piece of the pool, given with the handle in the first field, or taken back.
const GIVE: u64 = 1 << 13;
const TAKE: u64 = 1 << 14;
/// The pages go into the process's own memory ([`Change::Home`]).
const HOME: u64 = 1 << 15;
/// What is there is not written any more ([`Change::ReadOnly`]).
const READ_ONLY: u64 = 1 << 16;
/// A page is a copy of the one in the first field ([`Change::Copy`]).
const COPY: u64 = 1 << 17;
/// With [`GIVE`]: the kernel's code in the process uses the piece ([`Change::Give`]).
const STAYS: u64 = 1 << 18;
/// With [`MAP`] and [`OWN`]: the pages are attached already ([`Change::Noted`]).
const NOTED: u64 = 1 << 19;
/// With [`READ_ONLY`] and [`NOTED`]: the kernel's code did it already ([`Change::Unwritten`]).
const UNWRITTEN: u64 = READ_ONLY | NOTED;
/// There is room for the whole piece of a page ([`Change::Whole`]).
const WHOLE: u64 = 1 << 20;
/// With [`WHOLE`]: and memory for the pages behind that one.
const FILLED: u64 = 1 << 21;

/// Where in the process's own memory pages are, in the upper half of the flags, in pages.
fn slot(own: u64) -> u64 {
    (own / PAGE) << 32
}

fn bits(access: Access) -> u64 {
    (if access.read { READ } else { 0 })
        | (if access.write { WRITE } else { 0 })
        | (if access.execute { EXECUTE } else { 0 })
}

/// What keeps the queue's memory there.
enum Keep {
    /// A view of the whole pool, from byte `at`.
    #[cfg_attr(not(windows), allow(dead_code))]
    Pool(Arc<Pool>, u64),
    /// Memory the caller keeps there.
    Given,
}

/// Whether the kernel's code in the process's compartment may queue changes ([`Changes::open`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Opens {
    No = 0,
    /// A new page has its place by its number.
    ByPage = 1,
    /// It takes one of the places that are offered: `HOSTED_QUEUE_OFFERS`.
    Offered = 2,
}

/// One end of a process's queue of changes.
pub struct Changes {
    base: *mut u8,
    pages: u64,
    capacity: u64,
    /// How many changes this side queued. The count in the queue is for the process, which can
    /// write there too, so the side that queues goes by this one.
    queued: AtomicU64,
    /// The kernel's code writes the queue as well ([`Changes::shared`]), and the count in the queue is
    /// both sides'.
    shared: bool,
    /// How many changes hold for each thread of this process whose code begins to run now, whether or
    /// not those that ran before are done with what went ([`Changes::apply_after`]).
    hold: AtomicU64,
    /// How many of the pieces that the process named this side heard of, for the same reason.
    #[cfg(windows)]
    heard: AtomicU64,
    /// There was no room to name a piece ([`Changes::tell_idle`]): the next thread that would run comes by
    /// there again.
    #[cfg(windows)]
    unnamed: AtomicBool,
    keep: Keep,
}

// SAFETY: the queue's memory is shared with another process and only reached through atomics;
// it stays where it is for as long as the value lives.
unsafe impl Send for Changes {}
// SAFETY: as above.
unsafe impl Sync for Changes {}

impl Drop for Changes {
    fn drop(&mut self) {
        match &self.keep {
            #[cfg(windows)]
            Keep::Pool(pool, at) => pool.unpin(*at, self.pages * PAGE),
            #[cfg(not(windows))]
            Keep::Pool(..) => {}
            Keep::Given => {}
        }
    }
}

impl Changes {
    /// The queue in `pages` committed pages of `pool` from `at`. They are zeroed when the
    /// kernel first hands them out, which is an empty queue.
    pub fn new(pool: Arc<Pool>, at: u64, pages: u64) -> Self {
        let end = (pages.checked_mul(PAGE)).and_then(|len| at.checked_add(len));
        assert!(at % PAGE == 0 && pages > 0 && end.is_some_and(|end| end <= pool.len()));
        // The queue is read where it is whatever the process has attached.
        #[cfg(windows)]
        pool.pin(at, pages * PAGE)
            .expect("the queue's piece of the pool is mapped");
        Self {
            base: pool.address(at),
            pages,
            capacity: Self::capacity_of(pages),
            queued: AtomicU64::new(0),
            shared: false,
            hold: AtomicU64::new(0),
            #[cfg(windows)]
            heard: AtomicU64::new(0),
            #[cfg(windows)]
            unnamed: AtomicBool::new(false),
            keep: Keep::Pool(pool, at),
        }
        .counted()
    }

    /// The queue in the `pages` pages at `base` of this process, which are the queue's pages of
    /// the pool, shared with the kernel's process.
    ///
    /// # Safety
    ///
    /// `base` is page aligned, and the `pages` pages from it stay mapped and are the queue's for
    /// as long as the value lives.
    pub unsafe fn over(base: *mut u8, pages: u64) -> Self {
        assert!(base as u64 % PAGE == 0 && pages > 0);
        Self {
            base,
            pages,
            capacity: Self::capacity_of(pages),
            queued: AtomicU64::new(0),
            shared: false,
            hold: AtomicU64::new(0),
            #[cfg(windows)]
            heard: AtomicU64::new(0),
            #[cfg(windows)]
            unnamed: AtomicBool::new(false),
            keep: Keep::Given,
        }
        .counted()
    }

    /// A queue that nobody queues anything in: that of a process which has none of the kernel's.
    #[cfg(windows)]
    pub fn none() -> Self {
        #[repr(C, align(4096))]
        struct Nothing([AtomicU64; PAGE as usize / 8]);
        static NOTHING: Nothing = Nothing([const { AtomicU64::new(0) }; PAGE as usize / 8]);
        // SAFETY: the page is there for as long as the process, and is only reached through atomics.
        unsafe { Self::over(NOTHING.0.as_ptr().cast_mut().cast(), 1) }
    }

    /// The queue, whose count goes on from what is in it.
    fn counted(self) -> Self {
        let queued = self.word(0).load(Ordering::Acquire);
        self.queued.store(queued, Ordering::Release);
        self.hold.store(self.applied(), Ordering::Release);
        #[cfg(windows)]
        (self.heard).store(self.note(1).load(Ordering::Acquire), Ordering::Release);
        self
    }

    /// The queue, for the kernel's process, where the kernel's code may queue changes too. That code
    /// runs in a compartment of the process, whose host process has the kernel's memory: the count in
    /// the queue is as good as any other word of the kernel's.
    ///
    /// From here on a change is queued, and what depends on how many are queued is decided, by who has
    /// [`Changes::turn`].
    pub fn shared(mut self) -> Self {
        self.shared = true;
        self.word(3).store(self.capacity, Ordering::Release);
        self
    }

    /// Which half of the queue's third word is which.
    fn halves(at: *mut u8) -> [*mut u32; 2] {
        let word = at.wrapping_add((2 * WORD) as usize).cast::<u32>();
        [word, word.wrapping_add(1)]
    }

    /// The lock of the queue that begins at `base`, a word that is one of the kernel's own locks. It is
    /// there as long as the queue's pages are, also where the queue has no value here.
    pub fn turn(base: *mut u8) -> *const AtomicU32 {
        Self::halves(base)[0].cast()
    }

    /// The words of the offers of a queue of `pages` pages that begins at `base`: how many were taken, and
    /// then each. For who has [`Changes::turn`].
    ///
    /// # Safety
    ///
    /// The queue's pages are committed ones of the kernel's memory, and stay for as long as the words.
    pub unsafe fn offers<'a>(base: *mut u8, pages: u64) -> &'a [AtomicU64] {
        let at = HEADER + Self::capacity_of(pages) * RECORD;
        // SAFETY: the words are in those pages, and both sides reach them as atomics alone.
        unsafe {
            let first = base.add((at * WORD) as usize).cast::<AtomicU64>();
            std::slice::from_raw_parts(first, OFFER_WORDS as usize)
        }
    }

    /// Says whether the kernel's code may queue changes by itself in the queue that begins at `base`:
    /// none waits behind the queue, and the process reads it. For who has [`Changes::turn`].
    ///
    /// # Safety
    ///
    /// `base` is the beginning of a queue's pages, committed ones of the kernel's memory.
    pub unsafe fn open(base: *mut u8, open: Opens) {
        // SAFETY: the word is in those pages, and both sides reach it as an atomic alone.
        let word = unsafe { &*Self::halves(base)[1].cast::<AtomicU32>() };
        word.store(open as u32, Ordering::Release);
    }

    fn capacity_of(pages: u64) -> u64 {
        (pages * PAGE / WORD - HEADER - NOTE_WORDS - OFFER_WORDS) / RECORD
    }

    /// How many changes the queue holds when nothing is read.
    pub fn capacity(&self) -> u64 {
        self.capacity
    }

    fn word(&self, index: u64) -> &AtomicU64 {
        debug_assert!(index * WORD < self.pages * PAGE);
        // SAFETY: the word is inside the queue's pages, which stay mapped while the value lives;
        // they are page aligned, so every word is aligned, and an atomic is valid for any bytes.
        unsafe { &*self.base.add((index * WORD) as usize).cast::<AtomicU64>() }
    }

    fn record(&self, number: u64, field: u64) -> &AtomicU64 {
        self.word(HEADER + (number % self.capacity) * RECORD + field)
    }

    /// Adds a change. `false` when the queue is full: the process has to apply what is
    /// queued first.
    pub fn push(&self, change: Change) -> bool {
        let (written, read) = (self.written(), self.word(1).load(Ordering::Acquire));
        if written.wrapping_sub(read) >= self.capacity {
            return false;
        }
        let (guest, pages, at, flags) = match change {
            Change::Map {
                guest,
                pages,
                at,
                access,
            } => (guest, pages, at, MAP | bits(access)),
            Change::MapFile {
                guest,
                pages,
                file,
                at,
                access,
            } => (
                guest,
                pages,
                at,
                MAP | FILE | bits(access) | (file as u64) << 32,
            ),
            Change::MapOwn {
                guest,
                pages,
                at,
                own,
                access,
            } => (guest, pages, at, MAP | OWN | bits(access) | slot(own)),
            Change::Noted {
                guest,
                pages,
                at,
                own,
                access,
            } => (
                guest,
                pages,
                at,
                MAP | OWN | NOTED | bits(access) | slot(own),
            ),
            Change::Whole {
                guest,
                at,
                own,
                filled,
            } => {
                let filled = if filled { FILLED } else { 0 };
                (guest, 1, at, WHOLE | filled | slot(own))
            }
            Change::Unmap { guest, pages } => (guest, pages, 0, 0),
            Change::ReadOnly { guest, pages } => (guest, pages, 0, READ_ONLY),
            Change::Unwritten { guest, pages } => (guest, pages, 0, UNWRITTEN),
            Change::Taken { guest, pages } => (guest, pages, 0, NOTED),
            Change::Bring {
                guest,
                pages,
                at,
                own,
            } => (guest, pages, at, BRING | slot(own)),
            Change::Drop { pages, at, own } => (0, pages, at, DROP | slot(own)),
            Change::Give {
                at,
                handle,
                stays,
                there,
            } => (
                handle,
                u64::from(there),
                at,
                GIVE | if stays { STAYS } else { 0 },
            ),
            Change::Take { at } => (0, 0, at, TAKE),
            Change::Home {
                guest,
                pages,
                at,
                own,
            } => (guest, pages, at, HOME | slot(own)),
            Change::Copy { at, from } => (from, 1, at, COPY),
        };
        for (field, value) in [guest, pages, at, flags].into_iter().enumerate() {
            self.record(written, field as u64)
                .store(value, Ordering::Relaxed);
        }
        self.queued
            .store(written.wrapping_add(1), Ordering::Release);
        self.word(0)
            .store(written.wrapping_add(1), Ordering::Release);
        // Behind the count: what has to be applied is there to be taken.
        if !change.is_note() {
            self.word(NEEDED)
                .store(written.wrapping_add(1), Ordering::Release);
        }
        true
    }

    /// Word `index` of those that go from the process to the kernel's process.
    #[cfg(windows)]
    fn note(&self, index: u64) -> &AtomicU64 {
        self.word(self.pages * PAGE / WORD - NOTE_WORDS + index)
    }

    /// Names the piece of the pool at `piece`, which the process was given and has no page of
    /// after the changes it applied so far. `false` when there is no room for it. For the process,
    /// between two [`Changes::apply`].
    #[cfg(windows)]
    pub fn tell_idle(&self, piece: u64) -> bool {
        let told = self.note(0).load(Ordering::Relaxed);
        if told.wrapping_sub(self.note(1).load(Ordering::Acquire)) >= NOTES {
            // Named by the next one that comes by, if there is room then.
            self.unnamed.store(true, Ordering::Release);
            return false;
        }
        let at = NOTE_HEADER + (told % NOTES) * NOTE;
        self.note(at).store(piece, Ordering::Relaxed);
        self.note(at + 1).store(self.applied(), Ordering::Relaxed);
        self.note(0).store(told.wrapping_add(1), Ordering::Release);
        true
    }

    /// The next piece that the process named, and how many changes it had applied by then: one that
    /// was queued after those may have it use the piece again. For the side that queues, which
    /// believes neither value: the process can write anything there.
    #[cfg(windows)]
    pub fn idle(&self) -> Option<(u64, u64)> {
        let heard = self.heard.load(Ordering::Relaxed);
        if self.note(0).load(Ordering::Acquire) == heard {
            return None;
        }
        let at = NOTE_HEADER + (heard % NOTES) * NOTE;
        let told = (
            self.note(at).load(Ordering::Relaxed),
            self.note(at + 1).load(Ordering::Relaxed),
        );
        self.heard.store(heard.wrapping_add(1), Ordering::Relaxed);
        self.note(1).store(heard.wrapping_add(1), Ordering::Release);
        Some(told)
    }

    /// No process names a piece where none is given any.
    #[cfg(not(windows))]
    pub fn idle(&self) -> Option<(u64, u64)> {
        None
    }

    /// How many more changes the queue takes now.
    pub fn room(&self) -> u64 {
        let (written, read) = (self.written(), self.word(1).load(Ordering::Acquire));
        self.capacity.saturating_sub(written.wrapping_sub(read))
    }

    /// How many changes this side, or both ([`Changes::shared`]), queued since the queue was made.
    pub fn written(&self) -> u64 {
        match self.shared {
            true => self.word(0).load(Ordering::Acquire),
            false => self.queued.load(Ordering::Acquire),
        }
    }

    /// Whether the process has applied the first `before` changes, by its own count of them, which
    /// it cannot have right when it counts more than were queued. For the side that queues.
    pub fn applied_since(&self, before: u64) -> bool {
        // What is applied first: more may be queued and applied meanwhile, never fewer.
        let applied = self.applied();
        let written = self.written();
        written.wrapping_sub(applied) <= written.wrapping_sub(before)
    }

    /// How many changes the process has applied since the queue was made: those it took with
    /// [`Changes::apply`] and is done with. The first [`Changes::written`] ones, when it is that
    /// many or more, as counters that wrap compare.
    pub fn applied(&self) -> u64 {
        self.word(1).load(Ordering::Acquire)
    }

    /// Whether the process has applied every [`Change::Drop`] that the kernel's code queued by itself. The side
    /// that queues knows of its own.
    pub fn drops_applied(&self) -> bool {
        // Counters that wrap, as in [`Changes::hold`].
        let last = self.word(DROPPED).load(Ordering::Acquire);
        self.applied().wrapping_sub(last) < 1 << 63
    }

    /// The changes the process may not have applied yet, oldest first, for the side that queues,
    /// which queues none meanwhile and knows that the first `known` are applied. The process can
    /// write anything into the records and its count, so this is a full queue at most, and may
    /// say something wrong of the process's own changes.
    pub fn waiting(&self, known: Option<u64>) -> impl Iterator<Item = Change> + '_ {
        let (written, applied) = (self.written(), self.applied());
        let count = (written.wrapping_sub(applied))
            .min(known.map_or(u64::MAX, |known| written.wrapping_sub(known)))
            .min(self.capacity);
        Taken {
            queue: self,
            next: written.wrapping_sub(count),
            end: written,
        }
    }

    /// Has `apply` apply every queued change, oldest first, then says they are applied. One
    /// caller at a time. Until `apply` returns, the kernel's side still counts them as queued:
    /// it reads or writes a page of the process's own only once the change that gave back the
    /// memory the page was in before is applied.
    ///
    /// The changes are read from the queue's records one at a time as `apply` goes through them,
    /// into no memory of their own.
    pub fn apply<R>(&self, apply: impl FnOnce(Taken<'_>) -> R) -> R {
        self.apply_after(|taken, _| apply(taken))
    }

    /// As [`Changes::apply`], with a call for `apply` to make when the changes hold for each thread of
    /// the process whose code begins to run from then on, while it goes on to wait for those that ran
    /// before. [`Changes::hold`] says so from there on. The kernel's side still counts the changes as
    /// queued until `apply` returns: what they took away may be in use until then.
    pub fn apply_after<R>(&self, apply: impl FnOnce(Taken<'_>, &dyn Fn()) -> R) -> R {
        // Whoever applies names the pieces after it.
        #[cfg(windows)]
        self.unnamed.store(false, Ordering::Release);
        let taken = self.taken();
        let read = taken.end;
        let hold = || self.hold.store(read, Ordering::Release);
        let applied = apply(taken, &hold);
        self.word(1).store(read, Ordering::Release);
        hold();
        applied
    }

    /// As [`Changes::apply`], for a process that is sent the files its changes name beside the
    /// queue: `files` puts those that were sent where `state` finds them, and `apply` goes
    /// through the changes with it.
    ///
    /// The kernel's side sends a file before it queues the first change that names it, and it
    /// may do both at any moment. So which changes are applied is settled first, and the files
    /// are taken after: those of every one of these changes are there by then. A file and a
    /// change that come later wait for the next time. The other way round, a change that came
    /// between the two would name a file that is not there.
    pub fn apply_with_files<S, R, E>(
        &self,
        state: &mut S,
        files: impl FnOnce(&mut S) -> Result<(), E>,
        apply: impl FnOnce(&mut S, Taken<'_>) -> Result<R, E>,
    ) -> Result<R, E> {
        self.apply(|taken| {
            files(state)?;
            apply(state, taken)
        })
    }

    /// Whether every change queued so far holds for a thread of this process whose code begins to run
    /// now. For the side that applies. A thread that sees this sees all that was done for it. What is only
    /// to be noted ([`Change::Noted`]) holds as it is queued.
    pub fn hold(&self) -> bool {
        let needed = self.word(NEEDED).load(Ordering::Acquire);
        // Counters that wrap: it holds for all before the last that is needed, or for more.
        !self.unnamed() && self.hold.load(Ordering::Acquire).wrapping_sub(needed) < 1 << 63
    }

    /// Whether a piece is still to be named ([`Changes::tell_idle`]).
    fn unnamed(&self) -> bool {
        #[cfg(windows)]
        return self.unnamed.load(Ordering::Acquire);
        #[cfg(not(windows))]
        false
    }

    /// Three words that the process and the kernel's code in its compartment keep there about each other, for as
    /// long as this is there: how often a thread began to run code in the compartment, how often one was done with
    /// that, and how often the kernel's code took something from the process's page tables itself.
    #[cfg(windows)]
    pub fn visits(&self) -> *const [AtomicU64; 3] {
        (self.word(VISITS) as *const AtomicU64).cast()
    }

    /// Whether a change that was queued so far is still to be applied, by whoever asks. It is not only
    /// that a piece could not be named ([`Changes::tell_idle`]): the kernel alone can change that, and has
    /// to hear from a thread first.
    pub fn behind(&self) -> bool {
        // Not [`Changes::written`], which the side that applies does not count.
        !self.hold() && self.applied() != self.word(0).load(Ordering::Acquire)
    }

    /// Takes every queued change, oldest first.
    ///
    /// The values come from memory another process writes. A record that is no change the
    /// writer could have queued (not whole pages, or pages outside the pool) ends the
    /// process's run through [`crate::AddressSpace::apply`], which refuses it.
    pub fn take(&self) -> Vec<Change> {
        self.apply(|taken| taken.collect())
    }

    /// The queued changes, oldest first: no more than a full queue, whatever the counters say.
    fn taken(&self) -> Taken<'_> {
        let (written, read) = (
            self.word(0).load(Ordering::Acquire),
            self.word(1).load(Ordering::Relaxed),
        );
        let count = written.wrapping_sub(read).min(self.capacity);
        Taken {
            queue: self,
            next: read,
            end: read.wrapping_add(count),
        }
    }

    /// The change in the record of `number`.
    fn change(&self, number: u64) -> Change {
        let field = |field| self.record(number, field).load(Ordering::Relaxed);
        let (guest, pages, at, flags) = (field(0), field(1), field(2), field(3));
        let own = (flags >> 32) * PAGE;
        let access = Access {
            read: flags & READ != 0,
            write: flags & WRITE != 0,
            execute: flags & EXECUTE != 0,
        };
        if flags & MAP != 0 && flags & FILE != 0 {
            Change::MapFile {
                guest,
                pages,
                file: (flags >> 32) as u32,
                at,
                access,
            }
        } else if flags & MAP != 0 && flags & OWN != 0 && flags & NOTED != 0 {
            Change::Noted {
                guest,
                pages,
                at,
                own,
                access,
            }
        } else if flags & WHOLE != 0 {
            Change::Whole {
                guest,
                at,
                own,
                filled: flags & FILLED != 0,
            }
        } else if flags & MAP != 0 && flags & OWN != 0 {
            Change::MapOwn {
                guest,
                pages,
                at,
                own,
                access,
            }
        } else if flags & MAP != 0 {
            Change::Map {
                guest,
                pages,
                at,
                access,
            }
        } else if flags & BRING != 0 {
            Change::Bring {
                guest,
                pages,
                at,
                own,
            }
        } else if flags & HOME != 0 {
            Change::Home {
                guest,
                pages,
                at,
                own,
            }
        } else if flags & DROP != 0 {
            Change::Drop { pages, at, own }
        } else if flags & GIVE != 0 {
            Change::Give {
                at,
                handle: guest,
                stays: flags & STAYS != 0,
                there: pages as u16,
            }
        } else if flags & TAKE != 0 {
            Change::Take { at }
        } else if flags & COPY != 0 {
            Change::Copy { at, from: guest }
        } else if flags & READ_ONLY != 0 {
            match flags & NOTED {
                0 => Change::ReadOnly { guest, pages },
                _ => Change::Unwritten { guest, pages },
            }
        } else if flags & NOTED != 0 {
            Change::Taken { guest, pages }
        } else {
            Change::Unmap { guest, pages }
        }
    }
}

/// The changes [`Changes::apply`] has applied, read from the queue's records as they are gone
/// through, oldest first.
pub struct Taken<'a> {
    queue: &'a Changes,
    next: u64,
    end: u64,
}

impl Iterator for Taken<'_> {
    type Item = Change;

    fn next(&mut self) -> Option<Change> {
        if self.next == self.end {
            return None;
        }
        let change = self.queue.change(self.next);
        self.next = self.next.wrapping_add(1);
        Some(change)
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        let left = self.end.wrapping_sub(self.next) as usize;
        (left, Some(left))
    }
}

impl ExactSizeIterator for Taken<'_> {}
