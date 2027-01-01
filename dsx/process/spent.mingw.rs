//! Where a guest process's time goes on Windows, for a kernel made to be tested (the feature
//! `settle-dump`): each process says it once, when it ends, for the threads that ended in it. A
//! line for each thread filled the kernel's log before the guest had started. A build that ships
//! reads no clock for it and says nothing.

use dsx_memory::{Access, Attach, Memory, Step};
use dsx_syscall::{Channel, Compartment, Exit, Request, Thread};
use std::cell::{Cell, RefCell};
use std::io::Write;
use std::time::{Duration, Instant};

/// The time now, in a build that says where it goes.
pub fn clock() -> Option<Instant> {
    cfg!(feature = "settle-dump").then(Instant::now)
}

fn since(from: Option<Instant>) -> Duration {
    from.map_or(Duration::ZERO, |from| from.elapsed())
}

/// How often something was done, and the time it took together.
#[derive(Clone, Copy, Default)]
struct Count(u64, Duration);

impl Count {
    fn add(&mut self, from: Option<Instant>) {
        self.0 += 1;
        self.1 += since(from);
    }

    fn join(&mut self, other: Count) {
        self.0 += other.0;
        self.1 += other.1;
    }
}

impl std::fmt::Display for Count {
    fn fmt(&self, to: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(to, "{} ({} us)", self.0, self.1.as_micros())
    }
}

/// What applying the kernel's changes was made of, for all threads of a process together. What
/// is in none of the compartment's calls is the process's own bookkeeping, its views and its
/// pages.
#[derive(Default)]
pub struct Applying {
    /// Passes that found changes, and the time in them.
    passes: Count,
    changes: u64,
    /// Every pass waits for the compartment and for the one lock first.
    waited: Count,
    attached: Count,
    detached: Count,
    settled: Count,
    released: Count,
    /// What the host itself was asked for, by [`Step`].
    host: [Count; STEPS],
}

/// The compartment's calls that are counted, and the kinds of [`Step`] after them.
const CALLS: usize = 4;
const STEPS: usize = 8;

impl Applying {
    /// A pass asked for the lock at `asked`, had it at `from`, and applied `changes` changes
    /// through `to`. What it was made of is returned, for the thread that made it.
    pub fn applied(
        &mut self,
        asked: Option<Instant>,
        from: Option<Instant>,
        changes: u64,
        to: Timed<'_>,
    ) -> Passed {
        let locked = asked
            .zip(from)
            .map_or(Duration::ZERO, |(asked, from)| from - asked);
        self.waited.join(Count(1, locked));
        if changes == 0 {
            return Passed::default();
        }
        let took = since(from);
        self.passes.join(Count(1, took));
        self.changes += changes;
        let one = to.took.into_inner();
        for (all, one) in self.host.iter_mut().zip(&one[CALLS..]) {
            all.join(*one);
        }
        for (all, one) in [
            (&mut self.attached, one[0]),
            (&mut self.detached, one[1]),
            (&mut self.settled, one[2]),
            (&mut self.released, one[3]),
        ] {
            all.join(one);
        }
        Passed {
            changes,
            locked,
            took,
            calls: one,
            slow: to.slow.into_inner(),
            #[cfg(feature = "settle-dump")]
            settling: to.to.settling(),
            slow_views: to.slow_views.into_inner(),
            ..Passed::default()
        }
    }
}

/// What one pass that applied the kernel's changes was made of.
// Read by nobody in a build that counts nothing.
#[cfg_attr(not(feature = "settle-dump"), allow(dead_code))]
#[derive(Default)]
pub struct Passed {
    changes: u64,
    locked: Duration,
    took: Duration,
    calls: [Count; CALLS + STEPS],
    slow: Count,
    #[cfg(feature = "settle-dump")]
    settling: dsx_syscall::Settling,
    /// The slow ones that made a view or let go of one.
    slow_views: SlowViews,
    named: u64,
    let_go: u64,
    own: Given,
}

impl Passed {
    /// The pass also named `named` pieces that the process has no page of, and let go of `let_go`.
    pub fn with_pieces(self, named: u64, let_go: u64) -> Self {
        Self {
            named,
            let_go,
            ..self
        }
    }

    /// The pass gave the process pages of its own, as `own` counted them.
    pub fn with_own(self, own: Given) -> Self {
        Self { own, ..self }
    }

