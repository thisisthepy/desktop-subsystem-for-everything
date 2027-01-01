//! A compartment as a host's hypervisor holds it: a partition with nothing in it but the memory
//! attached to it, and virtual processors for the threads that run ([`processors`]).
//!
//! What a partition holds of the computer's memory stays while it exists (about 2 MiB on
//! Windows), and most processes wait nearly all the time. So it can go while no thread uses it
//! ([`Compartment::rest`]). What is attached is remembered beside it, and the first thread that
//! runs again makes another, to which each piece of memory is attached when the code first
//! reaches for it.
//!
//! The process's memory is attached in blocks ([`crate::blocks`]), and the page tables lead from
//! the process's addresses to the pages in them ([`crate::tables`]). How an entry of those tables
//! looks is the processor's own ([`Format`]).
//!
//! The rules are the same under every hypervisor and on every processor; the calls that make a
//! partition, attach memory, move registers and run a processor are each host's [`Hypervisor`].
//!
//! [`processors`]: crate::processors

use crate::blocks::{Blocks, BLOCK};
use crate::processors::{Processor, Processors, Seat, Seats, UNSET};
use crate::tables::{Format, Tables};
use crate::SyscallTrap;
use dsx_memory::{Access, Memory};
use std::collections::BTreeMap;
use std::marker::PhantomData;
use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, RwLock, RwLockReadGuard};
use std::time::Duration;

/// The size of a page the page tables lead to.
const PAGE: u64 = 0x1000;

/// A call to the host's hypervisor that failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Error {
    /// The name of the call.
    pub call: &'static str,
    /// The host's own error code.
    pub code: i32,
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} failed with {:#010x}", self.call, self.code as u32)
    }
}

impl std::error::Error for Error {}

/// What the host says when it does not give a part of a file to attach.
impl From<std::io::Error> for Error {
    fn from(error: std::io::Error) -> Self {
        Self {
            call: "showing a part of a file",
            code: error.raw_os_error().unwrap_or(0),
        }
    }
}

/// What an attach fails with when the compartment has no addresses left.
const FULL: Error = Error {
    call: "making room for more of a process's memory",
    code: 0,
};

/// What an attach fails with when the memory does not start or end where the hypervisor can
/// attach it: at a multiple of [`Hypervisor::GRAIN`].
const UNALIGNED: Error = Error {
    call: "attaching memory that does not start and end on a page of the host's",
    code: 0,
};

/// What a compartment takes of its process's memory, in bytes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Takes {
    /// The page tables below the top one.
    pub tables: usize,
    /// What was in them, while they are folded.
    pub folded: usize,
    /// How many threads have no processor and keep their registers.
    pub waiting: usize,
    /// Those registers.
    pub registers: usize,
}

/// What a hypervisor does for a compartment: one partition, and its processors by index.
///
/// # Safety
///
/// An implementation runs code only in the memory it was given with [`Hypervisor::map`].
pub(crate) unsafe trait Hypervisor: Sized + Send + Sync {
    /// A thread's registers, kept beside the processors while another thread has its processor.
    type Saved: Send;
    /// A register of the processor, by the name the hypervisor's interface maps.
    type Reg: Copy;
    /// The value of a register.
    type Value;
    /// Why a thread's code left its compartment, as the hypervisor says it.
    type Left;
    /// How the processor reads its page tables.
    type Format: Format;
    /// What a thread of the compartment is tied to: `()` where any host thread may run it, and a
    /// type that is not `Send` where only the host thread that made it may ([`Hypervisor::BOUND`]).
    type Affinity;

    /// Whether a processor answers only the host thread that made it. Then a thread stays on its
    /// host thread, a processor is never taken from another host thread, and each host thread
    /// gives up its own ([`crate::processors`]).
    const BOUND: bool;

    /// Whether a processor that is made has [`Hypervisor::forget`] run before its first code.
    const FORGETS_FIRST: bool;

    /// Whether a processor that is made after memory went from the partition, or was replaced under it, may
    /// still reach the old memory, until one that was there before ran an instruction
    /// ([`Hypervisor::passes`]).
    const LATER_ONES_REMEMBER: bool = false;

    /// Whether a processor that another thread had before forgets where the page tables led as a thread
    /// comes to it. The guest's kernel then knows of each thread what its processor may still remember.
    const FORGETS_FOR_ANOTHER: bool;

    /// The size of the host's pages: where memory that [`Hypervisor::map`] takes starts and ends.
    const GRAIN: u64;

    /// Whether this computer can make partitions at all, for this program.
    fn available() -> bool;

    /// The most processors one partition has.
    fn most() -> u32;

    /// A partition with no memory and no processors, whose threads leave it at a system call the
    /// way `trap` says.
    fn new(trap: SyscallTrap) -> Result<Self, Error>;

    /// Has the partition see the `len` bytes at `memory` at `at`, for writing too with `write`.
    ///
    /// # Safety
    /// The memory stays valid until [`Hypervisor::unmap`] or the partition goes.
    unsafe fn map(&self, at: u64, memory: *mut u8, len: u64, write: bool) -> Result<(), Error>;

    /// What processor `index` did since it was made, by the hypervisor's own count: how long it ran, how much
    /// of that was the hypervisor's own code, how often the code touched a page that the hypervisor had yet to
    /// take up, and how long that took. In nanoseconds. `None` where the hypervisor does not count that.
    #[cfg(feature = "counts")]
    fn counted(&self, _index: u32) -> Option<[u64; 4]> {
        None
    }

    /// Has the partition see nothing at the `len` bytes from `at`, which [`Hypervisor::map`]
    /// attached in one piece.
    fn unmap(&self, at: u64, len: u64) -> Result<(), Error>;

    /// Has the hypervisor take up pages the code was just given, before the code touches them:
    /// `ranges` of the partition, each with its length, in one call. A hypervisor that takes them
    /// up only at the touch has nothing to do. An error when it did not take up some of them, which it
    /// then does at the touch. All of them are attached ([`Hypervisor::map`]).
    fn populate(&self, _ranges: &[(u64, u64)], _write: bool) -> Result<(), Error> {
        Ok(())
    }

    /// Makes processor `index`, one where none is.
    fn make(&self, index: u32) -> Result<(), Error>;

    /// Undoes [`Hypervisor::make`], on the host thread that made the processor. Only a
    /// [`Hypervisor::BOUND`] hypervisor's processors go before their partition.
    fn unmake(&self, index: u32) -> Result<(), Error>;

    /// Takes the thread on processor `index` out of its run, or has its next run return at once.
    /// A processor that is not there any more is not taken out of anything.
    fn cancel(&self, index: u32) -> Result<(), Error>;

    /// The registers of the thread on processor `index`, to be put on another one.
    fn save(&self, index: u32) -> Result<Self::Saved, Error>;

    /// Puts a thread's registers on processor `index`.
    fn put(&self, index: u32, saved: &Self::Saved) -> Result<(), Error>;

    /// How many bytes of this process's memory `saved` takes beside the value itself.
    fn kept(_saved: &Self::Saved) -> usize {
        0
    }

    /// Runs processor `index` once, until the hypervisor returns.
    fn run(&self, index: u32) -> Result<Ran<Self::Left>, Error>;

    /// Has processor `index` forget where the page tables led, as the processor does when its
    /// own kernel tells it to. `Some` with an address of the compartment where the partition has
    /// no memory that it needs for that; it forgets once that is attached.
    fn forget(&self, index: u32) -> Result<Option<u64>, Error>;

    /// As [`Hypervisor::forget`], for a thread that changes to other page tables before anything else
    /// ([`Thread::forgets_itself`]). False where that is not enough this time.
    fn forgets_with_tables(&self, index: u32) -> bool;

    /// What the code on processor `index` gives the processor to change to the guest kernel's page tables,
    /// and what to change to the process's.
    #[cfg(target_arch = "x86_64")]
    fn tables(&self, index: u32) -> [u64; 2];

    /// Has processor `index` run an instruction of the compartment's own, and leaves its registers as they
    /// were. A cancel that comes meanwhile is lost. Or says where in the compartment it needs memory that is
    /// not attached: it ran nothing then.
    fn passes(&self, _index: u32) -> Result<Option<u64>, Error> {
        Ok(None)
    }

    /// Why the thread on processor `index` left, when a stop takes it out before its code runs.
    fn stopped(&self, index: u32) -> Result<Self::Left, Error>;

    /// Whether the processor may remember less of the page tables than they allow now, after
    /// the code left for `left`: the processor said the code was refused by an entry that is
    /// there.
    fn outdated(left: &Self::Left) -> bool;

    /// How often the counter of a processor became another one than the one its host looked at,
    /// as a number that is another one each time: the computer slept. It is asked before every
    /// run. Where the counter stays the host's, always the same.
    fn clock() -> u32 {
        0
    }

    /// Has the counter that the code on processor `index` reads be the host's, as near as
    /// [`crate::counter`] says, and has it say that it is the one of `clock`; or has it say
    /// that it is not. `false` where that could not be told now, as where the host was busy: it may be
    /// another time.
    fn set_clock(&self, _index: u32, _clock: u32) -> Result<bool, Error> {
        Ok(true)
    }

    /// The values of `registers` on processor `index`, in their order.
    fn get(&self, index: u32, registers: &[Self::Reg]) -> Result<Vec<u64>, Error>;

    /// Sets each register on processor `index` to its value.
    fn set(&self, index: u32, registers: &[(Self::Reg, Self::Value)]) -> Result<(), Error>;

    /// The floating point and vector registers of processor `index`, in the hypervisor's form.
    fn area(&self, index: u32) -> Result<Vec<u8>, Error>;

    /// Replaces the floating point and vector registers of processor `index` with ones in the
    /// hypervisor's form.
    fn set_area(&self, index: u32, area: &[u8]) -> Result<(), Error>;
}

/// What one run of a processor came to.
pub(crate) enum Ran<L> {
    /// The hypervisor answered something itself: the code runs on. The Windows Hypervisor
    /// Platform on ARM64 answers everything it does not hand its host without returning.
    #[cfg_attr(all(windows, target_arch = "aarch64"), allow(dead_code))]
    Again,
    /// The code left the compartment.
    Left(L),
    /// The code reached `at` of the compartment, where the partition has no memory. `unless` is
    /// why it left if nothing is attached there.
    Memory { at: u64, unless: L },
    /// A cancel took the code out. `stopped` is why it left if the cancel was for this thread.
    Canceled { stopped: L },
}

/// What the process and the kernel's code in its compartment tell each other, in the kernel's memory. That code
/// takes entries out of the page tables itself, or rights, while the only thread in the compartment is its own:
/// nobody else is to be told to forget them then.
///
/// It changes the entries, then counts that it did, and then looks who is there. A thread that begins to run
/// counts itself, and then looks at what was taken. So one of the two sees the other, and a thread that the
/// kernel's code did not see has its processor forget before it runs.
#[derive(Clone, Copy)]
pub(crate) struct Visits<'a>(&'a [AtomicU64; 3]);

impl Visits<'_> {
    /// A thread begins to run on a processor, or somebody else is about to have entries be other than the
    /// kernel's code finds them.
    fn begin(self) {
        self.0[0].fetch_add(1, Ordering::SeqCst);
    }

    /// The same is over.
    fn end(self) {
        self.0[1].fetch_add(1, Ordering::SeqCst);
    }

    /// How often the kernel's code took something away.
    pub(crate) fn took(self) -> u64 {
        self.0[2].load(Ordering::SeqCst)
    }
}

