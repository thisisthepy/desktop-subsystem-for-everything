//! The clock, the timer and the waiting that the host gives the kernel.
//!
//! The kernel has no hardware timer. Each of its processors asks the host to raise an
//! interrupt once, some nanoseconds from now, and until then nothing ticks: a thread of the
//! host process sleeps until the first moment any processor asked for, or until one asks for
//! another. An interrupt is a bit in the processor's own word, which the kernel reads when the
//! processor takes interrupts. A processor with nothing to run waits here for a bit of its
//! word to be set, so an idle kernel costs the host no processor time.
//!
//! The kernel's clock is the host's monotonic clock as the host keeps it (`host::monotonic`):
//! where a guest process reads the host's clock itself, as on Linux, both read the same.
//!
//! A processor of the kernel is a thread of the host process. Which one a thread is, is the
//! thread's own ([`processor`]); the kernel's first processor is the thread that enters it.
//!
//! The timer goes off on time, not on the host's next clock tick: the guest's ticks, its time
//! slices, its sleeps and every timer of its apps are this one timer. How the timer's thread
//! sleeps until a time is the host's (`host::Alarm`), since a host's ordinary timed wait may
//! end only on its clock's tick.
//!
//! The timer's thread also sees a processor that a host process of the guest holds up. A processor
//! that runs anything asks for its next time as it takes its timer's interrupt. One that does not,
//! for [`LONG`], and waits for a process's word ([`crate::waits`]), is told of in a line, and after as
//! long again that process is ended: one process that says nothing would stop all of Android. No
//! clock ticks for this. While processors work, their own times wake the thread long before; when
//! they all go idle it wakes once more, finds that none of them waits, and sleeps for good.

use std::cell::Cell;
use std::io;
use std::ops::{Deref, Range};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crate::asks::{Ask, Asks};
use crate::lock_wait::Seats;
use crate::spaces::Ring;
use crate::waits::Wait;
use dsx_memory::{Pool, PAGE};

#[cfg_attr(windows, path = "time.mingw.rs")]
#[cfg_attr(unix, path = "time.posix.rs")]
mod host;

/// The timer the kernel asked for ran out.
const INTERRUPT_TIMER: u64 = 1;

/// How long a processor may leave a timer without following it up before it is told of, of the time
/// that the computer is awake. The kernel's own report of such a processor waits as long.
///
/// Two things follow. A process that answers each word only after nearly twice this keeps its
/// processor busy with little else and is never ended, as the processor goes on in between. And one
/// that the user suspended, or holds in a debugger, is ended when a processor waits for it, and only
/// then: all of Android stands still until it answers.
pub(crate) const LONG: Duration = Duration::from_secs(21);

thread_local! {
    /// The processor of the kernel this host thread is. 0 until it is told otherwise.
    static PROCESSOR: Cell<usize> = const { Cell::new(0) };
}

/// The processor of the kernel the calling host thread is.
pub(crate) fn processor() -> usize {
    PROCESSOR.with(Cell::get)
}

/// Makes the calling host thread the kernel's processor `processor`, before it enters.
pub(crate) fn set_processor(processor: usize) {
    PROCESSOR.with(|own| own.set(processor));
}

/// A timer that went off for a processor.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WentOff {
    /// The processor asked for a time since, or is known to wait for no process.
    Followed,
    /// It did not. The time is the host's awake one.
    At(Duration),
    /// It did not, and was told of then, as it waited for what the word says.
    Told(Duration, u64),
}

/// What the timer's thread does next.
#[derive(Debug, PartialEq)]
enum Next {
    /// It sleeps until then, or until it is rung.
    Sleep(Option<Instant>),
    /// It says that the processor waits for what the word says.
    Tell(usize, u64),
    /// It ends the process that the word says the processor waits for.
    End(usize, u64),
}

/// A processor's own word of whom it waits for, which it writes each time it runs a guest's code: on a
/// cache line that no other processor writes.
#[repr(align(64))]
struct Noted(AtomicU64);

struct Asked {
    /// When each processor's timer runs out, if it asked for one.
    due: Box<[Option<Instant>]>,
    /// When the timer's thread looks at `due` again by itself. `None` when it does not, until it is
    /// rung.
    looks: Option<Instant>,
    /// The next tick of each processor that computes in a compartment, which it asks for there
    /// ([`crate::asks`]): when it is, and what the processor's counter says then.
    expects: Box<[Option<(Instant, u64)>]>,
    /// Each processor's last timer that went off.
    went_off: Box<[WentOff]>,
    /// The kernel is gone and the timer's thread ends.
    over: bool,
    /// The processors the kernel started, and those of them that wait for an interrupt.
    works: usize,
    idle: usize,
    /// The processors that sleep until they are rung.
    sleeps: Box<[bool]>,
}

impl Asked {
    /// `processor` asks for `due`. Whether the timer's thread has to be rung for it.
    fn ask(&mut self, processor: usize, due: Option<Instant>) -> bool {
        self.due[processor] = due;
        self.expects[processor] = None;
        self.went_off[processor] = WentOff::Followed;
        due.is_some_and(|due| self.looks.is_none_or(|looks| due < looks))
    }
}

/// The processors' words of waiting interrupts, side by side in whole pages of the kernel's memory
/// that hold nothing else, so that the kernel's code reads its processor's own wherever its memory is.
pub(crate) struct Words {
    first: *const AtomicU64,
    processors: usize,
    /// The words are in it, and outlive nothing of it.
    _memory: Arc<Pool>,
}

// SAFETY: the words are atomic, and the memory they are in is kept with them.
unsafe impl Send for Words {}
// SAFETY: as above.
unsafe impl Sync for Words {}

impl Words {
    /// The words of `processors` processors, with nothing waiting, in the first pages of `free` that
    /// share none of the host's with what is before them: `free` is memory of the kernel's that
    /// nothing has used, and that the kernel leaves to the words.
    pub(crate) fn first_in(
        memory: &Arc<Pool>,
        free: Range<u64>,
        processors: usize,
    ) -> io::Result<Words> {
        // Where the host never lets memory be written and run, the code before them has whole pages
        // of the host's.
        let at = (free.start).next_multiple_of(memory.code_grain().unwrap_or(PAGE));
        let len = (size_of::<AtomicU64>() * processors) as u64;
        if at + len > free.end {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "the kernel's memory has no room for its processors' words",
            ));
        }
        memory.commit(at, len)?;
        Ok(Words {
            first: memory.address(at).cast(),
            processors,
            _memory: Arc::clone(memory),
        })
    }

    /// The byte of `memory`, which they are in, behind the pages that hold them.
    pub(crate) fn end(&self, memory: &Pool) -> u64 {
        let end = self.as_ptr_range().end as u64 - memory.address(0) as u64;
        end.next_multiple_of(PAGE)
    }
}