    /// Counts the pass, which was made for what [`because`] was told last, for the thread of
    /// `channel`, which made it, in a build that counts.
    pub fn tell(&self, _channel: &Channel) {
        #[cfg(feature = "settle-dump")]
        {
            use dsx_syscall::channel::counts::{Passes, Work};
            if self.changes == 0 && self.named == 0 {
                return;
            }
            let passes = Passes {
                times: 1,
                changes: self.changes,
                took: self.took.as_nanos() as u64,
                single: (self.changes == 1).into(),
                told: (self.settling.forgot != 0).into(),
            };
            _channel.passed(BECAUSE.get(), passes);
            let ns = |took: Duration| took.as_nanos() as u64;
            let [attached, detached, settled, released, ..] = self.calls;
            for (count, (times, took)) in self.calls[CALLS..].iter().zip([
                (Work::Given, Work::Giving),
                (Work::Took, Work::Taking),
                (Work::Rested, Work::Resting),
                (Work::Made, Work::Making),
                (Work::Dropped, Work::Dropping),
                (Work::Viewed, Work::Viewing),
                (Work::Unviewed, Work::Unviewing),
            ]) {
                _channel.did(times, count.0);
                _channel.did(took, ns(count.1));
            }
            if self.locked >= SLOW {
                _channel.did(Work::LockedLong, 1);
                _channel.did(Work::LockedLongly, ns(self.locked));
            }
            for (work, more) in [
                (Work::Same, self.calls[CALLS + SAME].0),
                (Work::Filled, self.settling.filled),
                (Work::Filling, self.settling.filling),
                (Work::Unfilled, self.settling.unfilled),
                (Work::Forgot, self.settling.forgot),
                (Work::Forgetting, self.settling.forgetting),
                (Work::Canceled, self.settling.canceled),
                (Work::Owned, self.own.times),
                (Work::OwnedNext, self.own.next),
                (Work::OwnedNear, self.own.near),
                (Work::Passes, 1),
                (Work::Changes, self.changes),
                (Work::Applied, ns(self.took)),
                (Work::Locked, ns(self.locked)),
                (Work::Attached, attached.0),
                (Work::Attaching, ns(attached.1)),
                (Work::Detached, detached.0),
                (Work::Detaching, ns(detached.1)),
                (Work::Settled, settled.0),
                (Work::Settling, ns(settled.1)),
                (Work::Released, released.0),
                (Work::Releasing, ns(released.1)),
                (Work::NamedIdle, self.named),
                (Work::LetGo, self.let_go),
                (Work::Slow, self.slow.0),
                (Work::Slowly, ns(self.slow.1)),
                (Work::SlowViews, self.slow_views.all.0),
                (Work::SlowViewing, ns(self.slow_views.all.1)),
                (Work::SlowViewCycles, self.slow_views.cycles),
                (Work::SlowViewingUnmade, ns(self.slow_views.unmade)),
                (Work::SlowViewingLow, ns(self.slow_views.low)),
            ] {
                _channel.did(work, more);
            }
        }
    }
}

/// What the kernel's changes are applied for next.
// Read by nobody in a build that counts nothing.
#[cfg_attr(not(feature = "settle-dump"), allow(dead_code))]
pub enum For<'a> {
    /// The kernel's answer to the thread's request, which was for a piece of the kernel's memory or
    /// not, and which asks for it or not.
    Answer { piece: bool, asked: bool },
    /// The kernel's word to the process.
    Aside,
    /// What the thread left its code for.
    Exit(&'a Exit),
}

#[cfg(feature = "settle-dump")]
thread_local! {
    static BECAUSE: Cell<dsx_syscall::channel::counts::Why> = const {
        Cell::new(dsx_syscall::channel::counts::Why::Asked)
    };
}

/// Keeps what the calling thread applies changes for from here on, in a build that counts.
pub fn because(_what: For<'_>) {
    #[cfg(feature = "settle-dump")]
    {
        use dsx_syscall::channel::counts::Why;
        BECAUSE.set(match _what {
            For::Answer { asked: false, .. } => Why::Answered,
            For::Answer { piece: true, .. } => Why::Piece,
            For::Answer { .. } => Why::Asked,
            For::Aside => Why::AskedAside,
            For::Exit(Exit::Memory { .. }) => Why::TouchedGiven,
            For::Exit(Exit::Touched) => Why::Touched,
            For::Exit(Exit::Changed) => Why::Changed,
            For::Exit(Exit::KernelFault { .. }) => Why::KernelTouched,
            For::Exit(Exit::KernelMemory { .. }) => Why::Reached,
            // Nothing is applied for any other.
            For::Exit(_) => Why::Stopped,
        });
    }
}