/// The ways from the process's addresses to its memory.
pub(crate) struct Ways<F> {
    pub(crate) tables: Tables<F>,
    blocks: Blocks,
    /// A processor may remember a way that is not there any more.
    stale: bool,
    /// What the hypervisor is to take up before the code touches it.
    given: Vec<Given>,
    /// Entries that are out of the tables while a thread finds which of them it used.
    hidden: Vec<(u64, u64)>,
    /// That is counted in [`Visits`].
    hides: bool,
}

impl<F: Format> Ways<F> {
    /// No ways yet, and room for the process's memory up to `end` of the compartment.
    pub(crate) fn new(end: u64) -> Self {
        Ways {
            tables: Tables::new(),
            blocks: Blocks::new(F::TABLES_END, end),
            stale: false,
            given: Vec::new(),
            hidden: Vec::new(),
            hides: false,
        }
    }

    /// Forgets what was given in `len` bytes from `guest`: something else is there now, or
    /// nothing, and what was is not to take memory again.
    fn not_given(&mut self, guest: u64, len: u64) {
        (self.given).retain(|one| one.guest + one.len <= guest || guest + len <= one.guest);
    }

    /// Has the hidden entries be there again. A thread that did not use them yet hides them
    /// once more.
    fn show(&mut self) {
        for (guest, entry) in self.hidden.drain(..) {
            self.tables.show(guest, entry);
        }
    }
}

/// Pages the code was given at `guest`, which are at `at` of the compartment.
struct Given {
    guest: u64,
    at: u64,
    len: u64,
    write: bool,
}

/// The most ranges that wait to be taken up. Pages of a process's own lie wherever the kernel had
/// one free, so one pass can have as many ranges as pages.
const GIVEN: usize = 64;

pub struct Compartment<H: Hypervisor> {
    trap: SyscallTrap,
    /// `None` while the compartment rests. Whoever uses the partition holds this for reading,
    /// also for as long as a thread's code runs.
    partition: RwLock<Option<Partition<H>>>,
    /// Held by whoever makes the partition again. Without it a second one would wait to write
    /// until the first one's code leaves, and nobody could stop that code meanwhile.
    waking: Mutex<()>,
    /// The memory that is attached, by where it is in the compartment.
    regions: Mutex<BTreeMap<u64, Region>>,
    /// The page tables, which are folded while the compartment rests. Taken before the
    /// partition and the regions, and held by whoever makes the partition stand or go: no
    /// partition stands over folded tables.
    ways: Mutex<Ways<H::Format>>,
    /// What every processor goes to the handler of an exception by, and whether it writes there
    /// ([`Compartment::on_way_to_handler`]).
    on_the_way: Mutex<Vec<(u64, u64, bool)>>,
    seats: Seats<H::Saved>,
    /// How often the processors were told to forget the ways their page tables led.
    forgets: AtomicU64,
    /// Where [`Visits`] is, or nowhere.
    visits: AtomicPtr<[AtomicU64; 3]>,
    /// What of [`Visits::took`] every processor forgot, or was told to.
    settled: AtomicU64,
    /// Where the one who tells waits for the threads that were inside.
    followed: (Mutex<()>, Condvar),
    #[cfg(feature = "counts")]
    settling: [AtomicU64; 6],
}

/// What a compartment's settling was made of since it was asked before. Times are in nanoseconds.
#[cfg(feature = "counts")]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Settling {
    /// The pages the hypervisor was asked to take up, by how often, and the time.
    pub filled: u64,
    pub filling: u64,
    /// How often processors were told to forget, the time until none remembered, and how many
    /// were taken out of their code for it.
    pub forgot: u64,
    pub forgetting: u64,
    pub canceled: u64,
    /// Of the first, the calls after which some of the pages were not taken up.
    pub unfilled: u64,
}

/// Keeps the compartment from resting.
pub(crate) struct Awake<'a, H: Hypervisor>(
    #[allow(dead_code)] RwLockReadGuard<'a, Option<Partition<H>>>,
);

/// How often the kernel's code leaves a partition for the time before its processors
/// say how their counter goes with the host's ([`Thread::misses_clock`]).
const CLOCKS_MISSED: u64 = 32;

/// How many processors that nobody uses are worth another partition ([`Compartment::rest_with_many`]): the
/// hypervisor keeps more than 2 MiB for them.
const MANY: usize = 4;

/// The hypervisor's part of a compartment.
pub(crate) struct Partition<H> {
    pub(crate) hypervisor: H,
    processors: Processors,
    /// The [`Hypervisor::clock`] when the partition was made.
    clock_made: u64,
    /// The one when the code last asked for the time ([`Thread::wants_clock`]), or [`UNSET`].
    clock_wanted: AtomicU64,
    /// How often the code left the compartment for the time ([`Thread::misses_clock`]).
    clock_missed: AtomicU64,
    /// How often that is to have been before it is found out how the counter goes with the host's.
    clock_after: AtomicU64,
    /// Whether that was tried, and could not be told.
    clock_failed: AtomicBool,
    /// How often it was tried anew. Each processor does what it does for the first of them for each.
    clock_tries: AtomicU64,
}

/// Host memory that is attached to a compartment.
struct Region {
    memory: *mut u8,
    len: u64,
    write: bool,
    /// Whether the partition has it already.
    there: bool,
    /// Whether it is addresses, of which some have no memory ([`Compartment::attach_addresses`]).
    sparse: bool,
}

// SAFETY: an address that only the hypervisor is given.
unsafe impl Send for Region {}

/// A processor while a thread uses it, and the partition with it.
pub(crate) struct Held<'a, H: Hypervisor> {
    partition: RwLockReadGuard<'a, Option<Partition<H>>>,
    seats: &'a Seats<H::Saved>,
    pub(crate) index: u32,
    place: usize,
}

impl<H: Hypervisor> Held<'_, H> {
    pub(crate) fn partition(&self) -> &Partition<H> {
        let partition = self.partition.as_ref();
        partition.expect("a thread on a processor has a partition")
    }

    fn processor(&self) -> &Processor {
        self.partition().processors.processor(self.index)
    }
}

impl<H: Hypervisor> Drop for Held<'_, H> {
    fn drop(&mut self) {
        let partition = self.partition();
        let hypervisor = &partition.hypervisor;
        (partition.processors).rest(hypervisor, self.seats, self.index, self.place);
    }
}

impl<H: Hypervisor> Partition<H> {
    fn new(trap: SyscallTrap) -> Result<Self, Error> {
        Ok(Partition {
            hypervisor: H::new(trap)?,
            processors: Processors::new::<H>(),
            clock_made: H::clock().into(),
            clock_wanted: AtomicU64::new(UNSET),
            clock_missed: AtomicU64::new(0),
            clock_after: AtomicU64::new(CLOCKS_MISSED),
            clock_failed: AtomicBool::new(false),
            clock_tries: AtomicU64::new(0),
        })
    }

    /// The code left for the time. Each processor says from its next run on how its counter goes with
    /// the host's, `at_once` or once that came often. Where it could not be told it is tried again, when
    /// the code left as often once more as until then: so the tries never cost much more than what they
    /// would save, and a host that was busy once does not have the code leave for good.
    #[cfg_attr(target_arch = "aarch64", allow(dead_code))]
    fn misses_clock(&self, at_once: bool) {
        let missed = self.clock_missed.fetch_add(1, Ordering::Relaxed) + 1;
        let failed = self.clock_failed.load(Ordering::Relaxed);
        if missed < self.clock_after.load(Ordering::Relaxed) && (failed || !at_once) {
            return;
        }
        if self.clock_failed.swap(false, Ordering::Relaxed) {
            self.clock_tries.fetch_add(1, Ordering::Relaxed);
        }
        (self.clock_wanted).store(H::clock().into(), Ordering::Relaxed);
    }

    /// It could not be told now how a processor's counter goes with the host's.
    fn clock_fails(&self) {
        let missed = self.clock_missed.load(Ordering::Relaxed);
        let after = 2 * missed.max(CLOCKS_MISSED);
        self.clock_after.store(after, Ordering::Relaxed);
        // No other processor tries it before.
        self.clock_wanted.store(UNSET, Ordering::Relaxed);
        self.clock_failed.store(true, Ordering::Relaxed);
    }

    /// Attaches a region at `at`.
    fn map(&self, at: u64, region: &mut Region) -> Result<(), Error> {
        // SAFETY: whoever attached the memory keeps it valid until it is detached.
        unsafe {
            self.hypervisor
                .map(at, region.memory, region.len, region.write)?;
        }
        region.there = true;
        Ok(())
    }
}

impl<H: Hypervisor> Compartment<H> {
    pub fn new(trap: SyscallTrap, ways: Ways<H::Format>) -> Result<Self, Error> {
        Ok(Self::with(trap, ways, Some(Partition::new(trap)?)))
    }

    /// A compartment that rests from the start: its partition is made by the first call that
    /// needs it ([`Compartment::awake`]), on whichever thread makes that call first.
    pub fn resting(trap: SyscallTrap, ways: Ways<H::Format>) -> Self {
        Self::with(trap, ways, None)
    }

    fn with(trap: SyscallTrap, ways: Ways<H::Format>, partition: Option<Partition<H>>) -> Self {
        Compartment {
            trap,
            partition: RwLock::new(partition),
            waking: Mutex::default(),
            regions: Mutex::default(),
            ways: Mutex::new(ways),
            on_the_way: Mutex::default(),
            seats: Seats::default(),
            forgets: AtomicU64::new(0),
            visits: AtomicPtr::new(std::ptr::null_mut()),
            settled: AtomicU64::new(0),
            followed: (Mutex::new(()), Condvar::new()),
            #[cfg(feature = "counts")]
            settling: Default::default(),
        }
    }

    /// What settling was made of since this was asked before.
    #[cfg(feature = "counts")]
    pub fn settling(&self) -> Settling {
        let [filled, filling, forgot, forgetting, canceled, unfilled] =
            (self.settling.each_ref()).map(|sum| sum.swap(0, Ordering::Relaxed));
        Settling {
            filled,
            filling,
            forgot,
            forgetting,
            canceled,
            unfilled,
        }
    }

    /// Counts one more of the sum at `which`, begun at `from`, in the two there.
    #[cfg(feature = "counts")]
    fn took(&self, which: usize, from: std::time::Instant) {
        self.settling[which].fetch_add(1, Ordering::Relaxed);
        self.settling[which + 1].fetch_add(from.elapsed().as_nanos() as u64, Ordering::Relaxed);
    }

    /// Counts at `visits` who is in the compartment from here on, for the kernel's code there ([`Visits`]).
    ///
    /// # Safety
    /// No thread runs its code now. The words are there until this is called again or the compartment goes, and
    /// are reached as atomics alone.
    #[cfg_attr(not(all(windows, target_arch = "x86_64")), allow(dead_code))]
    pub unsafe fn count_visits(&self, visits: *const [AtomicU64; 3]) {
        self.visits.store(visits.cast_mut(), Ordering::SeqCst);
    }

