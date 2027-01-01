//! Where a guest thread's time goes, counted in the memory of its channel, for a kernel made to
//! be tested (the feature `counts`).
//!
//! A request passes three stretches: from when the thread asks until the kernel's side has it,
//! until that side answers, and until the thread has the answer. Both sides write when each one
//! ends into the channel, on the host's one clock, and the thread adds them up. A side that
//! slept had to be woken by the other, which is counted apart: it is what the host's scheduler
//! takes, not the kernel. The kernel's process reads the sums of a thread at any time and asks it
//! nothing, so looking changes nothing.

use super::host;
use super::Request;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

/// What a thread asks for, as the sums keep them apart: system calls, touches of memory that is
/// not there, and all else (a change it applied, a stop, its frame).
pub const KINDS: usize = 3;
/// How many calls, by their numbers, a thread counts one by one. Those of any other number are
/// among its calls only.
pub const NUMBERS: usize = 83;
/// The answers of a kind are also counted by how long the kernel worked for each: under one
/// microsecond, under two, under four and so on, and in the last all that took longer.
pub const LENGTHS: usize = 16;
/// The host's processors that are told apart. Those past them are counted on the last.
pub const PROCESSORS: usize = 64;
/// An answer that took longer waited for something that happened, and is no work of the kernel's.
pub const LONG: u64 = 1_000_000;

/// A side that slept though the other was done within this would have met it awake, had it waited
/// twice as long before it slept as it does.
pub const SOON: u64 = 2 * super::Channel::SPIN.as_nanos() as u64;

/// The sums of one kind of request, in this order. Times are in nanoseconds.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(usize)]
pub enum Sum {
    /// The requests.
    #[default]
    Asked,
    /// Until the kernel's side had them, where it was awake.
    Taken,
    /// Those whose taker slept, and the time until it had them.
    TakerWoken,
    TakenWoken,
    /// Until the answer, where that took no longer than [`LONG`].
    Worked,
    /// Those that waited for something, and that time.
    Waits,
    Waited,
    /// Until the thread had the answer, where it was awake.
    Back,
    /// Those whose thread slept, and the time from the answer until it went on.
    ThreadWoken,
    BackWoken,
    /// Of those whose taker slept, the ones asked within [`SOON`] of the thread's last answer.
    TakerSoon,
    /// Of those whose thread slept, the ones answered within [`SOON`].
    ThreadSoon,
}
const SUMS: usize = 12;