/// Counts for the thread of `channel` that its code ran since `from`, in a build that counts.
pub fn ran(_channel: &Channel, _thread: &Thread<'_>, _from: Option<Instant>) {
    #[cfg(feature = "settle-dump")]
    {
        use dsx_syscall::channel::counts::Work;
        /// A run this long is no call's and no touch's.
        const LONG_RUN: Duration = Duration::from_millis(100);
        cycled(_channel, On::Running);
        let on = IN_RUN.take();
        let took = since(_from);
        if took >= LONG_RUN {
            _channel.did(Work::LongRuns, 1);
            _channel.did(Work::LongRan, took.as_nanos() as u64);
            _channel.did(Work::LongRanCycles, on);
        }
        _channel.did(Work::Runs, 1);
        _channel.did(Work::Ran, took.as_nanos() as u64);
        _channel.did(Work::LeftForHost, _thread.left_for_host());
        let [asked, told, unsure] = _thread.clock_asked();
        _channel.did(Work::ClockAsked, asked);
        _channel.did(Work::ClockTold, told);
        _channel.did(Work::ClockUnsure, unsure);
        let [ran, hypervisor, missed, missing] = _thread.hypervisor_counted();
        for (work, more) in [
            (Work::ProcessorsRan, ran),
            (Work::HypervisorRan, hypervisor),
            (Work::PagesMissed, missed),
            (Work::PagesMissing, missing),
            (Work::RunsLooked, _thread.runs_looked()),
        ] {
            _channel.did(work, more);
        }
        #[cfg(target_arch = "x86_64")]
        for (kind, [times, cycles, lasted]) in
            dsx_syscall::host_calls::taken().into_iter().enumerate()
        {
            let [called, calling] = PLATFORM_CALLS[kind];
            _channel.did(called, times);
            _channel.did(calling, cycles);
            match called {
                Work::CalledRun => _channel.did(Work::LastedRun, lasted),
                Work::CalledMap | Work::CalledTakeUp => {}
                _ => _channel.did(Work::LastedOthers, lasted),
            }
        }
        let [stood, looked] = STOOD.take();
        for (works, [times, took]) in [
            ([Work::Stood, Work::Standing], stood),
            ([Work::StoodToLook, Work::StandingToLook], looked),
        ] {
            _channel.did(works[0], times);
            _channel.did(works[1], took);
        }
    }
}

#[cfg(feature = "settle-dump")]
thread_local! {
    /// How often the calling thread waited for the process's memory outside of a pass, and how long, and the same
    /// for what is only done to count.
    static STOOD: Cell<[[u64; 2]; 2]> = const { Cell::new([[0; 2]; 2]) };
}

#[cfg(feature = "settle-dump")]
fn stands<T>(which: usize, wait: impl FnOnce() -> T) -> T {
    let began = Instant::now();
    let held = wait();
    let mut all = STOOD.get();
    all[which][0] += 1;
    all[which][1] += began.elapsed().as_nanos() as u64;
    STOOD.set(all);
    held
}

/// `wait`, which has the process's memory be left alone, and how long that took in a build that counts.
#[inline]
pub fn stood<T>(wait: impl FnOnce() -> T) -> T {
    #[cfg(feature = "settle-dump")]
    return stands(0, wait);
    #[cfg(not(feature = "settle-dump"))]
    wait()
}

/// As [`stood`], for what only a build that counts does.
#[cfg(all(feature = "settle-dump", target_arch = "x86_64"))]
pub fn stood_to_look<T>(wait: impl FnOnce() -> T) -> T {
    stands(1, wait)
}

/// Where the calls of each kind are counted, in the order of `dsx_syscall::host_calls::Kind`.
#[cfg(all(feature = "settle-dump", target_arch = "x86_64"))]
const PLATFORM_CALLS: [[dsx_syscall::channel::counts::Work; 2]; dsx_syscall::host_calls::KINDS] = {
    use dsx_syscall::channel::counts::Work;
    [
        [Work::CalledRun, Work::CallingRun],
        [Work::CalledRead, Work::CallingRead],
        [Work::CalledWrite, Work::CallingWrite],
        [Work::CalledState, Work::CallingState],
        [Work::CalledMake, Work::CallingMake],
        [Work::CalledMap, Work::CallingMap],
        [Work::CalledTakeUp, Work::CallingTakeUp],
        [Work::CalledLook, Work::CallingLook],
    ]
};