impl Deref for Words {
    type Target = [AtomicU64];

    fn deref(&self) -> &[AtomicU64] {
        // SAFETY: that many words are committed there, at a multiple of a page, for as long as
        // `_memory` is; zeros are words, and all that is written there is written atomically.
        unsafe { std::slice::from_raw_parts(self.first, self.processors) }
    }
}

pub(crate) struct Shared {
    /// The interrupts that wait for each processor, one word each, side by side for the
    /// kernel to find its own by number. Set under `asked`, so that a waiting processor
    /// never misses one; taken by the kernel without it.
    pending: Words,
    asked: Mutex<Asked>,
    /// Where the kernel's code in a compartment asks for a time.
    asks: Option<Asks>,
    /// What the timer's thread sleeps on: rung when a processor asked for a time before the one it
    /// sleeps until, or the kernel is gone.
    changed: host::Alarm,
    /// Rung when an interrupt waits for the processor of the same number, as that sleeps.
    rings: Box<[host::Ring]>,
    /// What programs' threads sleep on that carry processors: which one for which processor is in its word
    /// ([`Asks::near_of`]). None where no thread does.
    nears: Box<[host::Ring]>,
    /// Those that no processor has.
    spare: Mutex<Spare>,
    /// The guest's processes ring them too ([`Shared::rung_inside`]).
    inside: AtomicBool,
    noted: Box<[Noted]>,
    /// Where processors sleep for each other's locks.
    locks: Seats,
}

/// How many of [`Shared::nears`] there are for each processor. A thread whose processor its own thread went on
/// with stops to wait for its ring as soon as it runs. One whose process is held up may wait for it longer, and
/// that ring is nobody's until then.
const NEARS: usize = 2;

/// Rings of [`Shared::nears`], by their number there.
#[derive(Default)]
struct Spare {
    free: Vec<usize>,
    /// Those that a thread may still wait for that carries no processor any more, and whether it does.
    left: Vec<(usize, Waits)>,
}

/// Whether a thread waits for a ring still.
pub type Waits = Box<dyn Fn() -> bool + Send>;

impl Spare {
    fn take(&mut self) -> Option<usize> {
        let free = &mut self.free;
        self.left.retain(|(near, waits)| {
            let waits = waits();
            if !waits {
                free.push(*near);
            }
            waits
        });
        self.free.pop()
    }
}

impl Shared {
    #[cfg(test)]
    fn new(pending: Words, asks: Option<Asks>) -> io::Result<Shared> {
        Self::carried(pending, asks, false)
    }

    /// With `carries` the threads of programs may carry processors ([`Time::carried`]).
    fn carried(pending: Words, asks: Option<Asks>, carries: bool) -> io::Result<Shared> {
        let processors = pending.len();
        let carries = carries && asks.is_some();
        for (processor, asks) in (0..processors).zip(asks.iter().cycle()).filter(|_| carries) {
            asks.near_is(processor, (processors + processor) as u64);
        }
        Ok(Shared {
            asks,
            asked: Mutex::new(Asked {
                due: vec![None; processors].into(),
                expects: vec![None; processors].into(),
                looks: None,
                went_off: vec![WentOff::Followed; processors].into(),
                over: false,
                works: 1,
                idle: 0,
                sleeps: vec![false; processors].into(),
            }),
            changed: host::Alarm::new()?,
            rings: (pending.iter())
                .map(host::Ring::new)
                .collect::<io::Result<_>>()?,
            nears: (pending.iter().cycle())
                .take(if carries { NEARS * processors } else { 0 })
                .map(host::Ring::new)
                .collect::<io::Result<_>>()?,
            spare: Mutex::new(Spare {
                free: (processors..NEARS * processors).collect(),
                left: Vec::new(),
            }),
            inside: AtomicBool::new(false),
            noted: (0..processors).map(|_| Noted(AtomicU64::new(0))).collect(),
            locks: Seats::new(processors, host::awake, crate::start::end_holder),
            pending,
        })
    }