/// What a thread does between requests, and what it did for its process. Times are in
/// nanoseconds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(usize)]
pub enum Work {
    /// How often its code was let run, how long, and how often it left the compartment for
    /// something the host's process answers itself (`cpuid`, a page attached late, a stop that
    /// was for another).
    Runs,
    Ran,
    LeftForHost,
    /// The passes that applied the kernel's changes to the address space, the changes, and the
    /// time, with that spent waiting for the address space.
    Passes,
    Changes,
    Applied,
    Locked,
    /// The hypervisor's calls in those passes, each with its time.
    Attached,
    Attaching,
    Detached,
    Detaching,
    Settled,
    Settling,
    Released,
    Releasing,
    /// The pieces of the kernel's memory it named as having no page of, and those it let go of as
    /// the kernel had it.
    NamedIdle,
    LetGo,
    /// What the passes asked the host itself for, each with its time: a piece of the kernel's
    /// memory mapped and unmapped, detached pages of it let go of, pages of the process's own made
    /// and dropped, and a view of a file made and gone.
    Given,
    Giving,
    Took,
    Taking,
    Rested,
    Resting,
    Made,
    Making,
    Dropped,
    Dropping,
    Viewed,
    Viewing,
    Unviewed,
    Unviewing,
    /// The calls in the passes, of either kind, that took so long that they waited for something,
    /// and their time, which is in that of their kind too.
    Slow,
    Slowly,
    /// Those of them that made a view of a file or let go of one, their time, and the cycles the
    /// thread was on a processor for in them: with few, it waited.
    SlowViews,
    SlowViewing,
    SlowViewCycles,
    /// Their time while the process had no partition yet, which another thread of it makes as the
    /// first pages are attached, and their time in a process that the host serves behind others.
    SlowViewingUnmade,
    SlowViewingLow,
    /// The waits for the address space that took long, and their time, which is in [`Work::Locked`]
    /// too: another thread had it meanwhile.
    LockedLong,
    LockedLongly,
    /// The changes that gave the process pages of its own, as many as came right after or before
    /// ones the thread was given lately, and as many as came in the same 64 KiB as such ones and
    /// not beside them.
    Owned,
    OwnedNext,
    OwnedNear,
    /// The changes that said only what the process had already.
    Same,
    /// What the settling is made of: the hypervisor taking up pages, with the time, and processors
    /// told to forget where pages were, with the time until all had, and those taken out for it.
    Filled,
    Filling,
    /// The calls for that after which some pages were left for the code's touch.
    Unfilled,
    Forgot,
    Forgetting,
    Canceled,
    /// The touches of memory that the kernel's code in the compartment heard of there, those of
    /// them it was done with there, and the touches of what another thread had the kernel give the
    /// process already, which only applied that. Each of the first costs two ways out of the
    /// compartment, and one more where it is not done there.
    Touched,
    TouchedThere,
    TouchedGiven,
    /// The stops of the thread's own code that the kernel's code in the compartment heard of there.
    StoppedThere,
    /// The touches by an instruction that fills or copies memory, and how many bytes each was
    /// still to write.
    Filler,
    FillerLeft,
    Copier,
    CopierLeft,
    /// The cycles the thread was on a processor for: until its first request was answered, waiting for
    /// each answer after that, applying changes, attaching pieces of the kernel's memory, and in all
    /// else, which is its own code and the kernel's in the compartment, with the ways in and out. The
    /// times above are the clock's: a thread that waits for a processor spends those and not these.
    CyclesFirst,
    CyclesWaiting,
    CyclesApplying,
    CyclesAttaching,
    CyclesRunning,
    /// The runs of its code of 100 ms and more, their time, and the cycles in them.
    LongRuns,
    LongRan,
    LongRanCycles,
    /// The pieces of the kernel's memory the kernel's code in the compartment reached for: those the
    /// process had, and those the kernel was asked for. Of the latter, the kernel's code and constants,
    /// and of the rest those the process was asked for before, whatever program it ran.
    PieceFound,
    PieceAsked,
    PieceConstant,
    PieceAgain,
    /// Of those that are not the code and constants: the ones behind the pool, where the kernel's
    /// records of its pages are, and those that were the first the process asked for in their 2 MiB.
    PieceBehind,
    PieceFirstNear,
    /// Those that were attached for that code, and the time.
    PieceAttached,
    PieceAttaching,
    /// The ways out of the middle of the kernel's code, for the kernel's process to go on: at a fault,
    /// which is how that code calls the host, when the host stopped it, and where
    /// it was not to have a piece. Those by the function that is there for it are the last count. Then those of them that were in no call: a touch or an interrupt.
    LeftAtFault,
    LeftStopped,
    LeftWithoutPiece,
    LeftNoCall,
    /// How often its code had to ask the kernel for the time, how often it was then told how the
    /// processor's counter goes with the host's, and how often that could not be told.
    ClockAsked,
    ClockTold,
    ClockUnsure,
    /// What the hypervisor itself counts for the compartment's processors: how long they ran, how much of
    /// that was its own code, how often code touched a page that it had yet to take up, and how long that took.
    ProcessorsRan,
    HypervisorRan,
    PagesMissed,
    PagesMissing,
    /// The runs that those counts are of: a processor that went took what it ran last with it.
    RunsLooked,
    /// The calls of the platform's by kind (`host_calls::Kind`), each with the cycles that the thread was on a
    /// processor for in them. The ones that take memory up or attach it are in the passes, and the last
    /// kind is what only this count asks.
    CalledRun,
    CallingRun,
    CalledRead,
    CallingRead,
    CalledWrite,
    CallingWrite,
    CalledState,
    CallingState,
    CalledMake,
    CallingMake,
    CalledMap,
    CallingMap,
    CalledTakeUp,
    CallingTakeUp,
    CalledLook,
    CallingLook,
    /// How long the runs lasted by the clock, and all the other calls but those that are in the passes.
    LastedRun,
    LastedOthers,
    /// How often the thread waited for the process's memory to be left alone, outside of the passes, and how
    /// long, and the same for what only this count does.
    Stood,
    Standing,
    StoodToLook,
    StandingToLook,
    /// The answers to it that came while another thread of the guest's had the other half of its core, as far
    /// as where each of them asked last says it.
    BesideAnother,
    /// The ways out of the kernel's code that it took by itself, by the function that is there for that.
    LeftByItself,
}
const WORKS: usize = 110;