/// What a thread did until now.
// Attaching pieces is counted where the kernel's code runs in a compartment, and in a build that counts.
#[cfg_attr(not(feature = "settle-dump"), allow(dead_code))]
#[derive(Clone, Copy, PartialEq)]
pub enum On {
    Waiting,
    Applying,
    Attaching,
    Running,
}

#[cfg(feature = "settle-dump")]
thread_local! {
    /// The thread's cycles when they were counted last, 0 before the first time.
    static COUNTED: Cell<u64> = const { Cell::new(0) };
    /// Those since its last answer, which its run is made of.
    static IN_RUN: Cell<u64> = const { Cell::new(0) };
}

/// Counts for the thread of `channel`, which calls, the cycles it was on a processor for since this was
/// called last, as `on`, in a build that counts.
pub fn cycled(_channel: &Channel, _on: On) {
    #[cfg(feature = "settle-dump")]
    {
        use dsx_syscall::channel::counts::Work;
        let now = cycles();
        let before = COUNTED.replace(now);
        let more = now.saturating_sub(before);
        let work = match _on {
            On::Waiting if before == 0 => Work::CyclesFirst,
            On::Waiting => Work::CyclesWaiting,
            On::Applying => Work::CyclesApplying,
            On::Attaching => Work::CyclesAttaching,
            On::Running => Work::CyclesRunning,
        };
        _channel.did(work, more);
        IN_RUN.set(match _on {
            On::Waiting => 0,
            _ => IN_RUN.get() + more,
        });
    }
}

/// Counts for the thread of `channel` that the kernel's code in the compartment reached for the piece
/// from byte `from`, which the process `has` or the kernel is asked for, in a build that counts.
/// `constant` says that it is of the kernel's code or constants, and `behind` that it is behind the pool.
pub fn reached(_channel: &Channel, _from: u64, _has: bool, _constant: bool, _behind: bool) {
    #[cfg(feature = "settle-dump")]
    {
        use dsx_syscall::channel::counts::Work;
        use std::sync::Mutex;
        /// The pieces that this process asked for.
        static ASKED: Mutex<std::collections::BTreeSet<u64>> =
            Mutex::new(std::collections::BTreeSet::new());
        if _has {
            return _channel.did(Work::PieceFound, 1);
        }
        _channel.did(Work::PieceAsked, 1);
        let mut asked = ASKED.lock().unwrap_or_else(|held| held.into_inner());
        if _constant {
            return _channel.did(Work::PieceConstant, 1);
        }
        const NEAR: u64 = 2 << 20;
        let near = _from - _from % NEAR;
        let first = asked.range(near..near + NEAR).next().is_none();
        _channel.did(Work::PieceFirstNear, first.into());
        _channel.did(Work::PieceBehind, _behind.into());
        _channel.did(Work::PieceAgain, (!asked.insert(_from)).into());
    }
}

/// Counts for the thread of `channel` that it attached a piece of the kernel's memory since `from`, in a
/// build that counts.
pub fn attached(_channel: &Channel, _from: Option<Instant>) {
    #[cfg(feature = "settle-dump")]
    {
        use dsx_syscall::channel::counts::Work;
        cycled(_channel, On::Attaching);
        _channel.did(Work::PieceAttached, 1);
        _channel.did(Work::PieceAttaching, since(_from).as_nanos() as u64);
    }
}

/// Why a thread left the kernel's code in the middle.
#[derive(Debug, Clone, Copy)]
pub enum Leaves {
    /// By the function that is there for that, with nothing asked of the hypervisor.
    Itself,
    Fault,
    Stopped,
    WithoutPiece,
}

/// Counts for the thread of `channel` that it left the kernel's code for `why`, in a build that counts.
/// `call` is what the kernel's registers have for the call's number, which is none for a touch.
#[cfg_attr(not(feature = "settle-dump"), allow(dead_code))]
pub fn leaves(_channel: &Channel, _why: Leaves, _call: Option<u64>) {
    #[cfg(feature = "settle-dump")]
    {
        use dsx_syscall::channel::counts::Work;
        /// No call has a number like this.
        const NO_CALL: u64 = 1024;
        let work = match _why {
            Leaves::Itself => Work::LeftByItself,
            Leaves::Fault => Work::LeftAtFault,
            Leaves::Stopped => Work::LeftStopped,
            Leaves::WithoutPiece => Work::LeftWithoutPiece,
        };
        _channel.did(work, 1);
        match _call.filter(|&call| call < NO_CALL) {
            Some(call) => _channel.leaves_in(call),
            None => _channel.did(Work::LeftNoCall, 1),
        }
    }
}