    fn visits(&self) -> Option<Visits<'_>> {
        // SAFETY: what [`Compartment::count_visits`] was promised.
        unsafe { self.visits.load(Ordering::SeqCst).as_ref() }.map(Visits)
    }

    /// Takes the entries that lead to the page at `at` of the compartment out of the tables until
    /// [`Compartment::show`], and has every processor forget them. The kernel's code finds the thread that
    /// calls this in the compartment meanwhile: it takes no entry for what the program has.
    #[cfg_attr(not(target_arch = "x86_64"), allow(dead_code))]
    pub(crate) fn hide(&self, at: u64) -> Result<(), Error> {
        let mut ways = self.ways();
        if let (false, Some(visits)) = (ways.hides, self.visits()) {
            visits.begin();
            ways.hides = true;
        }
        let hidden = ways.tables.hide(at);
        ways.hidden.extend(hidden);
        self.forget_ways(&|| ())
    }

    /// Has the hidden entries be there again. A thread that did not use them yet hides them once more.
    fn show(&self, ways: &mut Ways<H::Format>) {
        ways.show();
        if let (true, Some(visits)) = (std::mem::take(&mut ways.hides), self.visits()) {
            visits.end();
        }
    }

    /// [`Compartment::show`], for the thread that found what it used.
    #[cfg_attr(not(target_arch = "x86_64"), allow(dead_code))]
    pub(crate) fn show_all(&self) {
        self.show(&mut self.ways());
    }

    /// The partition, or `None` while the compartment rests.
    fn partition(&self) -> RwLockReadGuard<'_, Option<Partition<H>>> {
        self.partition
            .read()
            .unwrap_or_else(|held| held.into_inner())
    }

    /// Has the hypervisor's partition do `work`, unless the compartment rests: the one that is made next has
    /// nothing of the threads before it.
    #[cfg(all(windows, target_arch = "x86_64"))]
    pub(crate) fn where_it_stands(&self, work: impl FnOnce(&H)) {
        if let Some(partition) = &*self.partition() {
            work(&partition.hypervisor);
        }
    }

    /// The partition, made again if the compartment rested.
    fn standing(&self) -> Result<RwLockReadGuard<'_, Option<Partition<H>>>, Error> {
        loop {
            let held = self.partition();
            if held.is_some() {
                return Ok(held);
            }
            drop(held);
            self.stand()?;
        }
    }

    /// Makes the partition again if the compartment rests. A function of its own: a partition
    /// takes KiB of the stack while it is made, and every thread comes by
    /// [`Compartment::standing`] each time its code runs, which would keep those KiB in its stack
    /// for as long as it lives.
    #[cold]
    #[inline(never)]
    fn stand(&self) -> Result<(), Error> {
        let _waking = self.waking.lock().unwrap_or_else(|held| held.into_inner());
        if self.rests() {
            // Changes may come and be folded again as long as this takes. From the tables'
            // unfolding until the partition stands they may not: it would go on with the
            // memory the tables were in before.
            let made = Partition::new(self.trap)?;
            // Before any thread can run on it. What is named from here on finds the partition.
            let way = self.on_the_way();
            self.take_up_way(&made, &way);
            let _ways = self.ways();
            *(self.partition.write()).unwrap_or_else(|held| held.into_inner()) = Some(made);
        }
        Ok(())
    }

    /// The page tables, unfolded if the compartment rested since they were last used. No
    /// partition has them while they are folded: the next one is given where they are now.
    pub fn ways(&self) -> MutexGuard<'_, Ways<H::Format>> {
        let mut ways = self.ways.lock().unwrap_or_else(|held| held.into_inner());
        ways.tables.unfold(|at, memory| {
            if let Some(region) = self.regions().get_mut(&at) {
                region.memory = memory;
            }
        });
        ways
    }

    /// Taken after the partition, never before it.
    fn regions(&self) -> MutexGuard<'_, BTreeMap<u64, Region>> {
        self.regions.lock().unwrap_or_else(|held| held.into_inner())
    }

    pub fn rest(&self, quiet: Duration) -> Result<bool, Error> {
        if H::BOUND {
            // Only the host thread that made a processor can take the registers off it, so the
            // one that waited this long gives up its own. The partition goes with the last.
            let partition = self.partition();
            if let Some(partition) = &*partition {
                (partition.processors).give_own(&partition.hypervisor, &self.seats, quiet)?;
            }
        }
        let Ok(mut ways) = self.ways.try_lock() else {
            return Ok(false);
        };
        let Ok(mut held) = self.partition.try_write() else {
            return Ok(false);
        };
        let Some(partition) = held.as_ref() else {
            return Ok(false);
        };
        // A bound processor goes only with the host thread that made it.
        let kept = H::BOUND && partition.processors.live() != 0;
        if kept || !partition.processors.unused_for(quiet) {
            return Ok(false);
        }
        partition
            .processors
            .clear(&partition.hypervisor, &self.seats)?;
        for region in self.regions().values_mut() {
            region.there = false;
        }
        *held = None;
        ways.tables.fold();
        Ok(true)
    }

    /// Rests although a thread used the compartment within the last `long`, if [`MANY`] of its processors were
    /// not used for that long and nobody used any within the last `still`: the hypervisor gives back what it
    /// keeps for a processor only with the whole partition. The next one has as many as are needed then.
    /// Returns whether the compartment rests now and did not before.
    #[cfg_attr(not(windows), allow(dead_code))]
    pub fn rest_with_many(&self, long: Duration, still: Duration) -> Result<bool, Error> {
        let idle = |one: &Partition<H>| one.processors.idle_for(long);
        // Where processors are bound each goes by itself.
        if H::BOUND || self.partition().as_ref().map_or(0, idle) < MANY {
            return Ok(false);
        }
        self.rest(still)
    }

    /// Folds the page tables again that a change had unfolded, if the compartment still rests.
    pub fn fold(&self) {
        // Whoever has the tables now changes them or makes the compartment stand.
        let Ok(mut ways) = self.ways.try_lock() else {
            return;
        };
        // It cannot stand up while this has the tables.
        if self.rests() {
            ways.tables.fold();
        }
    }

    pub fn awake(&self) -> Result<Awake<'_, H>, Error> {
        Ok(Awake(self.standing()?))
    }

    /// What the compartment takes of this process's memory: for its page tables, for those that are
    /// folded, and for the registers of threads that have no processor, with how many those are.
    pub fn takes(&self) -> Takes {
        // As they are: whoever goes by [`Compartment::ways`] would have folded ones made again.
        let ways = self.ways.lock().unwrap_or_else(|held| held.into_inner());
        let (tables, folded) = ways.tables.bytes();
        drop(ways);
        let (waiting, registers) = self.seats.kept::<H>();
        Takes {
            tables,
            folded,
            waiting,
            registers,
        }
    }

    pub fn rests(&self) -> bool {
        self.partition().is_none()
    }

    /// # Safety
    /// The `len` bytes at `memory` stay valid until they are detached.
    pub unsafe fn attach(
        &self,
        at: u64,
        memory: *mut u8,
        len: usize,
        write: bool,
    ) -> Result<(), Error> {
        self.attach_region(at, memory, len, write, false)
    }

    /// As [`Compartment::attach`], where memory comes to some of the `len` bytes at `memory` and goes
    /// again while they are attached. The code finds what is there when it touches it, and leaves for
    /// what is not.
    #[cfg_attr(target_os = "macos", allow(dead_code))]
    pub unsafe fn attach_addresses(
        &self,
        at: u64,
        memory: *mut u8,
        len: usize,
    ) -> Result<(), Error> {
        self.attach_region(at, memory, len, true, true)
    }

    fn attach_region(
        &self,
        at: u64,
        memory: *mut u8,
        len: usize,
        write: bool,
        sparse: bool,
    ) -> Result<(), Error> {
        let mut region = Region {
            memory,
            len: len as u64,
            write,
            there: false,
            sparse,
        };
        let partition = self.partition();
        let mut regions = self.regions();
        if let Some(partition) = &*partition {
            partition.map(at, &mut region)?;
        }
        regions.insert(at, region);
        Ok(())
    }

    /// Attaches the region `at` is in, if the partition does not have it yet. `None` when there
    /// is no such region or the partition has its addresses and there is no memory at `at`, and `false`
    /// when the partition has it.
    fn attach_late(&self, partition: &Partition<H>, at: u64) -> Result<Option<bool>, Error> {
        let mut regions = self.regions();
        let Some((&start, region)) = regions.range_mut(..=at).next_back() else {
            return Ok(None);
        };
        if at - start >= region.len {
            return Ok(None);
        }
        if region.there {
            return Ok((!region.sparse).then_some(false));
        }
        partition.map(start, region)?;
        Ok(Some(true))
    }

    /// The first bytes of the instruction at `guest`, where they are in one page that is attached.
    #[cfg(feature = "counts")]
    #[cfg_attr(target_arch = "aarch64", allow(dead_code))]
    pub fn code_at(&self, guest: u64) -> Option<[u8; 3]> {
        const LEN: u64 = 3;
        // While it is held nothing is detached.
        let ways = self.ways();
        let at = ways.tables.leads(guest)? + guest % PAGE;
        let regions = self.regions();
        let (start, region) = regions.range(..=at).next_back()?;
        let from = at - start;
        (guest % PAGE + LEN <= PAGE && from + LEN <= region.len).then(|| {
            std::array::from_fn(|byte| {
                // SAFETY: the bytes are of a region that is attached, whose memory is there until it is
                // released, which waits for the lock above. The process's code may write them at once.
                unsafe { region.memory.add(from as usize + byte).read_volatile() }
            })
        })
    }

    /// Has the hypervisor take up the pages the code was given since this was last called, in one
    /// call for each access, where it can. The code's touch settles whatever is left out here, so a
    /// failure changes nothing.
    fn take_up(&self, given: &mut Vec<Given>) {
        if given.is_empty() {
            return;
        }
        let partition = self.partition();
        if let Some(partition) = &*partition {
            #[cfg(feature = "counts")]
            let from = std::time::Instant::now();
            for write in [false, true] {
                let ranges: Vec<(u64, u64)> = (given.iter())
                    .filter(|one| one.write == write)
                    .map(|one| (one.at, one.len))
                    .collect();
                self.populate(partition, &ranges, write);
            }
            #[cfg(feature = "counts")]
            self.took(0, from);
        }
        given.clear();
    }

    /// Has the hypervisor take up `ranges`, each attached first if the partition does not have it yet: what
    /// was attached while the compartment rested, or before it did, is given to the partition only as
    /// something is to be done with it, and the hypervisor takes up nothing where it knows of nothing.
    fn populate(&self, partition: &Partition<H>, ranges: &[(u64, u64)], write: bool) {
        if ranges.is_empty() {
            return;
        }
        let late = ranges.iter().try_for_each(|&(at, len)| {
            // One range may be in more than one region.
            let mut starts: Vec<u64> = (self.regions().range(at..at + len))
                .map(|(&start, _)| start)
                .collect();
            starts.push(at);
            (starts.into_iter()).try_for_each(|at| self.attach_late(partition, at).map(drop))
        });
        let done = late.and_then(|()| partition.hypervisor.populate(ranges, write));
        // The code's touch does it then, which is right and slow, so a build that counts says so.
        #[cfg(feature = "counts")]
        if let Err(why) = done {
            static FAILED: AtomicU64 = AtomicU64::new(0);
            self.settling[5].fetch_add(1, Ordering::Relaxed);
            let times = FAILED.fetch_add(1, Ordering::Relaxed) + 1;
            if times.is_power_of_two() {
                eprintln!(
                    "process {}: pages were not taken up {times} times so far, now {} ranges to {}: {why}",
                    std::process::id(),
                    ranges.len(),
                    if write { "write" } else { "read" }
                );
            }
        }
        #[cfg(not(feature = "counts"))]
        let _ = done;
    }

    /// Has the hypervisor take up the pages in `ranges` of the compartment, each where it begins and how
    /// long it is, for the code to write, where it can. All of them are attached and in memory: one that
    /// is not would come to be by this. As for [`Compartment::take_up`], a failure changes nothing.
    #[cfg_attr(not(windows), allow(dead_code))]
    pub fn take_up_now(&self, ranges: &[(u64, u64)]) {
        if let (Some(partition), false) = (&*self.partition(), ranges.is_empty()) {
            #[cfg(feature = "counts")]
            let from = std::time::Instant::now();
            self.populate(partition, ranges, true);
            #[cfg(feature = "counts")]
            self.took(0, from);
        }
    }

    /// The `len` bytes from `at` of the compartment, which are attached for as long as it is there, are on the
    /// processor's way to a handler of an exception, which writes to them where `write` says so. Every
    /// partition has them taken up before a thread runs on it.
    ///
    /// Where the hypervisor takes them up only as the processor gets there, the exception is half way to
    /// its handler meanwhile, once for each of them. The first exception of a new process is that of its first
    /// instruction. A thread that is stopped just then goes on elsewhere, and what the hypervisor kept of
    /// the exception came there.
    pub fn on_way_to_handler(&self, at: u64, len: u64, write: bool) {
        self.on_the_way().push((at, len, write));
        if let Some(partition) = &*self.partition() {
            self.take_up_way(partition, &[(at, len, write)]);
        }
    }

    fn on_the_way(&self) -> MutexGuard<'_, Vec<(u64, u64, bool)>> {
        (self.on_the_way.lock()).unwrap_or_else(|held| held.into_inner())
    }

    fn take_up_way(&self, partition: &Partition<H>, way: &[(u64, u64, bool)]) {
        for write in [false, true] {
            let ranges: Vec<_> = (way.iter().filter(|one| one.2 == write))
                .map(|&(at, len, _)| (at, len))
                .collect();
            self.populate(partition, &ranges, write);
        }
    }

    /// Leaves the pages the code was given since they were last taken up for its own touches, to measure
    /// what taking them up saves.
    #[cfg(all(feature = "counts", target_arch = "x86_64"))]
    pub fn leave_to_touch(&self) {
        self.ways().given.clear();
    }

    pub fn detach(&self, at: u64, len: u64) -> Result<(), Error> {
        let partition = self.partition();
        let region = self.regions().remove(&at);
        match &*partition {
            Some(partition) if region.is_some_and(|region| region.there) => {
                partition.hypervisor.unmap(at, len)
            }
            _ => Ok(()),
        }
    }

    /// Where the regions are that are attached at `from` or behind it, in order, and how long each
    /// is.
    #[cfg_attr(target_arch = "aarch64", allow(dead_code))]
    pub fn attached_from(&self, from: u64) -> Vec<(u64, u64)> {
        let regions = self.regions();
        let regions = regions.range(from..);
        regions.map(|(&at, region)| (at, region.len)).collect()
    }

    /// Attaches the `len` bytes at `at` of `memory` at `guest`. What was attached there is not
    /// any more; a thread may reach it until [`Compartment::settle`].
    ///
    /// # Safety
    /// `memory` stays valid until it is released ([`Compartment::release`]) or the compartment
    /// goes. Code in the compartment reads and writes it at any time while it is attached.
    pub unsafe fn attach_part(
        &self,
        guest: u64,
        memory: Memory,
        at: u64,
        len: u64,
        access: Access,
    ) -> Result<(), Error> {
        debug_assert!(guest + len <= H::Format::USER_END && at + len <= memory.len);
        if memory.base as u64 % H::GRAIN != 0 || memory.len % H::GRAIN != 0 {
            return Err(UNALIGNED);
        }
        let mut ways = self.ways();
        self.show(&mut ways);
        ways.not_given(guest, len);
        let mut done = 0;
        while done < len {
            let from = at + done;
            let (index, within) = (from / BLOCK, from % BLOCK);
            let here = (BLOCK - within).min(len - done);
            let whole = (memory.len - index * BLOCK).min(BLOCK);
            let base = memory.base as usize;
            let (place, new) = (ways.blocks.place(base, index, whole)).ok_or(FULL)?;
            if new {
                let start = memory.base.add((index * BLOCK) as usize);
                self.attach(place, start, whole as usize, memory.write)?;
            }
            self.lead(&mut ways, guest + done, place + within, here, access)?;
            done += here;
        }
        Ok(())
    }

    /// As [`Compartment::attach_part`], for memory that is attached at `at` of the compartment already, or
    /// whose addresses are ([`Compartment::attach_addresses`]).
    pub fn attach_there(&self, guest: u64, at: u64, len: u64, access: Access) -> Result<(), Error> {
        debug_assert!(guest + len <= H::Format::USER_END);
        let mut ways = self.ways();
        self.show(&mut ways);
        ways.not_given(guest, len);
        self.lead(&mut ways, guest, at, len, access)
    }

    /// Has the page tables lead from the `len` bytes at `guest` to those at `at` of the compartment.
    fn lead(
        &self,
        ways: &mut Ways<H::Format>,
        guest: u64,
        at: u64,
        len: u64,
        access: Access,
    ) -> Result<(), Error> {
        let Ways {
            tables,
            stale,
            given,
            ..
        } = ways;
        let table = |at, table, len| {
            if at + len as u64 > H::Format::TABLES_END {
                return Err(FULL);
            }
            // SAFETY: a table's memory lives as long as `tables`, as the fixed pages do, or
            // until a rest, after which the host is told of the new one.
            unsafe { self.attach(at, table, len, true) }
        };
        let mut kept = 0;
        tables.put(
            guest,
            len / PAGE,
            |page| H::Format::page_entry(at + page * PAGE, access),
            table,
            |before, now| {
                *stale |= H::Format::takes_away(before, now);
                kept += u64::from(H::Format::leads_to(before) == H::Format::leads_to(now));
            },
        )?;
        // Pages that were there already, with another access, were taken up then.
        if kept * PAGE < len {
            given.push(Given {
                guest,
                at,
                len,
                write: access.write,
            });
            if given.len() == GIVEN {
                self.take_up(given);
            }
        }
        Ok(())
    }

    /// Takes away what is attached in `len` bytes from `guest`; a thread may reach it until
    /// [`Compartment::settle`].
    pub fn detach_part(&self, guest: u64, len: u64) {
        let mut ways = self.ways();
        self.show(&mut ways);
        ways.not_given(guest, len);
        let Ways { tables, stale, .. } = &mut *ways;
        tables.take(guest, guest + len, |_| *stale = true);
    }

    /// As [`Compartment::detach_part`] of bytes that are all attached, but for what the kernel's code took out of the
    /// tables itself and could not say.
    pub fn detach_all_of(&self, guest: u64, len: u64) {
        let mut ways = self.ways();
        self.show(&mut ways);
        ways.not_given(guest, len);
        ways.stale |= ways.tables.gone(guest, guest + len);
    }

    /// The kernel's code wrote the entries of the `len` bytes at `guest` into the tables itself.
    pub fn noted(&self, guest: u64, len: u64) {
        let mut ways = self.ways();
        self.show(&mut ways);
        ways.tables.noted(guest, len / PAGE);
    }

    /// The kernel's code took the `len` bytes at `guest` out of the tables itself, all of which were in them.
    pub fn taken(&self, guest: u64, len: u64) {
        let mut ways = self.ways();
        self.show(&mut ways);
        ways.tables.taken(guest, len / PAGE);
    }

    /// Takes the tables that nothing is in any more since [`Compartment::taken`] out of those above them. The
    /// kernel's code writes no entry meanwhile, and what it wrote is noted.
    pub fn tidy(&self) {
        let mut ways = self.ways();
        self.show(&mut ways);
        ways.stale |= ways.tables.tidy();
    }

    /// The kernel's code may attach others of the piece that the page at `guest` is in, as that one is
    /// ([`Tables::has_room`]). With `fill` those behind it in the piece are taken up with what was attached
    /// since the last settling: they come to be by that, and the code finds them there.
    pub fn has_room(&self, guest: u64, fill: bool) {
        let mut ways = self.ways();
        self.show(&mut ways);
        ways.tables.has_room(guest);
        let Some(at) = ways.tables.leads(guest).filter(|_| fill) else {
            return;
        };
        let (from, end) = (at + PAGE, at - at % dsx_memory::VIEW + dsx_memory::VIEW);
        if from < end {
            // The program has them nowhere yet, so nothing that goes from an address of its takes them back.
            ways.given.push(Given {
                guest: H::Format::USER_END,
                at: from,
                len: end - from,
                write: true,
            });
        }
    }

    /// Returns once no thread reaches what was detached or replaced before. One that runs its
    /// code is taken out for it, and goes on. What was attached before is taken up by now.
    pub fn settle(&self) -> Result<(), Error> {
        self.settle_after(&|| ())
    }

    /// As [`Compartment::settle`], and calls `asked` once no thread that begins to run its code from
    /// then on reaches what was detached or replaced: its processor forgets the old ways first
    /// ([`Thread::follow`]). What went is not used again before this returns.
    pub fn settle_after(&self, asked: &dyn Fn()) -> Result<(), Error> {
        let mut ways = self.ways();
        self.take_up(&mut ways.given);
        // What the kernel's code took away with another thread there is in the changes too, and the entries say so
        // already: that a processor may remember more than they is seen by this alone.
        if let Some(took) = self.visits().map(Visits::took) {
            ways.stale |= self.settled.swap(took, Ordering::SeqCst) != took;
        }
        if std::mem::take(&mut ways.stale) {
            self.forget_ways(asked)?;
            ways.tables.forgotten();
            ways.blocks.forgotten();
        } else {
            asked();
        }
        Ok(())
    }

    /// Lets go of host memory that nothing is attached from any more. It need not stay valid
    /// after this.
    pub fn release(&self, memory: Memory) -> Result<(), Error> {
        let mut ways = self.ways();
        let blocks = memory.len.div_ceil(BLOCK);
        for (place, len) in ways.blocks.release(memory.base as usize, blocks) {
            ways.given
                .retain(|one| one.at < place || place + len <= one.at);
            self.detach(place, len)?;
            // Its place is another's only after the processors forgot it.
            ways.stale = true;
        }
        Ok(())
    }

    /// The pages of `memory` go, which nothing is attached from any more, and others come to the same
    /// addresses, as when the process goes on with another program. The blocks of it stay where they are when
    /// they are few: the hypervisor finds what is at the addresses then, as with a page that went and
    /// came. To take a block away and attach it again takes the host longer than a call of the kernel's.
    pub fn empties(&self, memory: Memory) -> Result<(), Error> {
        /// A page of the hypervisor's own tables stays for each, 64 KiB at most.
        const FEW: usize = 16;
        let there = (self.ways().blocks).count(memory.base as usize);
        match there <= FEW {
            true => Ok(()),
            false => self.release(memory),
        }
    }

    /// Gives the host back the page tables of a compartment that nothing is attached in any more. They
    /// are made again with the next entry.
    pub fn shed(&self) -> Result<(), Error> {
        self.settle()?;
        self.tidy();
        self.settle()?;
        let mut ways = self.ways();
        let gone = ways.tables.shed();
        for (at, pages) in &gone {
            self.detach(*at, pages.len() as u64)?;
        }
        if !gone.is_empty() {
            // The next tables are at the same places.
            self.forget_ways(&|| ())?;
        }
        ways.given = Vec::new();
        Ok(())
    }

    pub fn thread(&self) -> Result<Thread<'_, H>, Error> {
        Ok(Thread {
            compartment: self,
            seat: self.seats.seat()?,
            forgets: std::cell::Cell::default(),
            #[cfg(target_arch = "x86_64")]
            tables: std::cell::Cell::default(),
            affinity: PhantomData,
            #[cfg(feature = "counts")]
            left_for_host: std::cell::Cell::default(),
            clock_asked: std::cell::Cell::default(),
            #[cfg(feature = "counts")]
            hypervisor_counted: std::cell::Cell::default(),
            #[cfg(feature = "counts")]
            runs_looked: std::cell::Cell::default(),
        })
    }

    /// How many processors the compartment has.
    pub fn processors(&self) -> usize {
        let partition = self.partition();
        partition.as_ref().map_or(0, |one| one.processors.live())
    }

    pub fn stop(&self, place: usize) -> Result<(), Error> {
        let partition = self.partition();
        let Some(seat) = self.seats.at(place) else {
            return Ok(());
        };
        match (seat.ask_stop(), &*partition) {
            (Some(index), Some(partition)) => partition.hypervisor.cancel(index),
            _ => Ok(()),
        }
    }

    /// Registers of the thread at `place`, which the host ended while its code ran. `None` for one that
    /// ended anywhere else: they may be on their way from one place to another.
    pub fn left_running(
        &self,
        place: usize,
        registers: &[H::Reg],
    ) -> Result<Option<Vec<u64>>, Error> {
        let partition = self.partition();
        let (Some(partition), Some(seat)) = (&*partition, self.seats.at(place)) else {
            return Ok(None);
        };
        let Some(index) = partition.processors.left_running(&seat) else {
            return Ok(None);
        };
        // It runs no more, whatever the host did about that as the thread ended.
        partition.hypervisor.cancel(index)?;
        partition.hypervisor.get(index, registers).map(Some)
    }

    /// Returns once no processor of the compartment remembers where its page tables led
    /// before this call. A thread that runs its code leaves for it and goes on by itself. Calls
    /// `asked` once each processor is told: one that a thread's code begins to run on after that
    /// has forgotten.
    pub fn forget_ways(&self, asked: &dyn Fn()) -> Result<(), Error> {
        let told = self.forgets.fetch_add(1, Ordering::SeqCst) + 1;
        asked();
        let partition = self.partition();
        // The processors that a resting compartment gets next have nothing to forget.
        let Some(partition) = &*partition else {
            return Ok(());
        };
        #[cfg(feature = "counts")]
        let from = std::time::Instant::now();
        let processors = &partition.processors;
        // A thread says it is inside before it looks for a telling, so one that is not seen
        // inside here follows this one before its code runs again.
        for (index, one) in (0..).zip(processors.all()) {
            if one.behind(told) {
                #[cfg(feature = "counts")]
                self.settling[4].fetch_add(1, Ordering::Relaxed);
                partition.hypervisor.cancel(index)?;
            }
        }
        let (lock, left) = &self.followed;
        let mut held = lock.lock().unwrap_or_else(|held| held.into_inner());
        while processors.all().any(|one| one.behind(told)) {
            held = left.wait(held).unwrap_or_else(|held| held.into_inner());
        }
        #[cfg(feature = "counts")]
        self.took(2, from);
        Ok(())
    }

    /// Tells the one who waits in [`Compartment::forget_ways`] that a thread moved.
    fn moved(&self) {
        let (lock, left) = &self.followed;
        drop(lock.lock().unwrap_or_else(|held| held.into_inner()));
        left.notify_all();
    }
}