/// What had a thread apply the kernel's changes to the address space.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(usize)]
pub enum Why {
    /// The kernel, with a word to the thread that waits for nothing of what follows, or to the
    /// thread of the process that hears such words.
    #[default]
    Asked,
    AskedAside,
    /// The kernel, as it gave the process a piece of its memory that the thread waited for.
    Piece,
    /// Changes were there as the kernel answered, with no word of them.
    Answered,
    /// The kernel's code in the compartment gave the program the page it touched.
    Touched,
    /// The program touched a page that the process was yet to put there.
    TouchedGiven,
    /// The kernel's code did, as it wrote for the program.
    KernelTouched,
    /// A call in the compartment took memory away or changed what it may be used for.
    Changed,
    /// The thread was stopped, and changes were there.
    Stopped,
    /// The kernel's code reached for a piece of its memory, and changes were there.
    Reached,
}
impl Why {
    /// Each, with what it is called where the sums are said.
    pub const ALL: [(Why, &'static str); 10] = [
        (Why::Asked, "the kernel asked the thread"),
        (Why::AskedAside, "the kernel asked the process"),
        (Why::Piece, "a piece came"),
        (Why::Answered, "with an answer"),
        (Why::Touched, "a touch"),
        (Why::TouchedGiven, "a touch of what was given"),
        (Why::KernelTouched, "a touch by the kernel's code"),
        (Why::Changed, "a call"),
        (Why::Stopped, "a stop"),
        (Why::Reached, "a reach for a piece"),
    ];
}

/// The passes of one [`Why`]: how many, the changes in them, their time in nanoseconds, those that
/// had one change alone, and those that had another processor of the process forget where pages
/// were.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Passes {
    pub times: u64,
    pub changes: u64,
    pub took: u64,
    pub single: u64,
    pub told: u64,
}
const PASSES: usize = 5;

impl Passes {
    fn words(self) -> [u64; PASSES] {
        [self.times, self.changes, self.took, self.single, self.told]
    }
}

#[repr(C)]
struct Number {
    /// The call's number and one, 0 for a place nobody has.
    call: AtomicU64,
    times: AtomicU64,
    /// Until the thread went on, all stretches together, of answers no longer than [`LONG`].
    took: AtomicU64,
}

/// What the channel's memory keeps. Fresh memory is all zeroes: nothing yet.
#[repr(C)]
pub(super) struct Kept {
    asked_at: AtomicU64,
    taken_at: AtomicU64,
    answered_at: AtomicU64,
    /// How long the thread had its last answer when it asked.
    away_for: AtomicU64,
    /// The kernel's side slept before it took the request.
    taker_slept: AtomicU64,
    /// When the thread first asked, its number on the host, and the guest's number of it, where a
    /// call of its own said it.
    began: AtomicU64,
    host_thread: AtomicU64,
    guest_thread: AtomicU64,
    /// The call the thread was in, and one, as it left the kernel's code in its compartment.
    left_in: AtomicU64,
    sums: [[AtomicU64; SUMS]; KINDS],
    lengths: [[AtomicU64; LENGTHS]; KINDS],
    works: [AtomicU64; WORKS],
    passes: [[AtomicU64; PASSES]; Why::ALL.len()],
    asked_on: [AtomicU32; PROCESSORS],
    taken_on: [AtomicU32; PROCESSORS],
    /// The host's processor that it asked on last.
    asked_last_on: AtomicU32,
    numbers: [Number; NUMBERS],
}

/// Which threads of the guest's run on which of the host's processors, as the kernel's process sees it: from an
/// answer until the thread asks again, on the processor that it asked on last.
struct Running([AtomicU64; PROCESSORS]);

