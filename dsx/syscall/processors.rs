//! The virtual processors of a partition, and the threads that take turns on them.
//!
//! A virtual processor holds memory of the host's whatever its thread does (about 450 KiB on
//! Windows 11 build 26300), and most threads of a process wait nearly all the time. So a thread
//! has a processor only while it uses it. It leaves its registers there when it stops, and
//! finds them when it comes back, which costs it nothing. A thread that has no processor takes
//! one that rested for a while, and keeps the registers it finds there for the thread they are
//! of; that one gets them back on whichever processor it takes next. The same happens to all of
//! them when the partition goes ([`Processors::clear`]).
//!
//! The rules are the same under every hypervisor. What a hypervisor does for them (make a
//! processor, take a thread's registers off one and put them on another, take a thread out of
//! its run) is [`Hypervisor`]'s.
//!
//! Some hypervisors let only the host thread that made a processor use it (Hypervisor.framework
//! does: [`Hypervisor::BOUND`]). Their threads take turns the same way, inside each host thread:
//! a guest thread stays on the host thread it was made on, and the host thread's threads share
//! the one processor it made. Nobody can take the registers off another host thread's processor,
//! so a processor that is not used is given up by its own host thread instead: when the partition
//! has as many as it can have, each one that comes to rest goes, and a thread that has none makes
//! one in its place. So a thread that waits for a processor never waits for one whose host thread
//! sleeps. A host thread that waits long gives its own up too ([`Processors::give_own`]), and the
//! partition rests once all of them did.

use crate::partition::Hypervisor;
use crate::Error;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

/// The most processors any hypervisor gives a partition here: what [`Processors`] has room for.
pub const ROOM: usize = 240;

/// The host's code for a partition that has no room for one more thread.
const NO_PLACE_LEFT: i32 = 0xC035_000Eu32 as i32;

/// How long a processor rests before another thread may have it, while one more can be made.
///
/// To move the registers of two threads takes about 35 us, and to make a processor about 3 ms
/// (measured on Windows 11 build 26300). So threads that wake each other in quick turns keep a
/// processor each, and the others share.
const REST: Duration = Duration::from_millis(2);

/// How long it rests before another thread may have it if that came seldom of late ([`Soon`]).
///
/// The hypervisor keeps about 560 KiB for a processor until the partition goes, also when the processor itself
/// went before. So one that is made for a few quick turns costs for as long as the program works. A thread that
/// left its code for something that is answered at once is back before this is over.
const SHORT_REST: Duration = Duration::from_micros(100);

/// How many threads may take a processor after [`SHORT_REST`] within a [`WHILE`]: about as many as cost what it
/// takes to make one. Each of them makes a wake about 0.1 ms later, so threads that go on waking each other are
/// to have their own soon, and those that do so a few times share.
const SOON: u32 = 10;
const WHILE: Duration = Duration::from_secs(1);

/// What [`Processor::holder`] is when no thread's registers are there.
const NOBODY: u32 = u32::MAX;
/// What [`Processor::clock`] is before its counter was set: no [`Hypervisor::clock`] is as large.
pub(crate) const UNSET: u64 = u64::MAX;
/// What [`Processor::owner`] is while a bound processor is not there.
const GONE: u64 = 0;
/// What [`Processor::holder`] has beside the thread's place while the thread uses the processor.
const USED: u32 = 1 << 31;

/// What a thread has beside the processors while another thread is on the one it used.
struct Kept<S> {
    registers: Option<S>,
    /// The thread is over: nobody comes back for anything.
    ended: bool,
}

/// A thread's own: which it is, and where its registers are.
pub struct Seat<S> {
    place: u32,
    /// The processor the thread used last. Its registers are there unless another thread took
    /// the processor since.
    at: AtomicU32,
    /// Whoever takes the processor holds this before it does and until the registers are here,
    /// so their owner waits for them.
    kept: Mutex<Kept<S>>,
    /// Whether the thread was asked to stop and has not been told yet.
    ///
    /// A hypervisor may keep a cancel for a processor that is not running until it runs next,
    /// with no call that takes one back. So a cancel alone cannot say whom it was for: the
    /// processor may have another thread by then. One that arrives without this mark is one
    /// nobody waits for.
    asked: AtomicBool,
}

impl<S> Seat<S> {
    pub fn place(&self) -> usize {
        self.place as usize
    }