    fn asked(&self) -> MutexGuard<'_, Asked> {
        self.asked.lock().unwrap_or_else(|held| held.into_inner())
    }

    /// The processors' words of waiting interrupts, from the first processor's, for the
    /// kernel to read and clear.
    pub(crate) fn pending(&self) -> *const AtomicU64 {
        self.pending.as_ptr()
    }

    /// The word of waiting interrupts of the calling thread's processor.
    pub(crate) fn waiting(&self) -> &AtomicU64 {
        &self.pending[processor()]
    }

    /// The word in which `processor` notes whom it waits for ([`crate::waits::noting_in`]).
    pub(crate) fn noted(&self, processor: usize) -> &AtomicU64 {
        &self.noted[processor].0
    }

    /// Where the kernel's processors sleep for each other's locks.
    pub(crate) fn locks(&self) -> &Seats {
        &self.locks
    }

    /// How many processors the kernel may have.
    pub(crate) fn processors(&self) -> usize {
        self.pending.len()
    }

    /// Sets `interrupts` in the word of `processor` and brings the processor to them: out of
    /// its idle wait, or out of the code of a guest thread it runs. Nothing for a processor
    /// the kernel does not have.
    pub(crate) fn raise(&self, processor: usize, interrupts: u64) {
        let Some(pending) = self.pending.get(processor) else {
            return;
        };
        let carried = {
            let asked = self.asked();
            pending.fetch_or(interrupts, Ordering::SeqCst);
            self.ring(&asked, processor)
        };
        self.locks.interrupted(processor);
        // Nobody runs any code for one that a thread carries, and the thread is not to be disturbed: the
        // processor's own has what it carried, or it looks for the interrupt itself before it runs on.
        if !carried {
            crate::start::interrupted(processor);
        }
    }

    /// Whether a program's thread sleeps in the place of `processor`. The kernel's code writes that before it
    /// looks for interrupts a last time, and this is asked behind the interrupt: one of the two sees the other.
    fn is_carried(&self, processor: usize) -> bool {
        !self.nears.is_empty()
            && (self.asks.as_ref()).is_some_and(|asks| asks.is_carried(processor))
    }

    /// Wakes `processor` if it sleeps, or its own thread if another one sleeps for it, and says whether that is
    /// so. Its interrupt is in its word already.
    fn ring(&self, asked: &Asked, processor: usize) -> bool {
        let carried = self.is_carried(processor);
        if carried || asked.sleeps[processor] {
            self.rings[processor].ring();
        }
        carried
    }

    /// The host's numbers of what each processor sleeps on, for a guest process to ring when the
    /// kernel's code in its compartment has an interrupt for one that sleeps. They are good for as long
    /// as this is. None where that code has no words of this ([`Asks`]), or the host has no such numbers.
    ///
    /// Where programs' threads carry processors there are those on which they sleep behind them, and the last is
    /// what the timer's thread sleeps on: that code asked for a time before the one it sleeps until.
    pub(crate) fn rings(&self) -> Option<Vec<usize>> {
        self.asks.as_ref()?;
        let rings = self.rings.iter().chain(&self.nears);
        let mut numbers: Vec<_> = rings.map(host::Ring::number).collect::<Option<_>>()?;
        if !self.nears.is_empty() {
            numbers.push(self.changed.number()?);
        }
        Some(numbers)
    }

    /// [`Shared::rings`], and which of them programs' threads sleep on.
    pub(crate) fn rings_given(&self) -> Option<Vec<Ring>> {
        let first = self.rings.len();
        let slept_on = first..first + self.nears.len();
        let given = |(at, number)| Ring {
            number,
            is_slept_on: slept_on.contains(&at),
        };
        Some(self.rings()?.into_iter().enumerate().map(given).collect())
    }

    /// Whether programs' threads carry processors: the guest's processes have what they sleep on.
    pub(crate) fn carries(&self) -> bool {
        !self.nears.is_empty() && self.inside.load(Ordering::Acquire)
    }

    /// Where in [`Shared::rings`] what the timer's thread sleeps on is. 0 where no thread carries a processor.
    pub(crate) fn ring_of_timer(&self) -> u64 {
        match self.carries() {
            true => (self.rings.len() + self.nears.len()) as u64,
            false => 0,
        }
    }

    /// The host's number of what `processor` sleeps on, for its own thread while it waits for a program's, which
    /// may carry it. `None` where none does.
    pub(crate) fn ring_of(&self, processor: usize) -> Option<usize> {
        let ring = self.rings.get(processor).filter(|_| self.carries())?;
        self.has_near(processor);
        ring.number()
    }

    /// `processor`'s own thread went on with what a program's thread had left in its place. That one may wait for
    /// its ring until `waits` says no, and would take one that is for the next: that has another ring to wait for.
    /// Where all are waited for, no thread sleeps in the place of `processor` for now.
    ///
    /// The processor's own thread calls it, before any code runs as `processor`.
    pub(crate) fn leaves_near(&self, processor: usize, waits: Waits) {
        let Some(asks) = &self.asks else { return };
        let had = asks.near_of(processor) as usize;
        let mut spare = self.spare.lock().unwrap_or_else(|held| held.into_inner());
        if let Some(near) = had.checked_sub(self.processors()) {
            spare.left.push((near, waits));
        }
        let next = spare.take().map_or(0, |near| self.processors() + near);
        asks.near_is(processor, next as u64);
    }

    /// `processor` has a ring for whoever comes to sleep in its place, if there is one by now.
    fn has_near(&self, processor: usize) {
        if let Some(asks) = self.asks.as_ref().filter(|it| it.near_of(processor) == 0) {
            let mut spare = self.spare.lock().unwrap_or_else(|held| held.into_inner());
            if let Some(near) = spare.take() {
                asks.near_is(processor, (self.processors() + near) as u64);
            }
        }
    }

    /// The guest's processes have [`Shared::rings`]: from here on each processor says in its word when it
    /// sleeps.
    pub(crate) fn rung_inside(&self) {
        self.inside.store(true, Ordering::Release);
    }

    /// Wakes each processor that sleeps with an interrupt in its word. The kernel's code in a compartment
    /// writes that word before the process rings, and the process may have ended in between.
    pub(crate) fn missed(&self) {
        self.wake_missed(&self.asked());
    }

    fn wake_missed(&self, asked: &Asked) {
        for (processor, pending) in self.pending.iter().enumerate() {
            if pending.load(Ordering::Acquire) != 0 {
                self.ring(asked, processor);
            }
        }
    }

    /// The host's monotonic clock, in nanoseconds: never going back, and on a host where guest
    /// processes read the host's clock themselves, what they read.
    pub(crate) fn clock(&self) -> u64 {
        host::monotonic()
    }

    /// Asks for the calling thread's processor's timer interrupt `nanoseconds` from now, in
    /// place of what it asked before. 0 asks for none.
    ///
    /// The timer's thread is rung only when it would look too late. Processors ask for another time
    /// with nearly every task they switch to, and most of those times lie after the one it sleeps
    /// until. Nor is it rung for a time that is taken back: it looks once at that time, finds what
    /// is asked for by then, and sleeps on.
    pub(crate) fn timer(&self, nanoseconds: u64) {
        let due = (nanoseconds != 0).then(|| Instant::now() + Duration::from_nanos(nanoseconds));
        let mut asked = self.asked();
        if let Some(asks) = &self.asks {
            asks.forget(processor());
        }
        if asked.ask(processor(), due) {
            drop(asked);
            self.changed.ring();
        }
    }

    /// The computer slept, and the processors' counters may stand elsewhere: the timer's thread looks
    /// anew at what was asked for by them.
    pub(crate) fn slept(&self) {
        if self.asks.is_some() {
            self.changed.ring();
        }
    }

    /// What the kernel's processors asked for in their words, if they have any, from the first word.
    pub(crate) fn asks(&self) -> *const AtomicU64 {
        self.asks
            .as_ref()
            .map_or(std::ptr::null(), |asks| asks.words())
    }

    /// Takes over what the processors asked for in their words since the last look.
    fn take_asks(&self, asked: &mut Asked, now: Instant) {
        let Some(asks) = &self.asks else { return };
        asks.take(|processor, ask| {
            let due = match ask {
                Ask::Nothing => None,
                Ask::After(Duration::ZERO) => Some(now),
                // The counter was read before this, so that nothing goes off too early.
                Ask::After(time) => Some(Instant::now() + time),
            };
            // This is the timer's thread, which looks right after.
            let _ = asked.ask(processor, due);
        });
    }

    /// The kernel starts one more processor, or could not after all. The first works from the start.
    pub(crate) fn works(&self, more: bool) {
        let mut asked = self.asked();
        match more {
            true => asked.works += 1,
            false => asked.works -= 1,
        }
    }

    /// Returns when an interrupt waits for the calling thread's processor. `rests` is called first when
    /// no other processor has anything to do either, not even an interrupt it has not taken yet.
    pub(crate) fn idle(&self, rests: impl FnOnce()) {
        let processor = processor();
        let mut asked = self.asked();
        if self.pending[processor].load(Ordering::Acquire) != 0 {
            return;
        }
        asked.idle += 1;
        let none = || (self.pending.iter()).all(|it| it.load(Ordering::Acquire) == 0);
        // One that a program's thread carries has nothing to do either.
        let carried = (0..self.processors()).filter(|&it| self.is_carried(it));
        if asked.idle + carried.count() == asked.works && none() {
            drop(asked);
            rests();
            asked = self.asked();
        }
        // The kernel's code in a compartment writes the interrupt and then reads whether this sleeps, and
        // this is said before the interrupt is looked for: one of the two sees the other.
        let says = (self.asks.as_ref()).filter(|_| self.inside.load(Ordering::Acquire));
        asked.sleeps[processor] = true;
        if let Some(asks) = says {
            asks.sleeper(processor, true);
        }
        while self.pending[processor].load(Ordering::SeqCst) == 0 {
            asked = self.rings[processor].wait(asked, &self.asked);
        }
        if let Some(asks) = says {
            asks.sleeper(processor, false);
        }
        asked.sleeps[processor] = false;
        asked.idle -= 1;
    }

    /// The next tick of `processor`, whose time came, if it runs a program's code and so asks for that tick
    /// in the program's compartment.
    fn next_tick(&self, processor: usize, now: Instant) -> Option<(Instant, u64)> {
        let waits = crate::waits::told(self.noted(processor).load(Ordering::Relaxed));
        if !matches!(waits, Some((_, Wait::Code))) || self.is_carried(processor) {
            return None;
        }
        let (tick, left) = self.asks.as_ref()?.next_tick(processor)?;
        // The counter was read before this, so that the thread is not up too early.
        Some((now.max(Instant::now()) + left, tick))
    }

    /// Raises the timer's interrupt for each processor whose time came, and says what is next. `now` is
    /// what the processors' times are in, and `awake` how long the computer was awake, as the host
    /// counts it: a sleep of the computer holds no process up.
    fn look(&self, asked: &mut Asked, now: Instant, awake: Duration) -> Next {
        for processor in 0..asked.due.len() {
            if asked.expects[processor].is_some_and(|(tick, _)| tick <= now) {
                asked.expects[processor] = None;
            }
            if asked.due[processor].is_none_or(|due| now < due) {
                continue;
            }
            asked.due[processor] = None;
            asked.expects[processor] = self.next_tick(processor, now);
            asked.went_off[processor] = WentOff::At(awake);
            self.pending[processor].fetch_or(INTERRUPT_TIMER, Ordering::AcqRel);
            let carried = self.ring(asked, processor);
            self.locks.interrupted(processor);
            // The processor may be waiting for a thread of a guest process whose code runs.
            if !carried {
                crate::start::interrupted(processor);
            }
        }
        // A process that is held up may take long to ring. Whoever is up here sees to it.
        self.wake_missed(asked);
        let ticks = asked.expects.iter().flatten().map(|&(tick, _)| tick);
        let mut until = asked.due.iter().flatten().copied().chain(ticks).min();
        for processor in 0..asked.due.len() {
            // One that a program's thread carries waits for no process: whatever is rung for it, its own thread
            // goes on with it.
            let waits = match self.is_carried(processor) {
                true => 0,
                false => self.noted(processor).load(Ordering::Relaxed),
            };
            let (since, told) = match asked.went_off[processor] {
                // An idle processor that has no timer left waits while it takes another interrupt.
                WentOff::Followed if waits != 0 && asked.due[processor].is_none() => (awake, None),
                WentOff::Followed => continue,
                WentOff::At(since) => (since, None),
                WentOff::Told(since, told) => (since, Some(told)),
            };
            let left = LONG.saturating_sub(awake.saturating_sub(since));
            let took = self.pending[processor].load(Ordering::Acquire) & INTERRUPT_TIMER == 0;
            asked.went_off[processor] = if waits == 0 && (took || left.is_zero()) {
                WentOff::Followed
            } else if !left.is_zero() {
                let looks = now + left;
                until = Some(until.map_or(looks, |until| until.min(looks)));
                told.map_or(WentOff::At(since), |told| WentOff::Told(since, told))
            } else if told == Some(waits) {
                asked.went_off[processor] = WentOff::At(awake);
                return Next::End(processor, waits);
            } else {
                asked.went_off[processor] = WentOff::Told(awake, waits);
                return Next::Tell(processor, waits);
            };
        }
        Next::Sleep(until)
    }

    /// The timer's thread: sleeps until the first time a processor asked for, raises that
    /// processor's interrupt, and sleeps until the next.
    fn keep_time(&self) {
        let mut asked = self.asked();
        while !asked.over {
            let now = Instant::now();
            self.take_asks(&mut asked, now);
            match self.look(&mut asked, now, host::awake()) {
                // Said under the lock that every ask is made under: one made before was seen above,
                // and one made after, while this thread is on its way to sleep, rings, which the
                // alarm keeps for the sleep.
                Next::Sleep(until) => {
                    let sleeps = until.map(|until| until.saturating_duration_since(now));
                    let tick = asked.expects.iter().flatten().map(|&(_, tick)| tick).min();
                    if (self.asks.as_ref()).is_some_and(|asks| !asks.sleeps(sleeps, tick)) {
                        continue;
                    }
                    asked.looks = until;
                    asked = self.changed.wait(asked, &self.asked, until);
                }
                // Not under the lock, which every interrupt of the kernel's is raised under.
                Next::Tell(processor, waits) => {
                    drop(asked);
                    let interrupts = self.pending[processor].load(Ordering::Acquire);
                    crate::start::stands_still(processor, waits, interrupts, LONG);
                    self.locks.interrupted(processor);
                    asked = self.asked();
                }
                Next::End(_, waits) => {
                    drop(asked);
                    crate::start::end_silent(waits, 2 * LONG);
                    asked = self.asked();
                }
            }
        }
    }
}