pub struct Thread<'a, H: Hypervisor> {
    compartment: &'a Compartment<H>,
    /// Where the thread stands: on a processor, or beside them all with its registers kept.
    seat: Arc<Seat<H::Saved>>,
    /// What [`Thread::forgets_itself`] said, until its code ran or was given registers.
    forgets: std::cell::Cell<bool>,
    /// What [`Thread::goes_by`] said.
    #[cfg(target_arch = "x86_64")]
    tables: std::cell::Cell<Option<std::ptr::NonNull<[u64; 2]>>>,
    affinity: PhantomData<H::Affinity>,
    #[cfg(feature = "counts")]
    left_for_host: std::cell::Cell<u64>,
    /// What [`Thread::clock_asked`] says.
    clock_asked: std::cell::Cell<[u64; 3]>,
    /// What [`Thread::hypervisor_counted`] says.
    #[cfg(feature = "counts")]
    hypervisor_counted: std::cell::Cell<[u64; 4]>,
    /// What [`Thread::runs_looked`] says.
    #[cfg(feature = "counts")]
    runs_looked: std::cell::Cell<u64>,
}

impl<H: Hypervisor> Thread<'_, H> {
    /// How often the code left the compartment since this was asked before, for something that is
    /// answered here and that [`Thread::run`] does not tell.
    #[cfg(feature = "counts")]
    pub fn left_for_host(&self) -> u64 {
        self.left_for_host.take()
    }

    /// How often since this was asked before the code had to ask its kernel for the time, how often
    /// it was then told how the processor's counter goes with the host's, and how often that could not be
    /// told.
    #[cfg(feature = "counts")]
    pub fn clock_asked(&self) -> [u64; 3] {
        self.clock_asked.take()
    }

    /// How many runs what [`Thread::hypervisor_counted`] says is of, since this was asked before.
    #[cfg(feature = "counts")]
    pub fn runs_looked(&self) -> u64 {
        self.runs_looked.take()
    }

    /// What the hypervisor counted for the processors that this thread ran on, as [`Hypervisor::counted`]
    /// says it, since this was asked before. Another thread may have run on them as well, and the count of a
    /// processor is with whoever looked at it: in all threads together each is there once.
    #[cfg(feature = "counts")]
    pub fn hypervisor_counted(&self) -> [u64; 4] {
        self.hypervisor_counted.take()
    }

    /// Asks what the hypervisor counted for the processor that the thread has. Each of the questions is a call
    /// of the host's, so it is done once in a number of runs.
    #[cfg(feature = "counts")]
    fn counts_hypervisor(&self, held: &Held<H>) {
        const RUNS: u64 = 16;
        let processor = held.processor();
        if processor.runs.fetch_add(1, Ordering::Relaxed) % RUNS != RUNS - 1 {
            return;
        }
        let Some(now) = held.partition().hypervisor.counted(held.index) else {
            return;
        };
        self.runs_looked.set(self.runs_looked.get() + RUNS);
        let mut all = self.hypervisor_counted.get();
        for (which, now) in now.into_iter().enumerate() {
            let before = processor.counted[which].swap(now, Ordering::Relaxed);
            // One that was made anew begins at 0.
            all[which] += if now < before { now } else { now - before };
        }
        self.hypervisor_counted.set(all);
    }

    /// Counts one more of what [`Thread::clock_asked`] says.
    fn asks_clock(&self, which: usize) {
        let mut asked = self.clock_asked.get();
        asked[which] += 1;
        self.clock_asked.set(asked);
    }

    pub fn place(&self) -> usize {
        self.seat.place()
    }

    /// Puts the thread on a processor until the result goes.
    pub(crate) fn sit(&self) -> Result<Held<'_, H>, Error> {
        let compartment = self.compartment;
        let partition = compartment.standing()?;
        let one = partition.as_ref().expect("it stands");
        let index = one
            .processors
            .take(&one.hypervisor, &compartment.seats, &self.seat)?;
        Ok(Held {
            partition,
            seats: &compartment.seats,
            index,
            place: self.seat.place(),
        })
    }

    /// The processors that no thread has any more are as this thread's is ([`Processors::blank`]).
    #[cfg_attr(not(windows), allow(dead_code))]
    pub fn blanks_others(&self) -> Result<(), Error> {
        let held = self.sit()?;
        let one = held.partition();
        one.processors.blank(&one.hypervisor, held.index)
    }

    /// Runs the thread's code until it leaves the compartment for a reason of its own.
    pub fn run(&mut self) -> Result<H::Left, Error> {
        let compartment = self.compartment;
        let held = self.sit()?;
        let processor = held.processor();
        processor.inside.store(true, Ordering::SeqCst);
        let visits = compartment.visits();
        visits.inspect(|visits| visits.begin());
        let left = self.run_inside(&held);
        visits.inspect(|visits| visits.end());
        processor.inside.store(false, Ordering::SeqCst);
        #[cfg(feature = "counts")]
        self.counts_hypervisor(&held);
        if compartment.forgets.load(Ordering::SeqCst) != processor.forgot.load(Ordering::Relaxed) {
            compartment.moved();
        }
        left
    }

    /// Has the processor follow the last telling to forget where the page tables led, if it
    /// has not yet, and have the host's counter if the code looks at it, or if the computer slept
    /// since the partition was made.
    fn follow(&self, held: &Held<H>) -> Result<(), Error> {
        let processor = held.processor();
        let told = self.compartment.forgets.load(Ordering::SeqCst);
        let took = self.compartment.visits().map_or(0, Visits::took);
        if processor.outdated.load(Ordering::Relaxed)
            || processor.forgot_took.load(Ordering::Relaxed) != took
            || processor.forgot.load(Ordering::Relaxed) != told
        {
            let hypervisor = &held.partition().hypervisor;
            // Code that is to do it itself first needs nobody to have the processor do it.
            while let Some(at) = match self.forgets.get() {
                true if hypervisor.forgets_with_tables(held.index) => None,
                _ => hypervisor.forget(held.index)?,
            } {
                // The fixed pages are attached for as long as the compartment exists.
                if self.compartment.attach_late(held.partition(), at)? != Some(true) {
                    return Err(Error {
                        call: "forgetting the ways of the page tables",
                        code: 0,
                    });
                }
            }
            processor.outdated.store(false, Ordering::Relaxed);
            processor.forgot_took.store(took, Ordering::Relaxed);
            processor.forgot.store(told, Ordering::SeqCst);
            self.compartment.moved();
        }
        #[cfg(target_arch = "x86_64")]
        if let Some(tables) = self.tables.get() {
            // SAFETY: the words are there as long as the thread, whose code does not run.
            unsafe { tables.write_volatile(held.partition().hypervisor.tables(held.index)) };
        }
        let clock = H::clock();
        let now = u64::from(clock);
        let partition = held.partition();
        let done = now | partition.clock_tries.load(Ordering::Relaxed) << u32::BITS;
        if processor.clock.load(Ordering::Relaxed) != done {
            // Finding out by how much the counter is behind the host's takes two of the host's
            // processors for 0.3 to 4 ms, and most programs that begin and end never look.
            let wanted = partition.clock_wanted.load(Ordering::Relaxed) == now;
            if wanted || partition.clock_made != now {
                let told = partition.hypervisor.set_clock(held.index, clock)?;
                self.asks_clock(if told { 1 } else { 2 });
                if !told {
                    partition.clock_fails();
                }
                processor.clock.store(done, Ordering::Relaxed);
            }
        }
        Ok(())
    }

    /// The code asked its kernel for the time, as it does while no processor says how its counter
    /// goes with the host's: each processor of the partition says it from its next run on
    /// ([`Hypervisor::set_clock`]).
    #[cfg_attr(target_arch = "aarch64", allow(dead_code))]
    pub fn wants_clock(&self) {
        self.asks_clock(0);
        if let Some(partition) = &*self.compartment.partition() {
            partition.misses_clock(true);
        }
    }

    /// The kernel's code in the compartment left it to read the counter in the kernel's process, as it
    /// does while its processor says nothing of its own. To leave costs 10 us and more, and to find out
    /// what the processor is to say 0.3 ms and more, once for the partition: so it is found out when the
    /// first has cost about as much as the second does.
    #[cfg_attr(target_arch = "aarch64", allow(dead_code))]
    pub fn misses_clock(&self) {
        self.asks_clock(0);
        if let Some(partition) = &*self.compartment.partition() {
            partition.misses_clock(false);
        }
    }

    /// Has the processor ready for the thread's code: it reaches no memory that went before it was made,
    /// and follows what the processors were told.
    fn ready(&self, held: &Held<H>) -> Result<(), Error> {
        let processor = held.processor();
        let Partition {
            hypervisor,
            processors,
            ..
        } = held.partition();
        // A compartment that rested has its own pages attached again as they are used.
        let pass = |index| {
            let mut tried = None;
            while let Some(at) = hypervisor.passes(index)? {
                match self.compartment.attach_late(held.partition(), at)? {
                    Some(true) => {}
                    // Another thread attached it since.
                    Some(false) if tried.replace(at) != Some(at) => {}
                    _ => {
                        return Err(Error {
                            call: "running the compartment's own instructions",
                            code: 0,
                        })
                    }
                }
            }
            Ok(())
        };
        // The thread is in none of its code for as long as another instruction runs or is waited for, so
        // nobody has to wait for it either.
        let aside = |does: &dyn Fn() -> Result<(), Error>| {
            processor.inside.store(false, Ordering::SeqCst);
            self.compartment.moved();
            let done = does();
            processor.inside.store(true, Ordering::SeqCst);
            done
        };
        if let Some(wanted) = processor.waits_for() {
            let seats = &self.compartment.seats;
            aside(&|| processors.old_ones_pass(hypervisor, seats, &self.seat, wanted, pass))?;
            processor.waited();
        }
        processor.runs();
        loop {
            self.follow(held)?;
            if processors.is_to_pass() {
                let wanted = processors.wanted();
                aside(&|| pass(held.index))?;
                processors.passed(wanted);
            } else if processor.forgot.load(Ordering::Relaxed)
                == self.compartment.forgets.load(Ordering::SeqCst)
            {
                // Whoever tells or asks from here on takes the code out of its run. A cancel from before
                // may have ended with what ran above.
                return Ok(());
            }
        }
    }

    fn run_inside(&self, held: &Held<H>) -> Result<H::Left, Error> {
        let Partition {
            hypervisor,
            processors,
            ..
        } = held.partition();
        let mut tried = None;
        let left = loop {
            self.ready(held)?;
            // The cancel of a stop asked before the thread came to this processor is on
            // another one. That of a stop asked from here on is on this one.
            if self.seat.take_stop() {
                return hypervisor.stopped(held.index);
            }
            let wanted = processors.wanted();
            let ran = hypervisor.run(held.index)?;
            // It may be past that now.
            self.forgets.set(false);
            // One that was canceled may have run nothing.
            if !matches!(ran, Ran::Canceled { .. }) {
                processors.passed(wanted);
            }
            #[cfg(feature = "counts")]
            self.left_for_host.set(self.left_for_host.get() + 1);
            match ran {
                Ran::Again => continue,
                Ran::Memory { at, unless } => {
                    match self.compartment.attach_late(held.partition(), at)? {
                        Some(true) => continue,
                        // Another thread may have attached it since this one left. If not, the
                        // code leaves again for the same address.
                        Some(false) if tried.replace(at) != Some(at) => continue,
                        _ => break unless,
                    }
                }
                // A cancel without its mark was for a thread that was on this processor before,
                // or is the second of two that one stop already answered: the code runs on.
                Ran::Canceled { stopped } => {
                    if self.seat.take_stop() {
                        break stopped;
                    }
                }
                Ran::Left(left) => break left,
            }
        };
        // An entry that is there refused the code. The tables may allow more by now than the
        // processor remembers, and an exception that leaves the compartment does not have it
        // look again.
        #[cfg(feature = "counts")]
        self.left_for_host.set(self.left_for_host.get() - 1);
        let outdated = H::outdated(&left);
        held.processor().outdated.store(outdated, Ordering::Relaxed);
        Ok(left)
    }

    /// The first thing that the thread's code does as it goes on, before it touches anything that the
    /// process's page tables lead to, is to have its processor forget where they led. So nobody has to see to
    /// that before ([`Hypervisor::forget`]), as long as its registers stay as they are.
    #[cfg_attr(target_arch = "aarch64", allow(dead_code))]
    pub fn forgets_itself(&self) {
        self.forgets.set(true);
    }

    /// The thread's code takes what it gives the processor to change its page tables from `words`: first
    /// the guest kernel's, then the process's ([`Hypervisor::tables`]). They are written before each run,
    /// since they are another processor's as the thread comes to one.
    ///
    /// # Safety
    /// `words` stay valid as long as the thread is there, and nobody else writes them.
    #[cfg(target_arch = "x86_64")]
    pub unsafe fn goes_by(&self, words: std::ptr::NonNull<[u64; 2]>) {
        self.tables.set(Some(words));
    }

    pub fn get(&self, registers: &[H::Reg]) -> Result<Vec<u64>, Error> {
        let held = self.sit()?;
        held.partition().hypervisor.get(held.index, registers)
    }

    pub fn set(&self, registers: &[(H::Reg, H::Value)]) -> Result<(), Error> {
        self.forgets.set(false);
        let held = self.sit()?;
        held.partition().hypervisor.set(held.index, registers)
    }

    /// The thread's floating point and vector registers, in the hypervisor's form.
    pub fn area(&self) -> Result<Vec<u8>, Error> {
        let held = self.sit()?;
        held.partition().hypervisor.area(held.index)
    }

    /// Replaces the thread's floating point and vector registers with ones in the
    /// hypervisor's form.
    pub fn set_area(&self, area: &[u8]) -> Result<(), Error> {
        let held = self.sit()?;
        held.partition().hypervisor.set_area(held.index, area)
    }
}