static RUNNING: Running = Running([const { AtomicU64::new(0) }; PROCESSORS]);

impl Running {
    /// `thread` runs on `processor` from here on. Whether another one runs on the processor `beside` it, which
    /// is of the same core.
    fn begins(&self, thread: u64, processor: usize, beside: Option<usize>) -> bool {
        self.0[processor % PROCESSORS].store(thread, Ordering::Relaxed);
        beside.is_some_and(|other| {
            ![0, thread].contains(&self.0[other % PROCESSORS].load(Ordering::Relaxed))
        })
    }

    fn ends(&self, thread: u64, processor: usize) {
        let of = &self.0[processor % PROCESSORS];
        let _ = of.compare_exchange(thread, 0, Ordering::Relaxed, Ordering::Relaxed);
    }
}

fn add(to: &AtomicU64, more: u64) {
    to.fetch_add(more, Ordering::Relaxed);
}

/// The numbers of `gettid` and `set_tid_address`, which return the thread's own.
const OWN_NUMBER: [u64; 2] = if cfg!(target_arch = "aarch64") {
    [178, 96]
} else {
    [186, 218]
};

/// What the thread asked, kept until the answer is there.
#[derive(Clone, Copy)]
pub(super) struct Asking {
    kind: usize,
    call: Option<u64>,
    /// The kernel's side takes it when it has something for the thread, not at once: the time
    /// until then is a wait.
    waits: bool,
}

impl Asking {
    pub(super) fn of(request: &Request) -> Self {
        let (kind, call) = match request {
            Request::Syscall(call) | Request::Broke { call, .. } => (0, Some(call.number)),
            Request::Memory { .. } | Request::Refused { .. } => (1, None),
            _ => (2, None),
        };
        Self {
            kind,
            call,
            waits: matches!(request, Request::Spawned),
        }
    }
}

impl Kept {
    /// The thread asks now. Before the request can be seen.
    pub(super) fn asks(&self) {
        let now = host::now();
        if self.began.load(Ordering::Relaxed) == 0 {
            self.host_thread.store(host::thread(), Ordering::Relaxed);
            self.began.store(now, Ordering::Relaxed);
        }
        let away_for = now.saturating_sub(self.answered_at.load(Ordering::Relaxed));
        self.away_for.store(away_for, Ordering::Relaxed);
        let processor = host::processor();
        self.asked_on[processor % PROCESSORS].fetch_add(1, Ordering::Relaxed);
        self.asked_last_on
            .store(processor as u32, Ordering::Relaxed);
        self.asked_at.store(now, Ordering::Relaxed);
    }

    /// The thread is another one of the guest's from here on: nothing of the one before it is counted, and
    /// not how long the host's thread waited in between.
    pub(super) fn begins_anew(&self) {
        // SAFETY: all fields are atomics, any bytes are values of theirs, and the structure is as long as a
        // number of the longer ones and aligned as those are.
        let words = unsafe {
            let first = std::ptr::from_ref(self).cast::<AtomicU64>();
            std::slice::from_raw_parts(first, size_of::<Self>() / size_of::<AtomicU64>())
        };
        let taken_at = self.taken_at.load(Ordering::Relaxed);
        let host_thread = self.host_thread.load(Ordering::Relaxed);
        for word in words {
            word.store(0, Ordering::Relaxed);
        }
        for moment in [&self.asked_at, &self.taken_at, &self.began] {
            moment.store(taken_at, Ordering::Relaxed);
        }
        self.host_thread.store(host_thread, Ordering::Relaxed);
    }

    /// The kernel's side has the request, for which it `slept` or not.
    pub(super) fn takes(&self, slept: bool) {
        self.taken_on[host::processor() % PROCESSORS].fetch_add(1, Ordering::Relaxed);
        RUNNING.ends(self.itself(), self.last_on());
        self.taker_slept.store(slept.into(), Ordering::Relaxed);
        self.taken_at.store(host::now(), Ordering::Relaxed);
    }

    /// The kernel's side answers now. Before the answer can be seen.
    pub(super) fn answers(&self) {
        let processor = self.last_on();
        if RUNNING.begins(self.itself(), processor, host::beside(processor)) {
            self.did(Work::BesideAnother, 1);
        }
        self.answered_at.store(host::now(), Ordering::Relaxed);
    }