/// The kernel's time, for as long as the kernel runs.
pub(crate) struct Time {
    shared: Arc<Shared>,
    keeper: Option<JoinHandle<()>>,
}

impl Time {
    /// The time of a kernel whose processors have these words.
    ///
    /// With `asks` they ask for a time there as well.
    #[cfg(test)]
    pub(crate) fn new(pending: Words, asks: Option<Asks>) -> io::Result<Time> {
        Self::carried(pending, asks, false)
    }

    /// The time of a kernel whose processors have these words, and with `asks` ask for a time there as well.
    /// With `carries` the threads of programs may carry processors that have nothing to do: one that sleeps in
    /// its compartment sleeps in its processor's place then.
    pub(crate) fn carried(pending: Words, asks: Option<Asks>, carries: bool) -> io::Result<Time> {
        let shared = Arc::new(Shared::carried(pending, asks, carries)?);
        let keeper = std::thread::Builder::new()
            .name("kernel timer".into())
            .spawn({
                let shared = Arc::clone(&shared);
                move || shared.keep_time()
            })?;
        Ok(Time {
            shared,
            keeper: Some(keeper),
        })
    }

    pub(crate) fn shared(&self) -> &Shared {
        &self.shared
    }

    /// The same time, for a thread that may outlive this value's borrow.
    pub(crate) fn share(&self) -> Arc<Shared> {
        Arc::clone(&self.shared)
    }
}