/// Which way a touch of memory went that the process does not have.
pub enum Touch {
    /// The kernel's code in the compartment hears of it.
    Heard,
    /// It is done with it there.
    There,
    /// What was queued for the process already may be all there is to it.
    Given,
    /// It is none: the thread was stopped, and the kernel's code in the compartment hears of that.
    Stopped,
}

/// Counts for the thread of `channel` what comes of a touch, in a build that counts.
pub fn touched(_channel: &Channel, _way: Touch) {
    #[cfg(feature = "settle-dump")]
    {
        use dsx_syscall::channel::counts::Work;
        let work = match _way {
            Touch::Heard => Work::Touched,
            Touch::There => Work::TouchedThere,
            Touch::Given => Work::TouchedGiven,
            Touch::Stopped => Work::StoppedThere,
        };
        _channel.did(work, 1);
    }
}

/// Counts for the thread of `channel` which instruction touched memory, where `exit` says that one
/// did and it is one that repeats, in a build that counts.
pub fn repeated(_channel: &Channel, _thread: &Thread<'_>, _exit: &Exit) {
    #[cfg(all(feature = "settle-dump", target_arch = "x86_64"))]
    {
        use dsx_syscall::channel::counts::Work;
        if !matches!(_exit, Exit::Memory { write: true, .. } | Exit::Touched) {
            return;
        }
        if let Ok(Some((copies, left))) = _thread.left_to_repeat() {
            let (work, bytes) = match copies {
                false => (Work::Filler, Work::FillerLeft),
                true => (Work::Copier, Work::CopierLeft),
            };
            _channel.did(work, 1);
            _channel.did(bytes, left);
        }
    }
}

/// Where [`Step::Same`] is among the steps.
const SAME: usize = 7;

/// How often a thread was given pages of the process's own, and where they came to be beside those
/// it was given before: whether one answer for several pages would have been for pages it uses.
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub struct Given {
    times: u64,
    next: u64,
    near: u64,
}

/// The pages of the process's own a thread was given last, each run by where it begins and ends.
/// A thread goes on in a few places at once, such as what it copies to and what it notes of it.
#[derive(Clone, Copy, Default)]
struct Lately {
    runs: [(u64, u64); 8],
    oldest: usize,
}

impl Lately {
    fn given(&mut self, guest: u64, pages: u64, counted: &mut Given) {
        let (from, to) = (guest, guest + pages * dsx_memory::PAGE);
        let block = |at: u64| at / dsx_memory::VIEW;
        let mut runs = self.runs.iter().filter(|(start, end)| start != end);
        counted.times += 1;
        if (runs.clone()).any(|&(start, end)| end == from || start == to) {
            counted.next += 1;
        } else if runs
            .any(|&(start, end)| block(start) <= block(from) && block(from) <= block(end - 1))
        {
            counted.near += 1;
        }
        self.runs[self.oldest] = (from, to);
        self.oldest = (self.oldest + 1) % self.runs.len();
    }
}

/// Counts in `counted` that the calling thread was given `pages` pages of the process's own at
/// `guest`.
pub fn given(guest: u64, pages: u64, counted: &mut Given) {
    thread_local!(static LATELY: RefCell<Lately> = RefCell::default());
    LATELY.with_borrow_mut(|lately| lately.given(guest, pages, counted));
}

/// A call in a pass that took longer waited for something: no such call has that much to do.
const SLOW: Duration = Duration::from_micros(200);

/// The slow calls that made a view of a file or let go of one, and what tells why.
#[derive(Clone, Copy, Default)]
struct SlowViews {
    all: Count,
    /// How many cycles the thread was on a processor for in them.
    cycles: u64,
    /// Their time while the process had no partition yet, and in a low process.
    unmade: Duration,
    low: Duration,
}

/// A compartment whose calls are counted, and what is asked of the host beside it.
pub struct Timed<'a> {
    to: &'a Compartment,
    took: RefCell<[Count; CALLS + STEPS]>,
    slow: RefCell<Count>,
    slow_views: RefCell<SlowViews>,
    /// The call that took longest, and how long.
    longest: Cell<(usize, Duration)>,
}

/// The calls and the kinds of [`Step`], as [`Timed`] counts them.
const NAMES: [&str; CALLS + STEPS] = [
    "attaching",
    "detaching",
    "settling",
    "releasing",
    "mapping a piece",
    "unmapping a piece",
    "letting go of pages",
    "making pages",
    "dropping pages",
    "making a view",
    "letting go of a view",
    "nothing new",
];
/// The first of the two that are of views.
const VIEWS: usize = 9;