    /// A number that no other thread's has in the kernel's process.
    fn itself(&self) -> u64 {
        std::ptr::from_ref(self) as u64
    }

    fn last_on(&self) -> usize {
        self.asked_last_on.load(Ordering::Relaxed) as usize
    }

    /// The thread has the answer to `asking`, for which it `slept` or not. `result` is what a
    /// call returned.
    pub(super) fn has(&self, asking: Asking, slept: bool, result: Option<u64>) {
        let now = host::now();
        let [asked, taken, answered] = [&self.asked_at, &self.taken_at, &self.answered_at]
            .map(|at| at.load(Ordering::Relaxed));
        let sums = &self.sums[asking.kind];
        let sum = |which: Sum, more: u64| add(&sums[which as usize], more);
        sum(Sum::Asked, 1);
        let there = taken.saturating_sub(asked);
        if asking.waits {
            sum(Sum::Waits, 1);
            sum(Sum::Waited, there);
        } else if self.taker_slept.load(Ordering::Relaxed) == 0 {
            sum(Sum::Taken, there);
        } else {
            sum(Sum::TakerWoken, 1);
            sum(Sum::TakenWoken, there);
            let soon = self.away_for.load(Ordering::Relaxed) < SOON;
            sum(Sum::TakerSoon, soon.into());
        }
        let worked = answered.saturating_sub(taken);
        let length = (worked / 1000)
            .checked_ilog2()
            .map_or(0, |two| two as usize + 1);
        add(&self.lengths[asking.kind][length.min(LENGTHS - 1)], 1);
        let long = worked > LONG;
        if long {
            sum(Sum::Waits, 1);
            sum(Sum::Waited, worked);
        } else {
            sum(Sum::Worked, worked);
        }
        let back = now.saturating_sub(answered);
        if slept {
            sum(Sum::ThreadWoken, 1);
            sum(Sum::BackWoken, back);
            sum(Sum::ThreadSoon, (there + worked < SOON).into());
        } else {
            sum(Sum::Back, back);
        }
        // A call that began in the compartment is told by the request it left there for.
        let left_in = self.left_in.swap(0, Ordering::Relaxed);
        let Some(call) = asking.call.or(left_in.checked_sub(1)) else {
            return;
        };
        let own = asking.call.is_some() && OWN_NUMBER.contains(&call);
        if let Some(number) = result.filter(|_| own) {
            self.guest_thread.store(number, Ordering::Relaxed);
        }
        // Only this thread takes places, so one that is free is still free when it is taken.
        let place = (self.numbers.iter())
            .find(|one| [0, call + 1].contains(&one.call.load(Ordering::Relaxed)));
        if let Some(place) = place {
            place.call.store(call + 1, Ordering::Relaxed);
            add(&place.times, 1);
            add(&place.took, there + back + if long { 0 } else { worked });
        }
    }

    pub(super) fn leaves_in(&self, call: u64) {
        self.left_in.store(call + 1, Ordering::Relaxed);
    }

    pub(super) fn did(&self, work: Work, more: u64) {
        add(&self.works[work as usize], more);
    }

    pub(super) fn passed(&self, why: Why, passes: Passes) {
        for (sum, more) in self.passes[why as usize].iter().zip(passes.words()) {
            add(sum, more);
        }
    }

    pub(super) fn work(&self, work: Work) -> u64 {
        self.works[work as usize].load(Ordering::Relaxed)
    }

    pub(super) fn read(&self) -> Counts {
        let word = |of: &AtomicU64| of.load(Ordering::Relaxed);
        let half = |of: &AtomicU32| u64::from(of.load(Ordering::Relaxed));
        Counts {
            began: word(&self.began),
            host_thread: word(&self.host_thread),
            guest_thread: word(&self.guest_thread),
            sums: std::array::from_fn(|kind| std::array::from_fn(|at| word(&self.sums[kind][at]))),
            lengths: std::array::from_fn(|kind| {
                std::array::from_fn(|at| word(&self.lengths[kind][at]))
            }),
            works: std::array::from_fn(|at| word(&self.works[at])),
            passes: std::array::from_fn(|why| {
                std::array::from_fn(|at| word(&self.passes[why][at]))
            }),
            asked_on: std::array::from_fn(|at| half(&self.asked_on[at])),
            taken_on: std::array::from_fn(|at| half(&self.taken_on[at])),
            numbers: (self.numbers.iter())
                .take_while(|one| word(&one.call) != 0)
                .map(|one| (word(&one.call) - 1, (word(&one.times), word(&one.took))))
                .collect(),
        }
    }
}