impl Drop for Time {
    fn drop(&mut self) {
        self.shared.asked().over = true;
        self.shared.changed.ring();
        if let Some(keeper) = self.keeper.take() {
            let _ = keeper.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The words of that many processors, in memory of their own.
    fn words(processors: usize) -> Words {
        let memory = Arc::new(Pool::create(dsx_memory::VIEW).unwrap());
        Words::first_in(&memory, 0..memory.len(), processors).unwrap()
    }

    #[test]
    fn x_fr33_the_words_of_waiting_interrupts_are_in_the_kernels_memory() {
        let memory = Arc::new(Pool::create(4 * dsx_memory::VIEW).unwrap());
        let free = dsx_memory::VIEW - 8..2 * dsx_memory::VIEW;
        let shared = Shared::new(Words::first_in(&memory, free, 3).unwrap(), None).unwrap();
        assert_eq!(shared.processors(), 3);
        // They begin with the first whole page, where nothing else is.
        assert_eq!(
            shared.pending().cast(),
            memory.address(dsx_memory::VIEW).cast_const()
        );
        shared.raise(1, 6);
        shared.raise(3, 1);
        let mut read = [0; 32];
        memory.read(dsx_memory::VIEW, &mut read).unwrap();
        assert_eq!(read[8..16], 6u64.to_le_bytes());
        assert!(read[..8].iter().chain(&read[16..]).all(|&byte| byte == 0));
        // The memory is there for as long as the words are.
        drop(memory);
        shared.raise(1, 1);
        assert_eq!(shared.pending[1].load(Ordering::Acquire), 7);

        // One page less than the words take is no room.
        let memory = Arc::new(Pool::create(dsx_memory::VIEW).unwrap());
        assert!(Words::first_in(&memory, memory.len() - 8..memory.len(), 2).is_err());
    }

    #[test]
    fn nfr4_the_timers_thread_is_rung_only_for_a_time_before_the_one_it_looks_at() {
        let now = Instant::now();
        let at = |millis| Some(now + Duration::from_millis(millis));
        let mut asked = Asked {
            due: vec![None; 2].into(),
            expects: vec![None; 2].into(),
            looks: None,
            went_off: vec![WentOff::Followed; 2].into(),
            over: false,
            works: 2,
            idle: 0,
            sleeps: vec![false; 2].into(),
        };
        // It sleeps for good: any time is news, and none is not.
        assert!(!asked.ask(0, None));
        assert!(asked.ask(0, at(10)));
        asked.looks = at(10);
        assert!(!asked.ask(1, at(20)));
        assert!(!asked.ask(1, at(10)));
        assert!(asked.ask(1, at(5)));
        // One that is taken back, or put off, is found when it looks.
        assert!(!asked.ask(0, None));
        assert!(!asked.ask(0, at(30)));
        assert_eq!(asked.due[..], [at(30), at(5)]);
    }

    #[test]
    fn x_nfr2_a_time_asked_for_by_a_word_goes_off_and_the_last_ask_counts() {
        let counter = crate::asks::tests::counter();
        let asks = Asks::new(words(16), Some(counter));
        let time = Time::new(words(2), Some(asks)).unwrap();
        let shared = time.shared();
        // SAFETY: the words live as long as `time`: how far the thread sleeps, and the second
        // processor's own.
        let (looks, word) =
            unsafe { (&*shared.asks(), &*shared.asks().add(crate::asks::FIRST + 1)) };
        set_processor(1);
        for round in 0..200u64 {
            // The thread sleeps for long, or for good, and the kernel asks as its code does.
            if round % 2 == 0 {
                shared.timer(40_000_000_000);
            }
            let began = Instant::now();
            let soon = 50_000 + round * 1_000;
            let due = (counter.now)() + soon;
            word.store(due, Ordering::SeqCst);
            if due < looks.load(Ordering::SeqCst) {
                shared.timer(soon);
            }
            interrupted(&time);
            assert!(began.elapsed() >= Duration::from_nanos(soon));
            assert!(
                began.elapsed() < Duration::from_secs(20),
                "it never went off"
            );
        }
        // The last word counts: a later one, and none.
        shared.timer(5_000_000);
        word.store((counter.now)() + 30_000_000, Ordering::SeqCst);
        let began = Instant::now();
        interrupted(&time);
        assert!(began.elapsed() >= Duration::from_millis(25));
        shared.timer(5_000_000);
        word.store(crate::asks::NONE, Ordering::SeqCst);
        std::thread::sleep(Duration::from_millis(50));
        assert_eq!(shared.waiting().load(Ordering::Acquire), 0);
        set_processor(0);
    }

    /// What the timer's thread looks at, without the thread: the test looks, by a clock that it moves.
    struct Moved {
        shared: Shared,
        now: Instant,
        awake: Duration,
    }

    impl Moved {
        fn new() -> Self {
            Self {
                shared: Shared::new(words(3), None).unwrap(),
                now: Instant::now(),
                awake: Duration::from_secs(1000),
            }
        }

        /// `processor` asks for a time that far from now.
        fn ask(&self, processor: usize, after: Duration) {
            let _ = (self.shared.asked()).ask(processor, Some(self.now + after));
        }

        /// It takes its interrupts.
        fn takes(&self, processor: usize) {
            self.shared.pending[processor].store(0, Ordering::Release);
        }

        fn waits(&self, processor: usize, word: u64) {
            self.shared.noted(processor).store(word, Ordering::Relaxed);
        }

        fn passes(&mut self, time: Duration) {
            self.now += time;
            self.awake += time;
        }

        /// What the thread does next, and how long it sleeps if it does.
        fn looks(&self) -> Result<Option<Duration>, Next> {
            let shared = &self.shared;
            match shared.look(&mut shared.asked(), self.now, self.awake) {
                Next::Sleep(until) => Ok(until.map(|until| until - self.now)),
                next => Err(next),
            }
        }
    }

    const TICK: Duration = Duration::from_millis(4);
    const ONE: u64 = 7 << 8 | crate::waits::Wait::Changes as u64;
    const OTHER: u64 = 8 << 8 | crate::waits::Wait::Code as u64;

    #[test]
    fn nfr5_a_process_that_holds_a_processor_up_is_told_of_and_then_ended() {
        let mut it = Moved::new();
        it.ask(1, TICK);
        it.passes(TICK);
        it.waits(1, ONE);
        assert_eq!(it.looks(), Ok(Some(LONG)));
        // The others go on, and wake the thread as they did.
        it.ask(0, TICK);
        assert_eq!(it.looks(), Ok(Some(TICK)));
        it.passes(LONG - TICK);
        it.ask(0, 2 * LONG);
        assert_eq!(it.looks(), Ok(Some(TICK)));
        it.passes(TICK);
        assert_eq!(it.looks(), Err(Next::Tell(1, ONE)));
        assert_eq!(it.looks(), Ok(Some(LONG)));
        it.passes(LONG);
        assert_eq!(it.looks(), Err(Next::End(1, ONE)));
    }

    #[test]
    fn nfr5_a_processor_that_goes_on_has_nobody_ended() {
        let mut it = Moved::new();
        it.ask(1, TICK);
        it.passes(TICK);
        it.waits(1, ONE);
        assert_eq!(it.looks(), Ok(Some(LONG)));
        it.passes(LONG);
        assert_eq!(it.looks(), Err(Next::Tell(1, ONE)));
        // It has its answer after all, asks for its next time, and waits for the same again.
        it.ask(1, TICK);
        assert_eq!(it.looks(), Ok(Some(TICK)));
        it.passes(TICK);
        assert_eq!(it.looks(), Ok(Some(LONG)));
        it.passes(LONG);
        assert_eq!(it.looks(), Err(Next::Tell(1, ONE)));
        // Another process, which it waits for only now, has as long.
        it.waits(1, OTHER);
        it.passes(LONG);
        assert_eq!(it.looks(), Err(Next::Tell(1, OTHER)));
        it.waits(1, 0);
        it.passes(LONG);
        assert_eq!(it.looks(), Ok(None));
    }

    #[test]
    fn nfr5_a_sleep_of_the_computer_holds_nobody_up() {
        let mut it = Moved::new();
        it.ask(1, TICK);
        it.passes(TICK);
        it.waits(1, ONE);
        assert_eq!(it.looks(), Ok(Some(LONG)));
        it.passes(Duration::from_secs(1));
        it.now += Duration::from_secs(10 * 3600);
        assert_eq!(it.looks(), Ok(Some(LONG - Duration::from_secs(1))));
    }

    #[test]
    fn nfr4_the_timers_thread_wakes_once_when_all_go_idle_and_never_while_they_work() {
        let mut it = Moved::new();
        for _ in 0..20_000 {
            for processor in 0..3 {
                it.ask(processor, TICK);
            }
            // It never sleeps for anything but the times they asked for.
            assert_eq!(it.looks(), Ok(Some(TICK)));
            it.passes(TICK);
            assert_eq!(it.looks(), Ok(Some(LONG)));
            (0..3).for_each(|processor| it.takes(processor));
        }
        // Their last times, one after the other, that nobody follows up.
        for processor in 0..3 {
            it.ask(processor, (processor as u32 + 1) * Duration::from_secs(5));
        }
        let mut wakes = 0;
        let mut sleeps = it.looks().unwrap();
        while let Some(sleep) = sleeps {
            it.passes(sleep);
            wakes += 1;
            assert!(wakes < 10, "it goes on waking");
            sleeps = it.looks().unwrap();
            // Each takes its interrupt soon after it was raised.
            (0..3).for_each(|processor| it.takes(processor));
        }
        assert_eq!(wakes, 3 + 1, "the three times, and once for all of them");
    }

    /// A processor that computes in a compartment asks for each tick by a word there. The thread wakes once
    /// for each, when it is due, and once more when the processor stopped.
    #[test]
    fn x_nfr2_the_timers_thread_wakes_once_for_each_tick_of_a_processor_in_a_program() {
        use crate::asks::{FIRST, TICK as COUNTS};
        thread_local! {
            static COUNT: Cell<u64> = const { Cell::new(1_000_000) };
        }
        let counter = crate::spaces::Counter {
            now: || COUNT.get(),
            ..crate::asks::tests::counter()
        };
        let tick = TICK.as_nanos() as u64;
        let mut it = Moved {
            shared: Shared::new(
                words(3),
                Some(Asks::new(words(Asks::count(3)), Some(counter))),
            )
            .unwrap(),
            // Behind every reading of the host's clock that this test makes.
            now: Instant::now() + Duration::from_secs(3600),
            ..Moved::new()
        };
        let passes = |it: &mut Moved, time: Duration| {
            it.passes(time);
            COUNT.set(COUNT.get() + time.as_nanos() as u64);
        };
        // The kernel asks for a time by the word, and says when the tick after it is.
        let word = |it: &Moved, at: usize, value: u64| {
            (it.shared.asks.as_ref().unwrap().word(at)).store(value, Ordering::SeqCst);
        };
        let looks = |it: &Moved| {
            it.shared.asks.as_ref().unwrap().take(|processor, ask| {
                if let Ask::After(after) = ask {
                    it.ask(processor, after);
                }
            });
            it.looks()
        };
        word(&it, COUNTS, tick);
        it.waits(1, OTHER);
        let first = COUNT.get();
        for round in 1..=100 {
            word(&it, FIRST + 3 + 1, first + (round + 1) * tick);
            word(&it, FIRST + 1, first + round * tick);
            passes(&mut it, TICK);
            assert_eq!(looks(&it), Ok(Some(TICK)), "one look for a tick");
            let sleeps = it.shared.asked().expects[1].map(|(_, tick)| tick);
            assert_eq!(sleeps, Some(first + (round + 1) * tick));
            it.takes(1);
        }
        // The thread is late by one tick and a half: the next one it sees is the third.
        word(&it, FIRST + 3 + 1, first + 102 * tick);
        word(&it, FIRST + 1, first + 101 * tick);
        passes(&mut it, TICK * 2 + TICK / 2);
        assert_eq!(looks(&it), Ok(Some(TICK / 2)));
        it.takes(1);
        // The processor stopped, and asks for nothing.
        passes(&mut it, TICK / 2);
        assert_eq!(looks(&it), Ok(Some(LONG - TICK / 2)));
        // One that waits for something else, or for nobody, asks in no compartment.
        for waits in [ONE, 0] {
            it.waits(1, waits);
            word(&it, FIRST + 3 + 1, COUNT.get() + 2 * tick);
            word(&it, FIRST + 1, COUNT.get() + tick);
            passes(&mut it, TICK);
            assert_eq!(looks(&it), Ok(Some(LONG)));
            it.takes(1);
        }
    }

    #[test]
    fn nfr5_an_idle_processor_that_waits_in_an_interrupt_is_seen_when_anybody_works() {
        let mut it = Moved::new();
        assert_eq!(it.looks(), Ok(None));
        it.waits(2, ONE);
        it.ask(0, TICK);
        it.passes(TICK);
        assert_eq!(it.looks(), Ok(Some(LONG)));
        it.passes(LONG);
        assert_eq!(it.looks(), Err(Next::Tell(2, ONE)));
    }

    /// Waits until the calling thread's processor has its interrupt, and takes it.
    fn interrupted(time: &Time) {
        time.shared().idle(|| {});
        assert_eq!(
            time.shared().waiting().swap(0, Ordering::AcqRel),
            INTERRUPT_TIMER
        );
    }

    /// A processor that waits with nobody else at work says so, once, and not while another works or
    /// has an interrupt to take.
    #[test]
    fn x_fr23_the_last_processor_that_runs_out_of_work_says_that_the_guest_rests() {
        let time = Time::new(words(2), None).unwrap();
        let shared = time.shared();
        let waits = |processor: usize| {
            set_processor(processor);
            let mut said = false;
            shared.idle(|| {
                said = true;
                shared.raise(processor, 1);
            });
            shared.waiting().store(0, Ordering::Release);
            said
        };
        assert!(waits(0), "the kernel started no other processor");
        shared.works(true);
        // The second one works: only its interrupt ends the first one's wait.
        std::thread::scope(|scope| {
            let first = scope.spawn(|| {
                set_processor(0);
                let mut said = false;
                shared.idle(|| said = true);
                said
            });
            while shared.asked().idle == 0 {
                std::thread::yield_now();
            }
            // One that has an interrupt to take works too, whoever waits.
            shared.pending[0].store(2, Ordering::Release);
            set_processor(1);
            let raises = scope.spawn(|| {
                // By then it has said that the guest rests, or not. The first one may have gone on by itself:
                // the timer's thread wakes whoever sleeps with an interrupt, whenever it looks.
                while !shared.asked().sleeps[1] {
                    std::thread::yield_now();
                }
                shared.raise(1, 1);
                shared.raise(0, 1);
            });
            let mut said = false;
            shared.idle(|| said = true);
            assert!(!said, "the first one is about to go on");
            assert!(!first.join().unwrap());
            raises.join().unwrap();
        });
        shared.pending[0].store(0, Ordering::Release);
        shared.pending[1].store(0, Ordering::Release);
        assert_eq!(shared.asked().idle, 0);
    }

    /// The kernel's code in a compartment writes an interrupt for a processor that says that it sleeps,
    /// and the guest's process rings it.
    #[cfg(windows)]
    #[test]
    fn x_fr33_a_processor_that_sleeps_is_rung_without_the_kernels_process() {
        use windows_sys::Win32::System::Threading::SetEvent;
        let asks = Asks::new(words(Asks::count(2)), Some(crate::asks::tests::counter()));
        let time = Time::new(words(2), Some(asks)).unwrap();
        let shared = time.shared();
        let rings = shared.rings().unwrap();
        assert_eq!(rings.len(), 2);
        shared.rung_inside();
        // SAFETY: the words live as long as `time`: the last ones say who sleeps.
        let sleeps = unsafe { &*shared.asks().add(crate::asks::FIRST + 2 * 2 + 1) };
        let sleeper = |rounds: u64| {
            set_processor(1);
            for _ in 0..rounds {
                shared.idle(|| {});
                assert_eq!(sleeps.load(Ordering::SeqCst), 0);
                assert_ne!(shared.waiting().swap(0, Ordering::AcqRel), 0);
            }
        };
        std::thread::scope(|scope| {
            scope.spawn(|| sleeper(2_000));
            for _ in 0..2_000 {
                // As in the kernel: what is there already is the one it did not take yet.
                while shared.pending[1].load(Ordering::SeqCst) != 0
                    || sleeps.load(Ordering::SeqCst) == 0
                {
                    std::hint::spin_loop();
                }
                shared.pending[1].fetch_or(2, Ordering::SeqCst);
                if sleeps.load(Ordering::SeqCst) != 0 {
                    // SAFETY: the event is there as long as `time`.
                    assert_ne!(unsafe { SetEvent(rings[1] as _) }, 0);
                }
            }
        });
        // The process ended before it rang.
        std::thread::scope(|scope| {
            scope.spawn(|| sleeper(1));
            while sleeps.load(Ordering::SeqCst) == 0 {
                std::thread::yield_now();
            }
            shared.pending[1].fetch_or(2, Ordering::SeqCst);
            shared.missed();
        });
    }

    /// The words of `processors` processors that programs' threads may carry, and the word of sleep of each.
    #[cfg(windows)]
    fn may_be_carried(processors: usize) -> Time {
        let asks = Asks::new(
            words(Asks::count(processors)),
            Some(crate::asks::tests::counter()),
        );
        let time = Time::carried(words(processors), Some(asks), true).unwrap();
        assert!(!time.shared().carries(), "no process has the rings yet");
        // What each sleeps on, on what whoever carries it does, and the timer's thread.
        assert_eq!(
            time.shared().rings().unwrap().len(),
            (1 + NEARS) * processors + 1
        );
        time.shared().rung_inside();
        assert!(time.shared().carries());
        let timer = time.shared().ring_of_timer() as usize;
        assert_eq!(timer, time.shared().rings().unwrap().len() - 1);
        time
    }

    #[cfg(windows)]
    fn sleeps_as(shared: &Shared, processor: usize, says: u64) {
        let at = crate::asks::FIRST + 2 * shared.processors() + processor;
        (shared.asks.as_ref().unwrap().word(at)).store(says, Ordering::SeqCst);
    }

    /// An interrupt for a processor that a program's thread carries wakes the processor's own thread, which waits
    /// for that thread and not in `idle`.
    #[cfg(windows)]
    #[test]
    fn x_nfr5_a_processor_that_is_carried_is_woken_itself() {
        use windows_sys::Win32::Foundation::{WAIT_OBJECT_0, WAIT_TIMEOUT};
        use windows_sys::Win32::System::Threading::WaitForSingleObject;
        let time = may_be_carried(2);
        let shared = time.shared();
        let ring = shared.ring_of(1).unwrap();
        // SAFETY: the event is there as long as `time`.
        let rung = |event: usize| unsafe { WaitForSingleObject(event as _, 0) };
        shared.raise(1, 2);
        assert_eq!(rung(ring), WAIT_TIMEOUT, "it neither sleeps nor is carried");
        for says in [crate::asks::CARRIED, crate::asks::CARRIED + 1] {
            sleeps_as(shared, 1, says);
            shared.raise(1, 2);
            assert_eq!(rung(ring), WAIT_OBJECT_0);
            // Whoever carries it is not: that is for whoever wakes that thread's task.
            assert_eq!(rung(shared.rings().unwrap()[2 + 1]), WAIT_TIMEOUT);
        }
        sleeps_as(shared, 1, 0);
        shared.pending[1].store(0, Ordering::Release);
    }

    /// The thread that carries a processor may sleep for as long as it likes: nobody tells of its process, and
    /// nobody ends it.
    #[cfg(windows)]
    #[test]
    fn nfr5_a_processor_that_a_thread_carries_stands_for_no_process() {
        let asks = Asks::new(words(Asks::count(3)), Some(crate::asks::tests::counter()));
        let mut it = Moved {
            shared: Shared::carried(words(3), Some(asks), true).unwrap(),
            ..Moved::new()
        };
        it.waits(1, OTHER);
        sleeps_as(&it.shared, 1, crate::asks::CARRIED);
        for _ in 0..4 {
            it.passes(LONG);
            assert_eq!(it.looks(), Ok(None));
        }
        // As its own code runs again it does.
        sleeps_as(&it.shared, 1, 0);
        assert_eq!(it.looks(), Ok(Some(LONG)));
    }

    /// A thread that carries a processor no more, and has not stopped to wait for its ring, does not have the next
    /// one's ring: no two wait for one. Where every ring is waited for, no thread carries the processor, and one
    /// does again as soon as one of them has stopped.
    #[cfg(windows)]
    #[test]
    fn nfr4_the_next_thread_that_carries_a_processor_has_a_ring_of_its_own() {
        use std::sync::atomic::AtomicUsize;
        let time = may_be_carried(2);
        let shared = time.shared();
        let near = |processor| shared.asks.as_ref().unwrap().near_of(processor);
        assert_eq!([near(0), near(1)], [2, 3]);
        let stopped = Arc::new(AtomicUsize::new(0));
        let waits = |number: usize| -> Waits {
            let stopped = stopped.clone();
            Box::new(move || stopped.load(Ordering::SeqCst) & 1 << number == 0)
        };
        shared.leaves_near(0, waits(near(0) as usize));
        let second = near(0);
        assert!([4, 5].contains(&second));
        shared.leaves_near(0, waits(second as usize));
        let third = near(0);
        assert_eq!(second + third, 4 + 5);
        shared.leaves_near(0, waits(third as usize));
        assert_eq!(near(0), 0, "each one is waited for, or another processor's");
        assert!(shared.ring_of(0).is_some());
        assert_eq!([near(0), near(1)], [0, 3]);
        stopped.store(1 << second, Ordering::SeqCst);
        assert!(shared.ring_of(0).is_some());
        assert_eq!(near(0), second);
        // A guest's process may wait for these and no others: it could take what is for the kernel's.
        let given = shared.rings_given().unwrap();
        let slept_on: Vec<_> = given.iter().map(|ring| ring.is_slept_on).collect();
        assert_eq!(slept_on, [false, false, true, true, true, true, false]);
        // One that stopped at once gives its own back.
        shared.leaves_near(0, Box::new(|| false));
        assert_eq!(near(0), second);
    }

    /// The last processor that has nothing to do says that the guest rests, also when threads of programs carry
    /// the others.
    #[cfg(windows)]
    #[test]
    fn x_fr23_a_processor_that_is_carried_rests_with_the_others() {
        let time = may_be_carried(2);
        let shared = time.shared();
        shared.works(true);
        let rests = || {
            set_processor(0);
            let mut said = false;
            shared.idle(|| {
                said = true;
                shared.raise(0, 1);
            });
            shared.waiting().store(0, Ordering::Release);
            said
        };
        sleeps_as(shared, 1, crate::asks::CARRIED);
        assert!(rests());
        sleeps_as(shared, 1, 0);
        std::thread::scope(|scope| {
            // It works. Only an interrupt ends the first one's wait.
            let first = scope.spawn(rests);
            while !shared.asked().sleeps[0] {
                std::thread::yield_now();
            }
            shared.raise(0, 1);
            assert!(!first.join().unwrap());
        });
    }

    #[test]
    fn x_fr33_a_processor_says_that_it_sleeps_only_where_somebody_rings_it() {
        let asks = Asks::new(words(Asks::count(1)), Some(crate::asks::tests::counter()));
        let time = Time::new(words(1), Some(asks)).unwrap();
        let shared = time.shared();
        // SAFETY: the words live as long as `time`.
        let sleeps = unsafe { &*shared.asks().add(crate::asks::FIRST + 2) };
        std::thread::scope(|scope| {
            scope.spawn(|| {
                set_processor(0);
                shared.idle(|| {});
            });
            while !shared.asked().sleeps[0] {
                std::thread::yield_now();
            }
            assert_eq!(sleeps.load(Ordering::SeqCst), 0);
            shared.raise(0, 1);
        });
        assert!(Time::new(words(1), None)
            .unwrap()
            .shared()
            .rings()
            .is_none());
    }

    #[test]
    fn nfr4_a_time_goes_off_whatever_was_asked_or_taken_back_before_it() {
        let time = Time::new(words(2), None).unwrap();
        // The other processor's time keeps the timer's thread asleep for long.
        set_processor(0);
        time.shared().timer(60_000_000_000);
        set_processor(1);
        // Asked in a row, each at a moment of its own on the timer's thread's way to its sleep.
        for round in 0..300u64 {
            let began = Instant::now();
            // Taken back, or put off, before it goes off, and then an earlier one.
            time.shared().timer(40_000_000_000);
            if round % 3 == 0 {
                time.shared().timer(0);
            }
            let soon = 50_000 + round * 1_000;
            time.shared().timer(soon);
            interrupted(&time);
            assert!(began.elapsed() >= Duration::from_nanos(soon));
            assert!(
                began.elapsed() < Duration::from_secs(20),
                "it never went off"
            );
        }
        // A time that was taken back goes off for nobody, and the one after it does.
        time.shared().timer(5_000_000);
        time.shared().timer(0);
        // Should this thread have been held up, it went off before that.
        time.shared().waiting().store(0, Ordering::Release);
        time.shared().timer(30_000_000);
        let began = Instant::now();
        interrupted(&time);
        assert!(began.elapsed() >= Duration::from_millis(25));
        set_processor(0);
    }
}