/// How many cycles all threads of this process were on a processor for until now.
fn all_cycles() -> u64 {
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    use windows_sys::Win32::System::WindowsProgramming::QueryProcessCycleTime;
    let mut cycles = 0;
    // SAFETY: the call fills the value, for this process. It leaves 0 when it fails.
    unsafe { QueryProcessCycleTime(GetCurrentProcess(), &mut cycles) };
    cycles
}

/// How many cycles the calling thread was on a processor for until now.
fn cycles() -> u64 {
    use windows_sys::Win32::System::Threading::GetCurrentThread;
    use windows_sys::Win32::System::WindowsProgramming::QueryThreadCycleTime;
    let mut cycles = 0;
    // SAFETY: the call fills the value, for the calling thread. It leaves 0 when it fails.
    unsafe { QueryThreadCycleTime(GetCurrentThread(), &mut cycles) };
    cycles
}

impl<'a> Timed<'a> {
    pub fn new(to: &'a Compartment) -> Self {
        Self {
            to,
            took: RefCell::default(),
            slow: RefCell::default(),
            slow_views: RefCell::default(),
            longest: Cell::default(),
        }
    }

    /// The call that took longest so far, in words, and how long it did.
    pub fn longest(&self) -> (&'static str, Duration) {
        let (which, took) = self.longest.get();
        (NAMES[which], took)
    }

    fn count<T>(&self, which: usize, call: impl FnOnce() -> T) -> T {
        let on =
            (cfg!(feature = "settle-dump") && which >= VIEWS).then(|| (self.to.rests(), cycles()));
        let from = clock();
        let answer = call();
        let one = Count(1, since(from));
        self.took.borrow_mut()[which].join(one);
        if one.1 >= SLOW {
            self.slow.borrow_mut().join(one);
            if let Some((unmade, on)) = on {
                let mut views = self.slow_views.borrow_mut();
                views.cycles += cycles().saturating_sub(on);
                views.all.join(one);
                if unmade {
                    views.unmade += one.1;
                }
                if crate::priority::low() {
                    views.low += one.1;
                }
            }
        }
        if one.1 > self.longest.get().1 {
            self.longest.set((which, one.1));
        }
        answer
    }
}

impl Attach for Timed<'_> {
    type Error = <Compartment as Attach>::Error;

    unsafe fn attach(
        &self,
        guest: u64,
        memory: Memory,
        at: u64,
        len: u64,
        access: Access,
    ) -> Result<(), Self::Error> {
        // SAFETY: the caller's promise is passed on.
        self.count(0, || unsafe {
            Attach::attach(self.to, guest, memory, at, len, access)
        })
    }

    fn detach(&self, guest: u64, len: u64) -> Result<(), Self::Error> {
        self.count(1, || Attach::detach(self.to, guest, len))
    }

    fn settle(&self) -> Result<(), Self::Error> {
        self.count(2, || Attach::settle(self.to))
    }

    fn settle_after(&self, asked: &dyn Fn()) -> Result<(), Self::Error> {
        self.count(2, || Attach::settle_after(self.to, asked))
    }

    fn noted(&self, guest: u64, len: u64) {
        self.to.noted(guest, len);
    }

    fn taken(&self, guest: u64, len: u64) {
        self.to.taken(guest, len);
    }

    fn tidy(&self) {
        self.to.tidy();
    }

    fn has_room(&self, guest: u64, fill: bool) {
        self.to.has_room(guest, fill);
    }

    fn release(&self, memory: Memory) -> Result<(), Self::Error> {
        self.count(3, || Attach::release(self.to, memory))
    }

    fn empties(&self, memory: Memory) -> Result<(), Self::Error> {
        self.count(3, || Attach::empties(self.to, memory))
    }

    fn host<T>(&self, step: Step, work: impl FnOnce() -> T) -> T {
        let which = match step {
            Step::Give => 0,
            Step::Take => 1,
            Step::LetGo => 2,
            Step::Make => 3,
            Step::Drop => 4,
            Step::View => 5,
            Step::Unview => 6,
            Step::Same => SAME,
        };
        self.count(CALLS + which, work)
    }
}

/// The number of clock_gettime, which is counted for each clock: a program reads most clocks
/// without a call, so which ones still make one says who asks.
const CLOCK_GETTIME: u64 = if cfg!(target_arch = "aarch64") {
    113
} else {
    228
};

/// What a thread asked the kernel for.
#[derive(Clone, Copy)]
pub enum Asked {
    /// The call's number and its first argument.
    Call(u64, u64),
    Touch,
    Other,
}