/// A thread's sums at one moment, or those of several together, or what came to them between two
/// moments.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Counts {
    /// When the thread first asked, on the host's clock, 0 if it never did, and its number there.
    pub began: u64,
    pub host_thread: u64,
    /// The guest's number of the thread, 0 where it never asked for it.
    pub guest_thread: u64,
    sums: [[u64; SUMS]; KINDS],
    /// By kind and by how long the kernel worked for each ([`LENGTHS`]): how many.
    pub lengths: [[u64; LENGTHS]; KINDS],
    works: [u64; WORKS],
    passes: [[u64; PASSES]; Why::ALL.len()],
    /// How often it asked on each of the host's processors, and how often it was heard on each.
    pub asked_on: [u64; PROCESSORS],
    pub taken_on: [u64; PROCESSORS],
    /// By a call's number: how many, and the time they took.
    pub numbers: std::collections::BTreeMap<u64, (u64, u64)>,
}

impl Default for Counts {
    fn default() -> Self {
        Self {
            began: 0,
            host_thread: 0,
            guest_thread: 0,
            sums: [[0; SUMS]; KINDS],
            lengths: [[0; LENGTHS]; KINDS],
            works: [0; WORKS],
            passes: Default::default(),
            asked_on: [0; PROCESSORS],
            taken_on: [0; PROCESSORS],
            numbers: Default::default(),
        }
    }
}

impl Counts {
    pub fn sum(&self, kind: usize, which: Sum) -> u64 {
        self.sums[kind][which as usize]
    }

    pub fn work(&self, which: Work) -> u64 {
        self.works[which as usize]
    }

    /// The passes that applied changes for `why`.
    pub fn passes(&self, why: Why) -> Passes {
        let [times, changes, took, single, told] = self.passes[why as usize];
        Passes {
            times,
            changes,
            took,
            single,
            told,
        }
    }

    /// The time in which the thread kept somebody busy or was on its way, in nanoseconds: all but
    /// its waits for something to happen.
    pub fn busy(&self) -> u64 {
        const TIMES: [Sum; 5] = [
            Sum::Taken,
            Sum::TakenWoken,
            Sum::Worked,
            Sum::Back,
            Sum::BackWoken,
        ];
        let asked = (0..KINDS).flat_map(|kind| TIMES.map(|which| self.sum(kind, which)));
        asked.sum::<u64>() + self.work(Work::Ran) + self.work(Work::Applied)
    }

    fn with(&self, other: &Counts, join: impl Fn(u64, u64) -> u64) -> Counts {
        let mut all = self.clone();
        let theirs = (other.sums.iter().flatten())
            .chain(other.lengths.iter().flatten())
            .chain(&other.works)
            .chain(other.passes.iter().flatten())
            .chain(&other.asked_on)
            .chain(&other.taken_on);
        let ours = (all.sums.iter_mut().flatten())
            .chain(all.lengths.iter_mut().flatten())
            .chain(&mut all.works)
            .chain(all.passes.iter_mut().flatten())
            .chain(&mut all.asked_on)
            .chain(&mut all.taken_on);
        for (ours, theirs) in ours.zip(theirs) {
            *ours = join(*ours, *theirs);
        }
        for (number, (times, took)) in &other.numbers {
            let one = all.numbers.entry(*number).or_default();
            *one = (join(one.0, *times), join(one.1, *took));
        }
        all
    }

    /// Both together.
    pub fn and(&self, other: &Counts) -> Counts {
        self.with(other, |one, two| one + two)
    }

    /// What came since `before`, an earlier reading of the same thread.
    pub fn since(&self, before: &Counts) -> Counts {
        self.with(before, |now, then| now.saturating_sub(then))
    }
}