impl<H: Hypervisor> Drop for Thread<'_, H> {
    fn drop(&mut self) {
        let partition = self.compartment.partition();
        let processors = partition
            .as_ref()
            .map(|one| (&one.processors, &one.hypervisor));
        self.compartment.seats.leave(&self.seat, processors);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::processors::AT_ONCE;
    use crate::x86_64::{TABLES_AT, X64};
    use crate::Pages;
    use std::cell::{Cell, RefCell};

    /// What a test does as a partition is made.
    type Meanwhile = Box<dyn FnOnce()>;

    /// The ranges of one call that had pages taken up, and whether to write.
    type TakenUp = (Vec<(u64, u64)>, bool);

    thread_local! {
        static MEANWHILE: RefCell<Option<Meanwhile>> = const { RefCell::new(None) };
        static MADE: Cell<u32> = const { Cell::new(0) };
        /// What a test does as a processor is made.
        static MAKING: RefCell<Option<Meanwhile>> = const { RefCell::new(None) };
        /// The most processors of a partition, and whether the host refuses to make one.
        static MOST: Cell<u32> = const { Cell::new(1) };
        static REFUSES: Cell<bool> = const { Cell::new(false) };
        /// How often the computer slept, and how often a processor's counter was looked at.
        static SLEPT: Cell<u32> = const { Cell::new(0) };
        static CLOCKS: Cell<u32> = const { Cell::new(0) };
        /// Whether the host is too busy to tell how that goes with its own.
        static UNSURE: Cell<bool> = const { Cell::new(false) };
        /// The calls that had pages taken up.
        static TAKEN_UP: RefCell<Vec<TakenUp>> = const { RefCell::new(Vec::new()) };
        /// The processors that ran an instruction of the compartment's own.
        static PASSES: RefCell<Vec<u32>> = const { RefCell::new(Vec::new()) };
        /// How often a processor was told to forget.
        static FORGOT: Cell<u32> = const { Cell::new(0) };
    }

    /// A hypervisor that runs nothing, whose processors are bound to a host thread or not.
    struct Fake<const BOUND: bool>;

    // SAFETY: it runs no code.
    unsafe impl<const BOUND: bool> Hypervisor for Fake<BOUND> {
        type Saved = ();
        type Reg = ();
        type Value = ();
        type Left = ();
        type Format = X64;
        type Affinity = ();
        const BOUND: bool = BOUND;
        const FORGETS_FIRST: bool = false;
        const LATER_ONES_REMEMBER: bool = !BOUND;
        const FORGETS_FOR_ANOTHER: bool = true;
        const GRAIN: u64 = PAGE;

        fn available() -> bool {
            true
        }
        fn most() -> u32 {
            MOST.get()
        }
        fn new(_: SyscallTrap) -> Result<Self, Error> {
            MADE.set(MADE.get() + 1);
            if let Some(meanwhile) = MEANWHILE.take() {
                meanwhile();
            }
            Ok(Fake)
        }
        unsafe fn map(&self, _: u64, _: *mut u8, _: u64, _: bool) -> Result<(), Error> {
            Ok(())
        }
        fn unmap(&self, _: u64, _: u64) -> Result<(), Error> {
            Ok(())
        }
        fn populate(&self, ranges: &[(u64, u64)], write: bool) -> Result<(), Error> {
            TAKEN_UP.with_borrow_mut(|calls| calls.push((ranges.to_vec(), write)));
            Ok(())
        }
        fn make(&self, _: u32) -> Result<(), Error> {
            if let Some(meanwhile) = MAKING.take() {
                meanwhile();
            }
            match REFUSES.get() {
                true => Err(Error {
                    call: "making a processor",
                    code: 0x8007_05AAu32 as i32,
                }),
                false => Ok(()),
            }
        }
        fn unmake(&self, _: u32) -> Result<(), Error> {
            Ok(())
        }
        fn cancel(&self, _: u32) -> Result<(), Error> {
            Ok(())
        }
        fn save(&self, _: u32) -> Result<(), Error> {
            Ok(())
        }
        fn put(&self, _: u32, (): &()) -> Result<(), Error> {
            Ok(())
        }
        fn run(&self, _: u32) -> Result<Ran<()>, Error> {
            Ok(Ran::Left(()))
        }
        fn forget(&self, _: u32) -> Result<Option<u64>, Error> {
            FORGOT.set(FORGOT.get() + 1);
            Ok(None)
        }
        fn forgets_with_tables(&self, _: u32) -> bool {
            true
        }
        #[cfg(target_arch = "x86_64")]
        fn tables(&self, _: u32) -> [u64; 2] {
            [0; 2]
        }
        fn passes(&self, index: u32) -> Result<Option<u64>, Error> {
            PASSES.with_borrow_mut(|passes| passes.push(index));
            Ok(None)
        }
        fn stopped(&self, _: u32) -> Result<(), Error> {
            Ok(())
        }
        fn outdated((): &()) -> bool {
            false
        }
        fn clock() -> u32 {
            SLEPT.get()
        }
        fn set_clock(&self, _: u32, _: u32) -> Result<bool, Error> {
            CLOCKS.set(CLOCKS.get() + 1);
            Ok(!UNSURE.get())
        }
        fn get(&self, _: u32, _: &[()]) -> Result<Vec<u64>, Error> {
            Ok(Vec::new())
        }
        fn set(&self, _: u32, _: &[((), ())]) -> Result<(), Error> {
            Ok(())
        }
        fn area(&self, _: u32) -> Result<Vec<u8>, Error> {
            Ok(Vec::new())
        }
        fn set_area(&self, _: u32, _: &[u8]) -> Result<(), Error> {
            Ok(())
        }
    }

    /// The next program's pages are in the blocks that the last one's were in, unless those were many. What
    /// is released goes in any case.
    #[test]
    fn x_nfr4_the_blocks_of_a_processs_own_memory_stay_for_its_next_program() {
        let made =
            Compartment::<Fake<false>>::new(SyscallTrap::Target, Ways::new(1 << 40)).unwrap();
        // Nobody touches it: only where it would be counts.
        let memory = Memory {
            base: (1usize << 40) as *mut u8,
            len: 64 * BLOCK,
            write: true,
        };
        let guest = 1 << 30;
        let blocks = || {
            let mut regions = made.attached_from(0);
            regions.retain(|&(_, len)| len == BLOCK);
            regions
        };
        let program = |count: u64| {
            for block in 0..count {
                let to = guest + block * PAGE;
                // SAFETY: the compartment runs nothing.
                unsafe { made.attach_part(to, memory, block * BLOCK, PAGE, Access::READ) }.unwrap();
            }
            made.detach_part(guest, count * PAGE);
            made.settle().unwrap();
        };
        let none = blocks().len();
        program(16);
        let few = blocks();
        assert_eq!(few.len(), none + 16);
        made.empties(memory).unwrap();
        assert_eq!(blocks(), few);
        program(17);
        made.empties(memory).unwrap();
        assert_eq!(blocks().len(), none);
        program(3);
        made.release(memory).unwrap();
        assert_eq!(blocks().len(), none);
    }

    /// A process gets pages of its own from wherever the kernel had one free. They are taken up
    /// together once its changes are applied, and none that is gone or was replaced by then.
    #[test]
    fn nfr4_pages_that_lie_apart_are_taken_up_in_one_call() {
        let made =
            Compartment::<Fake<false>>::new(SyscallTrap::Target, Ways::new(1 << 40)).unwrap();
        let mut pages = Pages::new(16);
        let memory = Memory {
            base: pages.bytes_mut().as_mut_ptr(),
            len: 16 * PAGE,
            write: true,
        };
        let attach = |page: u64, from: u64, access| {
            let guest = (1 << 30) + page * PAGE;
            // SAFETY: the pages are kept beside the compartment.
            unsafe { made.attach_part(guest, memory, from * PAGE, PAGE, access) }.unwrap();
        };
        for (page, from) in [(0, 9), (1, 3), (2, 12), (3, 5)] {
            attach(page, from, Access::READ_WRITE);
        }
        attach(4, 1, Access::READ);
        attach(2, 7, Access::READ_WRITE);
        made.detach_part((1 << 30) + 3 * PAGE, PAGE);
        assert!(TAKEN_UP.take().is_empty(), "before the changes are done");
        made.settle().unwrap();
        let calls = TAKEN_UP.take();
        let from = |calls: &[(u64, u64)]| -> Vec<u64> {
            (calls.iter())
                .map(|&(at, len)| {
                    assert_eq!(len, PAGE);
                    at % (16 * PAGE) / PAGE
                })
                .collect()
        };
        assert_eq!(calls.len(), 2);
        assert_eq!((from(&calls[0].0), calls[0].1), (vec![1], false));
        assert_eq!((from(&calls[1].0), calls[1].1), (vec![9, 3, 7], true));
        made.settle().unwrap();
        attach(5, 2, Access::READ_WRITE);
        made.release(memory).unwrap();
        made.settle().unwrap();
        assert!(TAKEN_UP.take().is_empty(), "nothing new, and nothing gone");
    }

    /// A process that goes on to touch new memory has the rest of its piece taken up with the page that it is told
    /// of, in the same call, and none of those before that page.
    #[test]
    fn nfr4_the_rest_of_a_piece_is_taken_up_with_the_page_that_has_room() {
        const VIEW: u64 = dsx_memory::VIEW;
        let made =
            Compartment::<Fake<false>>::new(SyscallTrap::Target, Ways::new(1 << 40)).unwrap();
        let mut pages = Pages::new(48);
        let start = pages.bytes_mut().as_mut_ptr();
        let memory = Memory {
            base: start.wrapping_add(start.align_offset(VIEW as usize)),
            len: 2 * VIEW,
            write: true,
        };
        let guest = 1 << 30;
        for (fill, page, calls) in [(false, 3, vec![1]), (true, 4, vec![1, 11])] {
            // SAFETY: the pages are kept beside the compartment.
            unsafe {
                made.attach_part(guest, memory, VIEW + page * PAGE, PAGE, Access::READ_WRITE)
            }
            .unwrap();
            made.has_room(guest, fill);
            made.settle().unwrap();
            let taken = TAKEN_UP.take();
            assert_eq!(taken.len(), 1);
            let lens: Vec<u64> = taken[0].0.iter().map(|&(_, len)| len / PAGE).collect();
            assert_eq!(lens, calls);
            let first = taken[0].0[0].0;
            assert_eq!(first % VIEW, page * PAGE);
            assert!(taken[0].0[1..].iter().all(|&(at, _)| at == first + PAGE));
        }
        // Nothing is behind the last one, and nowhere is no room.
        made.has_room(guest + PAGE, true);
        // SAFETY: as above.
        unsafe { made.attach_part(guest, memory, VIEW - PAGE, PAGE, Access::READ_WRITE) }.unwrap();
        made.has_room(guest, true);
        made.settle().unwrap();
        assert_eq!(TAKEN_UP.take()[0].0.len(), 1);
    }

    /// What was attached while the compartment rested, or before, is the partition's before the hypervisor
    /// is to take any of it up.
    #[test]
    fn x_nfr4_what_was_attached_as_the_compartment_rested_is_there_as_it_is_taken_up() {
        let (compartment, _page) = with_a_page::<false>();
        let mut pages = Pages::new(4);
        let memory = pages.bytes_mut().as_mut_ptr();
        assert!(compartment.rest(Duration::ZERO).unwrap());
        for (index, at) in [2 << 30, (2 << 30) + 2 * PAGE].into_iter().enumerate() {
            // SAFETY: the pages outlive the compartment's use of them, which runs nothing.
            unsafe {
                let memory = memory.add(index * 2 * PAGE as usize);
                compartment.attach_addresses(at, memory, 2 * PAGE as usize)
            }
            .unwrap();
        }
        let _awake = compartment.awake().unwrap();
        TAKEN_UP.take();
        // It begins in one region and ends in the other.
        let range = ((2 << 30) + PAGE, 2 * PAGE);
        compartment.take_up_now(&[range]);
        assert_eq!(TAKEN_UP.take(), [(vec![range], true)]);
        assert!((compartment.regions().range(2 << 30..)).all(|(_, region)| region.there));
        assert_eq!(compartment.regions().range(2 << 30..).count(), 2);
    }

    /// What the processor goes to a handler by is taken up as the partition is made, each time it is, and
    /// what is named later at once.
    #[test]
    fn x_fr33_the_way_to_a_handler_is_there_before_a_thread_runs() {
        let mut pages = Pages::new(4);
        let memory = pages.bytes_mut().as_mut_ptr();
        let compartment =
            Compartment::<Fake<false>>::resting(SyscallTrap::Target, Ways::new(1 << 40));
        let page = |index: u64| (2 << 30) + index * PAGE;
        for index in 0..4 {
            // SAFETY: the pages outlive the compartment's use of them, which runs nothing.
            unsafe {
                let memory = memory.add((index * PAGE) as usize);
                compartment.attach(page(index), memory, PAGE as usize, true)
            }
            .unwrap();
        }
        compartment.on_way_to_handler(page(0), PAGE, true);
        compartment.on_way_to_handler(page(1), PAGE, false);
        assert!(TAKEN_UP.take().is_empty(), "there is no partition");
        let there = || -> Vec<bool> {
            (compartment.regions().range(page(0)..))
                .map(|(_, region)| region.there)
                .collect()
        };
        for others in [vec![], vec![(page(2), PAGE)]] {
            drop(compartment.awake().unwrap());
            let written: Vec<_> = [(page(0), PAGE)].into_iter().chain(others).collect();
            let calls = TAKEN_UP.take();
            assert_eq!(
                calls,
                [(vec![(page(1), PAGE)], false), (written.clone(), true)]
            );
            assert_eq!(there(), [true, true, written.len() == 2, false]);
            if written.len() == 1 {
                compartment.on_way_to_handler(page(2), PAGE, true);
                assert_eq!(TAKEN_UP.take(), [(vec![(page(2), PAGE)], true)]);
            }
            assert!(compartment.rest(Duration::ZERO).unwrap());
        }
    }

    /// The kernel's code takes a right away in the page tables itself where nobody else is in the compartment. A
    /// thread that comes after has its processor forget before it runs, once, and who is there is counted. What it
    /// changed with another thread there is waited for with the process's next changes.
    #[test]
    fn nfr4_what_the_kernels_code_took_by_itself_is_forgotten_by_whoever_runs_next() {
        let (compartment, _page) = with_a_page::<false>();
        let visits = [const { AtomicU64::new(0) }; 3];
        // SAFETY: nothing runs, and the words outlive the compartment's last use of them below.
        unsafe { compartment.count_visits(&visits) };
        let seen = || [0, 1, 2].map(|word: usize| visits[word].load(Ordering::SeqCst));
        let mut thread = compartment.thread().unwrap();
        thread.run().unwrap();
        assert_eq!(seen(), [1, 1, 0]);
        FORGOT.set(0);
        thread.run().unwrap();
        assert_eq!(FORGOT.get(), 0, "nothing went");
        visits[2].store(1, Ordering::SeqCst);
        thread.run().unwrap();
        thread.run().unwrap();
        assert_eq!((FORGOT.get(), seen()), (1, [4, 4, 1]));
        // One that looks for the page it touched counts as there until the entries are.
        compartment.hide(0).unwrap();
        compartment.hide(0).unwrap();
        assert_eq!(seen(), [5, 4, 1]);
        compartment.show_all();
        assert_eq!(seen(), [5, 5, 1]);
        let told = || compartment.forgets.load(Ordering::SeqCst);
        compartment.settle().unwrap();
        let before = told();
        compartment.settle().unwrap();
        assert_eq!(told(), before);
        visits[2].store(2, Ordering::SeqCst);
        compartment.settle().unwrap();
        assert_eq!(told(), before + 1);
        drop(thread);
    }

    /// Threads that run one after another at once have a processor each, unless the host has nothing
    /// left for one more: then they share, and the process goes on.
    #[test]
    fn nfr5_a_thread_that_the_host_makes_no_processor_for_shares_one() {
        MOST.set(3);
        let (compartment, _page) = with_a_page::<false>();
        let mut threads = [(); 3].map(|()| compartment.thread().unwrap());
        REFUSES.set(true);
        assert!(threads[0].run().is_err(), "there is none to share");
        REFUSES.set(false);
        threads[0].run().unwrap();
        REFUSES.set(true);
        for _ in 0..3 {
            for thread in &mut threads {
                thread.run().unwrap();
            }
        }
        assert_eq!(compartment.processors(), 1);
    }

    /// A processor that is made later may remember memory that went, until one that code ran on before has
    /// run something. That is once for each that is made, and nothing where there is one processor.
    #[test]
    fn x_fr2_a_processor_that_is_made_later_runs_after_one_that_was_there_did() {
        MOST.set(2);
        let (compartment, _page) = with_a_page::<false>();
        let mut first = compartment.thread().unwrap();
        let mut second = compartment.thread().unwrap();
        first.run().unwrap();
        first.run().unwrap();
        // The second is made while the first is used.
        drop((first.sit().unwrap(), second.sit().unwrap()));
        assert_eq!(compartment.processors(), 2);
        assert!(PASSES.take().is_empty(), "nothing ran on the later one");
        second.run().unwrap();
        assert_eq!(PASSES.take(), [0]);
        for thread in [&mut first, &mut second] {
            thread.run().unwrap();
        }
        assert!(PASSES.take().is_empty(), "it is over");
    }

    /// The hypervisor keeps memory for each processor. With as many as the host runs threads at once, those
    /// that rest go round, however short that was, and only a thread that finds all in use has one more.
    #[test]
    fn nfr1_no_more_processors_than_the_host_runs_threads_at_once_unless_all_are_used() {
        MOST.set(8);
        AT_ONCE.set(Some(2));
        let (compartment, _page) = with_a_page::<false>();
        let mut threads = [(); 6].map(|()| compartment.thread().unwrap());
        drop((threads[0].sit().unwrap(), threads[1].sit().unwrap()));
        for _ in 0..50 {
            for thread in &mut threads {
                thread.run().unwrap();
            }
        }
        assert_eq!(compartment.processors(), 2);
        let used = (threads[0].sit().unwrap(), threads[1].sit().unwrap());
        // It may have what the other two wait for.
        drop(threads[2].sit().unwrap());
        assert_eq!(compartment.processors(), 3);
        drop(used);
    }

    /// To make a processor takes the host milliseconds. A thread that needs one meanwhile has the first that
    /// comes to rest.
    #[test]
    fn nfr4_a_processor_that_rests_is_had_while_another_one_is_made() {
        MOST.set(8);
        let (compartment, _page) = with_a_page::<false>();
        // What a test does as a processor is made outlives what borrows the compartment.
        let compartment: &'static Compartment<_> = Box::leak(Box::new(compartment));
        let [first, second, mut third] = [(); 3].map(|()| compartment.thread().unwrap());
        let first: &'static Thread<'_, _> = Box::leak(Box::new(first));
        let used = first.sit().unwrap();
        MAKING.set(Some(Box::new(move || {
            drop(used);
            third.run().unwrap();
            assert_eq!(compartment.processors(), 1);
        })));
        assert_eq!(second.sit().unwrap().index, 1);
        assert!(MAKING.take().is_none());
        assert_eq!(compartment.processors(), 2);
    }

    /// The hypervisor gives back what it keeps for processors only with the partition. So one that has many that
    /// nobody uses goes once the process is still for a moment, though some of its threads work.
    #[test]
    fn nfr1_a_partition_with_many_unused_processors_goes_while_threads_work() {
        const LONG: Duration = Duration::from_millis(50);
        MOST.set(8);
        let (compartment, _page) = with_a_page::<false>();
        let mut threads = [(); 6].map(|()| compartment.thread().unwrap());
        drop(threads.each_ref().map(|thread| thread.sit().unwrap()));
        assert_eq!(compartment.processors(), 6);
        assert_eq!(
            compartment.rest_with_many(Duration::from_secs(3600), Duration::ZERO),
            Ok(false),
            "they were just used"
        );
        std::thread::sleep(LONG);
        threads[0].run().unwrap();
        let used = threads[0].sit().unwrap();
        assert_eq!(
            compartment.rest_with_many(LONG, Duration::ZERO),
            Ok(false),
            "a thread works"
        );
        drop(used);
        assert_eq!(
            compartment.rest_with_many(LONG, Duration::from_secs(3600)),
            Ok(false),
            "it is not still"
        );
        assert_eq!(compartment.rest_with_many(LONG, Duration::ZERO), Ok(true));
        assert!(compartment.rests());

        // A few are not worth it.
        threads[0].run().unwrap();
        std::thread::sleep(LONG);
        assert_eq!(compartment.rest_with_many(LONG, Duration::ZERO), Ok(false));
        assert_eq!(compartment.processors(), 1);
    }

    /// A thread that begins to run need not wait for one that runs already. Whoever took something
    /// away does.
    #[test]
    fn nfr1_only_who_took_something_away_waits_for_the_threads_that_ran_before() {
        let (compartment, _page) = with_a_page::<false>();
        let mut thread = compartment.thread().unwrap();
        thread.run().unwrap();
        let ran = |told| {
            let partition = compartment.partition();
            let processors = &partition.as_ref().unwrap().processors;
            let one = processors.all().next().unwrap();
            one.forgot.load(Ordering::SeqCst) == told
        };
        // The thread is in its code, as its processor says, and has not heard of anything.
        let inside = |is: bool| {
            let partition = compartment.partition();
            let one = partition.as_ref().unwrap().processors.all().next();
            one.unwrap().inside.store(is, Ordering::SeqCst);
        };
        let told = compartment.forgets.load(Ordering::SeqCst);
        inside(true);
        compartment.detach_part(1 << 30, PAGE);
        let (asked, is_asked) = std::sync::mpsc::channel();
        let settled = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let settles = std::thread::spawn({
            let (compartment, settled) = (compartment.clone(), settled.clone());
            move || {
                let sent = compartment.settle_after(&|| asked.send(()).unwrap());
                settled.store(true, Ordering::SeqCst);
                sent
            }
        });
        is_asked.recv_timeout(Duration::from_secs(20)).unwrap();
        assert_eq!(compartment.forgets.load(Ordering::SeqCst), told + 1);
        assert!(!ran(told + 1));
        assert!(!settled.load(Ordering::SeqCst), "a thread is in its code");
        // One that begins to run forgets first, and that is what the other waits for.
        inside(false);
        thread.run().unwrap();
        settles.join().unwrap().unwrap();
        assert!(ran(told + 1));
        // With nothing gone there is nobody to wait for.
        inside(true);
        let calls = std::cell::Cell::new(0);
        (compartment.settle_after(&|| calls.set(calls.get() + 1))).unwrap();
        inside(false);
        assert_eq!(calls.get(), 1);
        assert_eq!(compartment.forgets.load(Ordering::SeqCst), told + 1);
    }

    /// Has the tables be there if they are folded. Returns whether they were.
    fn unfolded<const BOUND: bool>(compartment: &Compartment<Fake<BOUND>>) -> bool {
        let mut moved = false;
        let mut ways = compartment.ways.lock().unwrap();
        ways.tables.unfold(|_, _| moved = true);
        moved
    }

    /// A compartment with a page attached, and so with tables of its own.
    fn with_a_page<const BOUND: bool>() -> (Arc<Compartment<Fake<BOUND>>>, Pages) {
        let ways = Ways::new(1 << 40);
        let made = Compartment::new(SyscallTrap::Target, ways).unwrap();
        let mut page = Pages::new(1);
        let memory = Memory {
            base: page.bytes_mut().as_mut_ptr(),
            len: PAGE,
            write: true,
        };
        // SAFETY: the page is kept beside the compartment.
        unsafe { made.attach_part(1 << 30, memory, 0, PAGE, Access::READ_WRITE) }.unwrap();
        (Arc::new(made), page)
    }

    fn stands_over_its_tables<const BOUND: bool>() {
        let (compartment, _page) = with_a_page::<BOUND>();
        for _ in 0..3 {
            assert!(compartment.rest(Duration::ZERO).unwrap());
            // Other host threads look whether it may rest and fold while one wakes it.
            let other = compartment.clone();
            MEANWHILE.set(Some(Box::new(move || {
                assert!(!other.rest(Duration::ZERO).unwrap());
                other.fold();
            })));
            let awake = compartment.awake().unwrap();
            assert!(MEANWHILE.take().is_none());
            // The partition is given the tables' memory at the first touch, and never again.
            let partition = compartment.partition();
            let given = compartment.attach_late(partition.as_ref().unwrap(), TABLES_AT);
            assert_eq!(given, Ok(Some(true)));
            assert!(!unfolded(&compartment), "it was given what the tables left");
            compartment.fold();
            assert!(!unfolded(&compartment), "folded while a partition has them");
            drop((partition, awake));
        }
    }

    #[test]
    fn nfr1_no_partition_stands_over_folded_tables() {
        stands_over_its_tables::<false>();
        // And where a processor answers only the host thread that made it.
        stands_over_its_tables::<true>();
    }

    #[test]
    fn nfr4_a_counter_is_looked_at_once_the_code_asked_for_the_time() {
        let (compartment, _page) = with_a_page::<false>();
        let mut thread = compartment.thread().unwrap();
        let looked = |thread: &mut Thread<'_, Fake<false>>| {
            thread.run().unwrap();
            thread.run().unwrap();
            CLOCKS.replace(0)
        };
        assert_eq!(looked(&mut thread), 0, "nobody asked for the time");
        thread.wants_clock();
        assert_eq!(looked(&mut thread), 1);
        thread.wants_clock();
        assert_eq!(looked(&mut thread), 0, "it is known");

        // The next partition's counter is another one.
        assert!(compartment.rest(Duration::ZERO).unwrap());
        assert_eq!(looked(&mut thread), 0);
        // After a sleep it may be far from the host's, and the code may read it by itself.
        SLEPT.set(1);
        assert_eq!(looked(&mut thread), 1);
        thread.wants_clock();
        assert_eq!(looked(&mut thread), 0);
    }

    #[test]
    fn x_nfr2_a_counter_is_looked_at_once_the_kernels_code_left_for_it_often() {
        let (compartment, _page) = with_a_page::<false>();
        let mut thread = compartment.thread().unwrap();
        let looked = |thread: &mut Thread<'_, Fake<false>>| {
            thread.run().unwrap();
            thread.run().unwrap();
            CLOCKS.replace(0)
        };
        for _ in 0..2 {
            thread.run().unwrap();
            for _ in 1..CLOCKS_MISSED {
                thread.misses_clock();
                assert_eq!(looked(&mut thread), 0, "it costs more than it saved so far");
            }
            thread.misses_clock();
            assert_eq!(looked(&mut thread), 1);
            thread.misses_clock();
            assert_eq!(looked(&mut thread), 0, "it is known");
            // The next partition's counter is another one.
            assert!(compartment.rest(Duration::ZERO).unwrap());
        }
    }

    /// The host is busy as it is looked at, and nothing can be told. The code goes on leaving for the time,
    /// so it is looked at again, each time after twice as often.
    #[test]
    fn x_nfr2_a_counter_that_could_not_be_told_is_looked_at_again() {
        let (compartment, _page) = with_a_page::<false>();
        let mut thread = compartment.thread().unwrap();
        let looked = |thread: &mut Thread<'_, Fake<false>>| {
            thread.run().unwrap();
            thread.run().unwrap();
            CLOCKS.replace(0)
        };
        UNSURE.set(true);
        for _ in 1..CLOCKS_MISSED {
            thread.misses_clock();
        }
        assert_eq!(looked(&mut thread), 0);
        thread.misses_clock();
        assert_eq!(looked(&mut thread), 1);
        for more in [CLOCKS_MISSED, 2 * CLOCKS_MISSED] {
            UNSURE.set(more == CLOCKS_MISSED);
            // The program's own code asks for it as well.
            for ask in 1..more {
                match ask % 2 {
                    0 => thread.wants_clock(),
                    _ => thread.misses_clock(),
                }
                assert_eq!(looked(&mut thread), 0, "{ask} of {more}");
            }
            thread.misses_clock();
            assert_eq!(looked(&mut thread), 1);
        }
        thread.misses_clock();
        assert_eq!(looked(&mut thread), 0, "it is known");
    }

    #[test]
    fn nfr1_what_a_change_unfolded_is_folded_without_taking_a_woken_partition_down() {
        let (compartment, _page) = with_a_page::<false>();
        assert!(compartment.rest(Duration::ZERO).unwrap());
        compartment.detach_part(1 << 30, PAGE);
        compartment.fold();
        assert!(unfolded(&compartment), "it still rested");

        // A thread wakes it between the change and the folding.
        drop(compartment.awake().unwrap());
        let made = MADE.get();
        compartment.fold();
        assert!(!compartment.rests());
        drop(compartment.awake().unwrap());
        assert_eq!(MADE.get(), made, "the partition was made again");
    }
}