    /// Asks the thread to stop, and returns the processor it may be running on.
    pub fn ask_stop(&self) -> Option<u32> {
        // The mark first: a thread that a cancel takes out must find it. A thread says which
        // processor it is on before it looks for the mark, so one that missed it is there.
        self.asked.store(true, Ordering::SeqCst);
        Some(self.at.load(Ordering::SeqCst)).filter(|&at| at != NOBODY)
    }

    /// Whether the thread was asked to stop. It is told by this, once.
    pub fn take_stop(&self) -> bool {
        self.asked.load(Ordering::SeqCst) && self.asked.swap(false, Ordering::SeqCst)
    }

    fn kept(&self) -> MutexGuard<'_, Kept<S>> {
        self.kept.lock().unwrap_or_else(|held| held.into_inner())
    }
}

/// One virtual processor.
pub struct Processor {
    /// The place of the thread whose registers are here, and whether it uses them now.
    holder: AtomicU32,
    /// When it began to rest, in nanoseconds from the moment the partition was made.
    since: AtomicU64,
    /// Whether a thread is inside the hypervisor's run here.
    pub inside: AtomicBool,
    /// The last telling to forget where the page tables led that it followed.
    pub forgot: AtomicU64,
    /// What the kernel's code in the compartment had taken away by itself ([`Visits::took`]) when it forgot last.
    ///
    /// [`Visits::took`]: crate::partition::Visits::took
    pub forgot_took: AtomicU64,
    /// It remembers a way that the page tables do not have any more.
    pub outdated: AtomicBool,
    /// The [`Hypervisor::clock`] its counter was set for, or [`UNSET`].
    pub clock: AtomicU64,
    /// How many runs it had, and what the hypervisor had counted for it when that was asked last
    /// ([`Hypervisor::counted`]).
    #[cfg(feature = "counts")]
    pub runs: AtomicU64,
    #[cfg(feature = "counts")]
    pub counted: [AtomicU64; 4],
    /// Where processors are bound: the host thread that made it, or [`GONE`].
    owner: AtomicU64,
    /// Whether code ran on it, or is about to.
    ran: AtomicBool,
    /// The number of the pass that it waits for before anything runs on it
    /// ([`Processors::old_ones_pass`]). 0 for none.
    waits_for: AtomicU64,
}

impl Processor {
    /// Code runs on it from here on.
    pub fn runs(&self) {
        if !self.ran.load(Ordering::Relaxed) {
            self.ran.store(true, Ordering::SeqCst);
        }
    }

    /// The pass that it waits for before anything runs on it, if there is one.
    pub fn waits_for(&self) -> Option<u64> {
        Some(self.waits_for.load(Ordering::Relaxed)).filter(|&pass| pass != 0)
    }

    /// That pass is over.
    pub fn waited(&self) {
        self.waits_for.store(0, Ordering::Relaxed);
    }

    /// Whether a thread may be using a way here that telling `told` was to have forgotten.
    pub fn behind(&self, told: u64) -> bool {
        self.inside.load(Ordering::SeqCst) && self.forgot.load(Ordering::SeqCst) < told
    }

    /// Takes the processor for `place` if it rests with the registers of `holder`.
    fn claim(&self, holder: u32, place: u32) -> bool {
        self.holder
            .compare_exchange(holder, place | USED, Ordering::SeqCst, Ordering::SeqCst)
            .is_ok()
    }
}

/// The threads of the compartment, each at its place until it ends. They outlive the partition.
pub struct Seats<S>(Mutex<Places<S>>);

impl<S> Default for Seats<S> {
    fn default() -> Self {
        Seats(Mutex::new(Places {
            seats: Vec::new(),
            free: Vec::new(),
        }))
    }
}

struct Places<S> {
    seats: Vec<Option<Arc<Seat<S>>>>,
    free: Vec<u32>,
}