impl Asked {
    pub fn of(request: &Request) -> Self {
        match request {
            Request::Syscall(call) | Request::Broke { call, .. } => {
                Asked::Call(call.number, call.arguments[0])
            }
            Request::Memory { .. } | Request::Refused { .. } => Asked::Touch,
            _ => Asked::Other,
        }
    }
}

/// Where guest threads' time went, one's or that of all the threads that ended: their own code, waiting for the kernel's answer to a system
/// call, to a touch of memory it had no page for, or to anything else, and applying the kernel's
/// changes to their address space.
pub struct Spent {
    started: Option<Instant>,
    /// The threads that ended, and how long they lived together.
    ended: Count,
    calls: Count,
    touches: Count,
    other: Count,
    applied: Duration,
    code: Duration,
    /// How many times its code ran until it stopped, and the longest of those.
    runs: u64,
    longest_run: Duration,
    /// For each call number: how many and their time, and the longest one.
    numbers: Vec<(u64, Count, Duration)>,
    /// For each clock read with a call: how often. A clock's number is an int, and a program's or
    /// a thread's own clock can have a negative one.
    clocks: Vec<(i32, u64)>,
}

impl Default for Spent {
    fn default() -> Self {
        Self::new()
    }
}

impl Spent {
    pub fn new() -> Self {
        Spent {
            started: clock(),
            ended: Count::default(),
            calls: Count::default(),
            touches: Count::default(),
            other: Count::default(),
            applied: Duration::ZERO,
            code: Duration::ZERO,
            runs: 0,
            longest_run: Duration::ZERO,
            numbers: Vec::new(),
            clocks: Vec::new(),
        }
    }

    pub fn waited(&mut self, asked: Asked, from: Option<Instant>) {
        if from.is_none() {
            return;
        }
        let count = match asked {
            Asked::Call(number, first) => {
                let took = since(from);
                self.called(number, Count(1, took), took);
                if number == CLOCK_GETTIME {
                    self.read(first as i32, 1);
                }
                &mut self.calls
            }
            Asked::Touch => &mut self.touches,
            Asked::Other => &mut self.other,
        };
        count.add(from);
    }

    fn called(&mut self, number: u64, all: Count, longest: Duration) {
        match self.numbers.iter_mut().find(|one| one.0 == number) {
            Some(one) => {
                one.1.join(all);
                one.2 = one.2.max(longest);
            }
            None => self.numbers.push((number, all, longest)),
        }
    }

    fn read(&mut self, clock: i32, times: u64) {
        match self.clocks.iter_mut().find(|one| one.0 == clock) {
            Some(one) => one.1 += times,
            None => self.clocks.push((clock, times)),
        }
    }

    /// Takes in what `one`, a thread that ends now, spent.
    pub fn join(&mut self, one: &Spent) {
        self.ended.add(one.started);
        self.calls.join(one.calls);
        self.touches.join(one.touches);
        self.other.join(one.other);
        self.applied += one.applied;
        self.code += one.code;
        self.runs += one.runs;
        self.longest_run = self.longest_run.max(one.longest_run);
        for (number, all, longest) in &one.numbers {
            self.called(*number, *all, *longest);
        }
        for (clock, times) in &one.clocks {
            self.read(*clock, *times);
        }
    }

    pub fn applied(&mut self, from: Option<Instant>) {
        self.applied += since(from);
    }

    pub fn ran(&mut self, from: Option<Instant>) {
        let ran = since(from);
        self.code += ran;
        self.runs += 1;
        self.longest_run = self.longest_run.max(ran);
    }