impl<S> Seats<S> {
    fn places(&self) -> MutexGuard<'_, Places<S>> {
        self.0.lock().unwrap_or_else(|held| held.into_inner())
    }

    /// A seat for a new thread. It has no registers until it sets them.
    pub fn seat(&self) -> Result<Arc<Seat<S>>, Error> {
        let mut places = self.places();
        let place = match places.free.pop() {
            Some(place) => place,
            None if places.seats.len() == crate::compartment::MAX_THREADS => {
                return Err(Error {
                    call: "making room for one more thread",
                    code: NO_PLACE_LEFT,
                })
            }
            None => {
                places.seats.push(None);
                places.seats.len() as u32 - 1
            }
        };
        let seat = Arc::new(Seat {
            place,
            at: AtomicU32::new(NOBODY),
            kept: Mutex::new(Kept {
                registers: None,
                ended: false,
            }),
            asked: AtomicBool::new(false),
        });
        places.seats[place as usize] = Some(seat.clone());
        Ok(seat)
    }

    /// The thread in `place`, if there is one.
    pub fn at(&self, place: usize) -> Option<Arc<Seat<S>>> {
        self.places().seats.get(place)?.clone()
    }

    /// How many threads keep their registers themselves now, and the bytes of this process's memory
    /// those take.
    pub fn kept<H: Hypervisor<Saved = S>>(&self) -> (usize, usize) {
        // The seats are not held while one of them is waited for.
        let seats = self.places().seats.len();
        let (mut threads, mut bytes) = (0, 0);
        for seat in (0..seats).filter_map(|place| self.at(place)) {
            if let Some(registers) = &seat.kept().registers {
                threads += 1;
                bytes += H::kept(registers);
            }
        }
        (threads, bytes)
    }

    /// The thread ended: its place, and its processor if it has one of `processors`, are for
    /// others.
    pub fn leave<H: Hypervisor<Saved = S>>(
        &self,
        seat: &Seat<S>,
        processors: Option<(&Processors, &H)>,
    ) {
        // Whoever was taking its processor is done with it after this.
        *seat.kept() = Kept {
            registers: None,
            ended: true,
        };
        if let Some((processors, hypervisor)) = processors {
            processors.give_up(hypervisor, seat);
        }
        let mut places = self.places();
        places.seats[seat.place()] = None;
        places.free.push(seat.place);
    }
}

/// How often a thread took a processor that rested for less than [`REST`] in the [`WHILE`] that began at
/// `from`, in nanoseconds from the moment the partition was made.
#[derive(Default)]
struct Soon {
    count: u32,
    from: u64,
}

impl Soon {
    /// Whether one more may at `now`.
    fn may(&mut self, now: u64) -> bool {
        if now.saturating_sub(self.from) > WHILE.as_nanos() as u64 {
            *self = Soon {
                count: 0,
                from: now,
            };
        }
        self.count < SOON
    }
}

/// What the one who looks for a processor that is not its own knows of the others who did.
#[derive(Default)]
struct Looks {
    soon: Soon,
    /// Somebody makes a processor now, and does not look meanwhile.
    making: bool,
}

/// How many threads the host runs at once.
fn at_once() -> usize {
    #[cfg(test)]
    if let Some(count) = AT_ONCE.get() {
        return count;
    }
    std::thread::available_parallelism().map_or(1, usize::from)
}

#[cfg(test)]
thread_local! {
    /// What a test has [`at_once`] say.
    pub(crate) static AT_ONCE: std::cell::Cell<Option<usize>> = const { std::cell::Cell::new(None) };
}

pub struct Processors {
    start: Instant,
    /// The most processors the hypervisor gives the partition.
    most: u32,
    /// How many threads the host runs at once. With as many processors one more is made only while all of them
    /// are used: a thread that the host has wait may have what the others wait for.
    at_once: usize,
    /// Whether a processor answers only the host thread that made it.
    bound: bool,
    /// Whether a processor that is made forgets the ways of the page tables before it runs.
    forgets_first: bool,
    /// How many bound processors are there.
    live: AtomicU32,
    /// The processors that were made, from the lowest index up.
    made: [OnceLock<Box<Processor>>; ROOM],
    count: AtomicU32,
    /// Held by the one who looks for a processor that is not its own.
    looking: Mutex<Looks>,
    /// How many wait for any processor to rest, because every one that can be is used.
    waiting: AtomicU32,
    rested: Condvar,
    /// Whether one that is made later remembers what the others are still to forget
    /// ([`Hypervisor::LATER_ONES_REMEMBER`]).
    later_ones_remember: bool,
    /// How many processors were made that wait for a pass of another one.
    wanted: AtomicU64,
    /// The last of those that asked a processor in use for it, and the last whose pass is over.
    asked: AtomicU64,
    passed: AtomicU64,
}

impl Processors {
    pub fn new<H: Hypervisor>() -> Self {
        Self {
            start: Instant::now(),
            most: H::most().min(ROOM as u32),
            at_once: at_once(),
            bound: H::BOUND,
            forgets_first: H::FORGETS_FIRST,
            live: AtomicU32::new(0),
            made: [const { OnceLock::new() }; ROOM],
            count: AtomicU32::new(0),
            looking: Mutex::default(),
            waiting: AtomicU32::new(0),
            rested: Condvar::new(),
            later_ones_remember: H::LATER_ONES_REMEMBER,
            wanted: AtomicU64::new(0),
            asked: AtomicU64::new(0),
            passed: AtomicU64::new(0),
        }
    }

    pub fn made(&self) -> usize {
        self.count.load(Ordering::SeqCst) as usize
    }

    /// How many processors there are now.
    pub fn live(&self) -> usize {
        match self.bound {
            true => self.live.load(Ordering::SeqCst) as usize,
            false => self.made(),
        }
    }

    /// Every processor there is, from index 0 up.
    pub fn all(&self) -> impl Iterator<Item = &Processor> {
        self.made[..self.made()]
            .iter()
            .filter_map(|one| one.get().map(|one| &**one))
    }

    fn now(&self) -> u64 {
        self.start.elapsed().as_nanos() as u64
    }