    /// One line, in one write: other processes write to the same console. `applying` is the
    /// process's, and `pieces` how many pieces of memory its compartment has.
    pub fn say(&mut self, applying: &Applying, pieces: usize) {
        // The calls that took longest in all, each as number x count = time (longest one).
        self.numbers.sort_by_key(|one| std::cmp::Reverse(one.1 .1));
        let longest = (self.numbers.iter().take(8))
            .map(|(number, all, one)| {
                format!(
                    "{number}x{}={}us(max {}us)",
                    all.0,
                    all.1.as_micros(),
                    one.as_micros()
                )
            })
            .collect::<Vec<_>>()
            .join(" ");
        self.clocks.sort_by_key(|one| std::cmp::Reverse(one.1));
        let clocks = (self.clocks.iter())
            .map(|(clock, times)| format!("{clock}x{times}"))
            .collect::<Vec<_>>()
            .join(" ");
        let line = format!(
            "guest process {}: its {} ended threads lived {} us together: {} calls ({} us waiting \
             for the kernel; by call number {longest}; clocks read [{clocks}]), {} touches ({} \
             us), {} other ({} us), {} us applying changes, {} us in their own code over {} runs \
             (longest {} us); {} pieces, {} changes in {} passes, waited for the lock {}, \
             attached {}, detached {}, settled {}, released {}; pieces mapped {}, unmapped {}, \
             let go of {}, own pages made {}, dropped {}, views made {}, gone {}; {} million \
             cycles on a processor in all\n",
            std::process::id(),
            self.ended.0,
            self.ended.1.as_micros(),
            self.calls.0,
            self.calls.1.as_micros(),
            self.touches.0,
            self.touches.1.as_micros(),
            self.other.0,
            self.other.1.as_micros(),
            self.applied.as_micros(),
            self.code.as_micros(),
            self.runs,
            self.longest_run.as_micros(),
            pieces,
            applying.changes,
            applying.passes,
            applying.waited,
            applying.attached,
            applying.detached,
            applying.settled,
            applying.released,
            applying.host[0],
            applying.host[1],
            applying.host[2],
            applying.host[3],
            applying.host[4],
            applying.host[5],
            applying.host[6],
            all_cycles() / 1_000_000,
        );
        // Nobody may listen any more; the process ends all the same.
        let _ = std::io::stderr().write_all(line.as_bytes());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nfr4_pages_given_beside_or_near_the_last_ones_are_told_from_others() {
        let (page, block) = (dsx_memory::PAGE, dsx_memory::VIEW);
        let (mut lately, mut counted) = (Lately::default(), Given::default());
        let of = |times, next, near| Given { times, next, near };
        let mut given = |at, pages| {
            lately.given(at, pages, &mut counted);
            counted
        };
        assert_eq!(given(16 * block, 2), of(1, 0, 0));
        // Right after them, right before them, and in their 64 KiB.
        assert_eq!(given(16 * block + 2 * page, 1), of(2, 1, 0));
        assert_eq!(given(16 * block - page, 1), of(3, 2, 0));
        assert_eq!(given(16 * block + 9 * page, 1), of(4, 2, 1));
        // Elsewhere, and in the first place again after that.
        assert_eq!(given(90 * block, 1), of(5, 2, 1));
        assert_eq!(given(16 * block + 3 * page, 1), of(6, 3, 1));
        // Eight others later the first is forgotten.
        for other in 0..8 {
            given((200 + 2 * other) * block, 1);
        }
        assert_eq!(given(90 * block + page, 1), of(15, 3, 1));
    }

    /// A thread that works is on a processor, and one that waits is not: the clock says the same of both.
    #[cfg(feature = "settle-dump")]
    #[test]
    fn x_nfr2_a_run_that_waits_is_told_from_one_that_works_by_its_cycles() {
        use dsx_syscall::channel::counts::Work;
        let spent = |works: bool| {
            let channel = Channel::create(Channel::SPIN).unwrap();
            cycled(&channel, On::Waiting);
            let began = Instant::now();
            while began.elapsed() < Duration::from_millis(30) {
                match works {
                    true => std::hint::spin_loop(),
                    false => std::thread::sleep(Duration::from_millis(30)),
                }
            }
            cycled(&channel, On::Running);
            assert_eq!(channel.work(Work::CyclesApplying), 0);
            channel.work(Work::CyclesRunning)
        };
        let (works, waits) = (spent(true), spent(false));
        assert!(works > 4 * waits, "{works} and {waits}");
    }

    #[test]
    fn nfr1_a_process_counts_the_calls_and_the_clocks_of_every_thread_that_ended() {
        let mut process = Spent::new();
        for clocks in [[1, 3], [1, -6]] {
            let mut thread = Spent::new();
            for clock in clocks {
                // As the register holds an int.
                let clock = u64::from(clock as u32);
                thread.waited(Asked::Call(CLOCK_GETTIME, clock), Some(Instant::now()));
            }
            thread.waited(Asked::Call(0, 1), Some(Instant::now()));
            process.join(&thread);
        }
        process.clocks.sort();
        assert_eq!(process.clocks, [(-6, 1), (1, 2), (3, 1)]);
        assert_eq!((process.ended.0, process.calls.0), (2, 6));
        let called = |number| {
            let of = process.numbers.iter().find(|one| one.0 == number);
            of.map(|one| one.1 .0)
        };
        assert_eq!((called(CLOCK_GETTIME), called(0)), (Some(4), Some(2)));
    }
}