    fn looking(&self) -> MutexGuard<'_, Looks> {
        self.looking.lock().unwrap_or_else(|held| held.into_inner())
    }

    /// The processor with this index, which was made.
    pub fn processor(&self, index: u32) -> &Processor {
        self.made[index as usize]
            .get()
            .expect("the index is one of a processor that was made")
    }

    /// The thread of `seat` needs its processor no more.
    fn give_up<H: Hypervisor>(&self, hypervisor: &H, seat: &Seat<H::Saved>) {
        if let Some(processor) = self.used_by(seat) {
            let ours = processor.holder.compare_exchange(
                seat.place,
                NOBODY,
                Ordering::SeqCst,
                Ordering::SeqCst,
            );
            // A bound processor with nobody's registers goes: the threads of its host thread
            // that are left make one again if they run, and once the last of them ended its
            // host thread has none, which nobody else could take away.
            let mine = processor.owner.load(Ordering::SeqCst) == this_thread();
            let empty = ours.is_ok() || ours == Err(NOBODY);
            if self.bound && mine && empty {
                // A processor that cannot go stays, with no thread's registers on it.
                let _ = self.unmake(hypervisor, seat.at.load(Ordering::SeqCst));
            }
            self.rests();
        }
    }

    /// The thread in `place` stops using a processor that [`Processors::take`] gave it.
    pub fn rest<H: Hypervisor>(
        &self,
        hypervisor: &H,
        seats: &Seats<H::Saved>,
        index: u32,
        place: usize,
    ) {
        let processor = self.processor(index);
        processor.since.store(self.now(), Ordering::Relaxed);
        processor.holder.store(place as u32, Ordering::SeqCst);
        if self.bound && self.live() == self.most as usize {
            // Every processor the partition can have is made, and a thread with none may wait
            // for one: this one goes, with its thread's registers kept beside it. One that
            // cannot go stays as it is, and the next one to rest goes in its place.
            let _ = self.hand_back(hypervisor, seats, index);
        }
        self.rests();
    }

    /// This host thread's processor goes, if no thread used it within the last `quiet`; the
    /// registers on it are kept for their thread.
    pub fn give_own<H: Hypervisor>(
        &self,
        hypervisor: &H,
        seats: &Seats<H::Saved>,
        quiet: Duration,
    ) -> Result<(), Error> {
        let Some((index, processor)) = self.own() else {
            return Ok(());
        };
        let since = processor.since.load(Ordering::Relaxed);
        if self.now().saturating_sub(since) < quiet.as_nanos() as u64 {
            return Ok(());
        }
        self.hand_back(hypervisor, seats, index)?;
        self.rests();
        Ok(())
    }

    /// Keeps the registers on bound processor `index`, which this host thread made and does not
    /// use, for their thread, and has the processor go.
    fn hand_back<H: Hypervisor>(
        &self,
        hypervisor: &H,
        seats: &Seats<H::Saved>,
        index: u32,
    ) -> Result<(), Error> {
        let holder = self.processor(index).holder.load(Ordering::SeqCst);
        if let Some(owner) = seats.at(holder as usize) {
            let mut kept = owner.kept();
            if !kept.ended {
                kept.registers = Some(hypervisor.save(index)?);
            }
        }
        self.unmake(hypervisor, index)
    }

    /// Bound processor `index`, which this host thread made, goes.
    fn unmake<H: Hypervisor>(&self, hypervisor: &H, index: u32) -> Result<(), Error> {
        let processor = self.processor(index);
        hypervisor.unmake(index)?;
        processor.holder.store(NOBODY, Ordering::SeqCst);
        processor.owner.store(GONE, Ordering::SeqCst);
        self.live.fetch_sub(1, Ordering::SeqCst);
        Ok(())
    }

    /// The bound processor this host thread made, if it has one.
    fn own(&self) -> Option<(u32, &Processor)> {
        let me = this_thread();
        (0..)
            .zip(self.all())
            .find(|(_, one)| one.owner.load(Ordering::SeqCst) == me)
    }

    /// How many processors no thread used for this long.
    pub fn idle_for(&self, long: Duration) -> usize {
        let now = self.now();
        let idle = |one: &&Processor| {
            let holder = one.holder.load(Ordering::SeqCst);
            let rested = now.saturating_sub(one.since.load(Ordering::Relaxed));
            (holder == NOBODY || holder & USED == 0) && rested >= long.as_nanos() as u64
        };
        self.all().filter(idle).count()
    }

    /// Whether no thread used a processor for this long.
    pub fn unused_for(&self, long: Duration) -> bool {
        let last = self.all().map(|one| one.since.load(Ordering::Relaxed));
        self.now().saturating_sub(last.max().unwrap_or(0)) >= long.as_nanos() as u64
    }

    /// Has every thread keep its registers itself, so that the partition can go. No thread uses
    /// a processor meanwhile. Where processors are bound, none is left by then.
    pub fn clear<H: Hypervisor>(
        &self,
        hypervisor: &H,
        seats: &Seats<H::Saved>,
    ) -> Result<(), Error> {
        for (index, processor) in (0..).zip(self.all()) {
            let holder = processor.holder.load(Ordering::SeqCst);
            debug_assert!(holder == NOBODY || holder & USED == 0);
            let Some(owner) = seats.at(holder as usize) else {
                continue;
            };
            let registers = hypervisor.save(index)?;
            owner.kept().registers = Some(registers);
            processor.holder.store(NOBODY, Ordering::SeqCst);
        }
        // Also one whose processor another thread had taken still names it, and the next
        // partition may have none with that index to stop.
        for seat in seats.places().seats.iter().flatten() {
            seat.at.store(NOBODY, Ordering::SeqCst);
        }
        Ok(())
    }

    /// Every processor that is nobody's has the registers of processor `like` from now on, and nothing of
    /// the threads that ended on it. No other thread takes one meanwhile.
    #[cfg_attr(not(windows), allow(dead_code))]
    pub fn blank<H: Hypervisor>(&self, hypervisor: &H, like: u32) -> Result<(), Error> {
        let nobodys: Vec<u32> = (0..)
            .zip(self.all())
            .filter(|(index, one)| *index != like && one.holder.load(Ordering::SeqCst) == NOBODY)
            .map(|(index, _)| index)
            .collect();
        if nobodys.is_empty() {
            return Ok(());
        }
        let blank = hypervisor.save(like)?;
        for index in nobodys {
            hypervisor.put(index, &blank)?;
        }
        Ok(())
    }

    /// The processor the thread used last.
    fn used_by<S>(&self, seat: &Seat<S>) -> Option<&Processor> {
        let at = seat.at.load(Ordering::SeqCst);
        self.made.get(at as usize)?.get().map(|one| &**one)
    }

    /// The processor whose code the thread was running as the host ended it. `None` for one that ended
    /// anywhere else.
    #[cfg_attr(target_arch = "aarch64", allow(dead_code))]
    pub fn left_running<S>(&self, seat: &Seat<S>) -> Option<u32> {
        let processor = self.used_by(seat)?;
        let its = processor.holder.load(Ordering::SeqCst) == seat.place | USED;
        (its && processor.inside.load(Ordering::SeqCst)).then(|| seat.at.load(Ordering::SeqCst))
    }

    /// Tells those who wait for a processor that one came to rest.
    fn rests(&self) {
        if self.waiting.load(Ordering::SeqCst) != 0 {
            drop(self.looking());
            self.rested.notify_all();
        }
    }

    /// Puts the thread of `seat` on a processor, with its registers, and returns its index. The
    /// thread has it until it says that it rests ([`Processors::rest`]).
    pub fn take<H: Hypervisor>(
        &self,
        hypervisor: &H,
        seats: &Seats<H::Saved>,
        seat: &Seat<H::Saved>,
    ) -> Result<u32, Error> {
        if let Some(processor) = self.used_by(seat) {
            let reachable = !self.bound || processor.owner.load(Ordering::SeqCst) == this_thread();
            if reachable && processor.claim(seat.place, seat.place) {
                return Ok(seat.at.load(Ordering::SeqCst));
            }
        }
        let index = match self.bound {
            true => self.find_own(hypervisor, seats, seat)?,
            false => self.find(hypervisor, seats, seat)?,
        };
        seat.at.store(index, Ordering::SeqCst);
        let processor = self.processor(index);
        if H::FORGETS_FOR_ANOTHER && processor.ran.load(Ordering::SeqCst) {
            processor.outdated.store(true, Ordering::Relaxed);
        }
        // Whoever took the old processor put the registers here, or holds the lock until then.
        let registers = seat.kept().registers.take();
        if let Some(registers) = registers {
            hypervisor
                .put(index, &registers)
                .inspect_err(|_| self.rest(hypervisor, seats, index, seat.place()))?;
        }
        Ok(index)
    }

    /// A processor for a thread that has none.
    fn find<H: Hypervisor>(
        &self,
        hypervisor: &H,
        seats: &Seats<H::Saved>,
        seat: &Seat<H::Saved>,
    ) -> Result<u32, Error> {
        let mut looking = self.looking();
        let mut waits = false;
        let mut refused = false;
        let found = loop {
            let full = refused || self.made() == self.most as usize;
            let now = self.now();
            // While somebody makes one, whichever comes to rest first is had sooner than another one.
            let shares = full || looking.making || self.made() >= self.at_once;
            let rest = match shares {
                true => Duration::ZERO,
                false if looking.soon.may(now) => SHORT_REST,
                false => REST,
            };
            if let Some((index, processor, holder)) = self.resting(rest.as_nanos() as u64, |_| true)
            {
                let rested = now.saturating_sub(processor.since.load(Ordering::Relaxed));
                match self.take_from(hypervisor, index, processor, holder, seats, seat) {
                    Ok(true) => {
                        if !shares && holder != NOBODY && rested < REST.as_nanos() as u64 {
                            looking.soon.count += 1;
                        }
                        break Ok(index);
                    }
                    Ok(false) => continue,
                    Err(error) => break Err(error),
                }
            }
            if !full && !looking.making {
                looking.soon = Soon::default();
                looking.making = true;
                drop(looking);
                let index = self.made() as u32;
                let made = hypervisor.make(index);
                looking = self.looking();
                looking.making = false;
                if made.is_ok() {
                    self.add(index, seat);
                }
                // Those who waited meanwhile may have one made themselves now.
                if self.waiting.load(Ordering::SeqCst) != 0 {
                    self.rested.notify_all();
                }
                match made {
                    // The host has nothing left for one more. The threads share those there are.
                    Err(_) if self.made() != 0 => {
                        refused = true;
                        continue;
                    }
                    made => break made.map(|()| index),
                }
            }
            if !waits {
                // One that came to rest before this was seen is found by looking once more.
                self.waiting.fetch_add(1, Ordering::SeqCst);
                waits = true;
                continue;
            }
            looking = (self.rested.wait(looking)).unwrap_or_else(|held| held.into_inner());
            // The host may have something again by now.
            refused = false;
        };
        if waits {
            self.waiting.fetch_sub(1, Ordering::SeqCst);
        }
        drop(looking);
        found
    }

    /// A bound processor for a thread that has none: this host thread's own, with the
    /// registers of another of its threads taken off it, or one more.
    fn find_own<H: Hypervisor>(
        &self,
        hypervisor: &H,
        seats: &Seats<H::Saved>,
        seat: &Seat<H::Saved>,
    ) -> Result<u32, Error> {
        if let Some((index, processor)) = self.own() {
            // Only this host thread uses it, and it is here: it rests, unless this host thread
            // has it for another of its threads at the same time.
            let holder = processor.holder.load(Ordering::SeqCst);
            if holder != NOBODY && holder & USED != 0 {
                return Err(Error {
                    call: "running two threads of a compartment on one host thread at once",
                    code: 0,
                });
            }
            if let Some(owner) = seats.at(holder as usize) {
                let mut kept = owner.kept();
                if !kept.ended {
                    kept.registers = Some(hypervisor.save(index)?);
                }
            }
            processor.holder.store(seat.place | USED, Ordering::SeqCst);
            return Ok(index);
        }
        let mut looking = self.looking();
        let mut waits = false;
        let found = loop {
            if self.live() < self.most as usize {
                break self.make_bound(hypervisor, seat);
            }
            if !waits {
                // One that went before this was seen is found by looking once more.
                self.waiting.fetch_add(1, Ordering::SeqCst);
                waits = true;
                continue;
            }
            looking = (self.rested.wait(looking)).unwrap_or_else(|held| held.into_inner());
        };
        if waits {
            self.waiting.fetch_sub(1, Ordering::SeqCst);
        }
        drop(looking);
        found
    }

    /// One more bound processor, for `seat` on this host thread, where one went or after the
    /// last. Only the one who looks makes one.
    fn make_bound<H: Hypervisor>(
        &self,
        hypervisor: &H,
        seat: &Seat<H::Saved>,
    ) -> Result<u32, Error> {
        let gone = (0..)
            .zip(self.all())
            .find(|(_, one)| one.owner.load(Ordering::SeqCst) == GONE);
        let Some((index, processor)) = gone else {
            let index = self.made() as u32;
            hypervisor.make(index)?;
            self.add(index, seat);
            self.processor(index)
                .owner
                .store(this_thread(), Ordering::SeqCst);
            self.live.fetch_add(1, Ordering::SeqCst);
            return Ok(index);
        };
        hypervisor.make(index)?;
        processor.since.store(0, Ordering::Relaxed);
        processor.forgot.store(0, Ordering::SeqCst);
        (processor.outdated).store(self.forgets_first, Ordering::Relaxed);
        processor.clock.store(UNSET, Ordering::Relaxed);
        processor.holder.store(seat.place | USED, Ordering::SeqCst);
        processor.owner.store(this_thread(), Ordering::SeqCst);
        self.live.fetch_add(1, Ordering::SeqCst);
        Ok(index)
    }

    /// The processor whose registers nobody needs, or the one that rested longest of those that
    /// rested `rest` nanoseconds, and whose registers are there. Only of those that `are` it.
    fn resting(
        &self,
        rest: u64,
        are: impl Fn(&Processor) -> bool,
    ) -> Option<(u32, &Processor, u32)> {
        let now = self.now();
        (0..)
            .zip(self.all())
            .filter(|&(_, one)| are(one))
            .filter_map(|(index, one)| {
                let holder = one.holder.load(Ordering::SeqCst);
                let since = one.since.load(Ordering::Relaxed);
                match holder {
                    NOBODY => Some((0, index, one, holder)),
                    _ if holder & USED == 0 && since + rest <= now => {
                        Some((since.max(1), index, one, holder))
                    }
                    _ => None,
                }
            })
            .min_by_key(|&(since, ..)| since)
            .map(|(_, index, one, holder)| (index, one, holder))
    }

    /// Takes a resting processor for `seat` and puts its holder's registers where the holder
    /// finds them. `false` when it does not rest any more.
    fn take_from<H: Hypervisor>(
        &self,
        hypervisor: &H,
        index: u32,
        processor: &Processor,
        holder: u32,
        seats: &Seats<H::Saved>,
        seat: &Seat<H::Saved>,
    ) -> Result<bool, Error> {
        if holder == NOBODY {
            return Ok(processor.claim(NOBODY, seat.place));
        }
        let Some(owner) = seats.at(holder as usize) else {
            return Ok(false);
        };
        let mut kept = owner.kept();
        // One that ended gave the processor up, and its place may be another thread's by now.
        if kept.ended || !processor.claim(holder, seat.place) {
            return Ok(false);
        }
        match hypervisor.save(index) {
            Ok(registers) => {
                kept.registers = Some(registers);
                Ok(true)
            }
            Err(error) => {
                processor.holder.store(holder, Ordering::SeqCst);
                Err(error)
            }
        }
    }

    /// Processor `index`, which was just made after the last one, is there for `seat`. Only the one who looks
    /// adds one.
    fn add<S>(&self, index: u32, seat: &Seat<S>) {
        // Where no code ran yet, or runs first after this, nothing was used that this one could remember.
        let late =
            self.later_ones_remember && (self.all()).any(|one| one.ran.load(Ordering::SeqCst));
        let waits_for = match late {
            true => self.wanted.fetch_add(1, Ordering::SeqCst) + 1,
            false => 0,
        };
        self.made[index as usize].get_or_init(|| {
            Box::new(Processor {
                holder: AtomicU32::new(seat.place | USED),
                since: AtomicU64::new(0),
                inside: AtomicBool::new(false),
                forgot: AtomicU64::new(0),
                forgot_took: AtomicU64::new(0),
                outdated: AtomicBool::new(self.forgets_first),
                clock: AtomicU64::new(UNSET),
                #[cfg(feature = "counts")]
                runs: AtomicU64::new(0),
                #[cfg(feature = "counts")]
                counted: Default::default(),
                owner: AtomicU64::new(GONE),
                ran: AtomicBool::new(false),
                waits_for: AtomicU64::new(waits_for),
            })
        });
        self.count.store(index + 1, Ordering::SeqCst);
    }

    /// The last pass that is wanted now. Code that begins to run after this makes it.
    pub fn wanted(&self) -> u64 {
        self.wanted.load(Ordering::SeqCst)
    }

    /// Whether a processor in use is to pass before its code goes on.
    pub fn is_to_pass(&self) -> bool {
        self.asked.load(Ordering::SeqCst) > self.passed.load(Ordering::SeqCst)
    }

    /// A processor ran an instruction after [`Processors::wanted`] said `wanted`.
    pub fn passed(&self, wanted: u64) {
        if self.passed.load(Ordering::Relaxed) < wanted {
            self.passed.fetch_max(wanted, Ordering::SeqCst);
            self.rests();
        }
    }

    /// Returns once a processor on which code ran before number `wanted` was made has run an instruction
    /// since. Most often one rests, and `pass` has it do that here: whose registers it has finds them beside
    /// it. Otherwise one of those whose code runs leaves it, passes ([`Processors::is_to_pass`]) and
    /// goes on.
    pub fn old_ones_pass<H: Hypervisor>(
        &self,
        hypervisor: &H,
        seats: &Seats<H::Saved>,
        seat: &Seat<H::Saved>,
        wanted: u64,
        pass: impl Fn(u32) -> Result<(), Error>,
    ) -> Result<(), Error> {
        let ran = |one: &Processor| one.ran.load(Ordering::SeqCst);
        let mut looking = self.looking();
        let mut waits = false;
        let done = loop {
            if self.passed.load(Ordering::SeqCst) >= wanted {
                break Ok(());
            }
            if let Some((index, processor, holder)) = self.resting(0, ran) {
                match self.take_from(hypervisor, index, processor, holder, seats, seat) {
                    Ok(true) => {}
                    Ok(false) => continue,
                    Err(error) => break Err(error),
                }
                // The others need not wait for as long as this takes.
                drop(looking);
                let now = self.wanted();
                let done = pass(index);
                processor.holder.store(NOBODY, Ordering::SeqCst);
                if done.is_ok() {
                    self.passed(now);
                }
                self.rests();
                looking = self.looking();
                match done {
                    Ok(()) => continue,
                    error => break error,
                }
            }
            if !waits {
                // One that came to rest before this was seen is found by looking once more.
                self.waiting.fetch_add(1, Ordering::SeqCst);
                waits = true;
                self.asked.fetch_max(wanted, Ordering::SeqCst);
                // One that is not inside yet looks at that before its code runs.
                let told = (0..)
                    .zip(self.all())
                    .filter(|&(_, one)| ran(one) && one.inside.load(Ordering::SeqCst))
                    .try_for_each(|(index, _)| hypervisor.cancel(index));
                match told {
                    Ok(()) => continue,
                    error => break error,
                }
            }
            looking = (self.rested.wait(looking)).unwrap_or_else(|held| held.into_inner());
        };
        if waits {
            self.waiting.fetch_sub(1, Ordering::SeqCst);
        }
        drop(looking);
        done
    }
}

/// This host thread, as a number no other host thread has had.
fn this_thread() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(GONE + 1);
    thread_local! {
        static THIS: u64 = NEXT.fetch_add(1, Ordering::Relaxed);
    }
    THIS.with(|this| *this)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Threads that wake each other all the time have one more processor soon, and those that do seldom go on
    /// sharing.
    #[test]
    fn nfr4_a_few_quick_turns_share_and_many_do_not() {
        let lasts = WHILE.as_nanos() as u64;
        let mut soon = Soon::default();
        for time in 0..u64::from(SOON) {
            assert!(soon.may(time));
            soon.count += 1;
        }
        assert!(!soon.may(lasts / 2));
        assert!(soon.may(2 * lasts), "that was a while ago");
        for time in 3..100 {
            assert!(soon.may(time * lasts * 2));
            soon.count += 1;
        }
    }
}
