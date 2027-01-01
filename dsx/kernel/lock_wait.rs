//! How the kernel's processors sleep for each other's locks.
//!
//! The kernel's code may run in the process of the program that called it, and then the host's other
//! programs and its user have a say in whether it runs: the process may be suspended, or have a priority
//! that never comes to a processor on a busy computer. A processor that waits for a lock such a thread
//! holds sleeps here, in the kernel's own process, and takes no time of the host's. The kernel names
//! the holder, and the host is asked to run its thread whatever it was told of the process: it is
//! resumed and goes before others ([`host::Driven`]). When the thread comes out of the kernel's code
//! again, which it does as it lets go of a lock that somebody sleeps for, all of that is undone.
//!
//! A lock of tasks, such as a mutex, has no such word: who waits for it sleeps in the kernel, and the
//! processor runs something else. The kernel says so as the task goes to sleep ([`Seats::runs`]), and
//! has the holder come out as it is through with its call.
//!
//! What was asked for once may be undone by somebody else while the lock is held, such as by a user
//! who suspends the process then. No host tells of that. So a waiter asks again at each interrupt that
//! is raised for its processor meanwhile, such as the kernel's own tick: no clock ticks for it here. A
//! waiter that takes no interrupts hears of no second tick, and is reached by the timer's thread as one
//! that stands still is (`crate::time`).
//!
//! A process whose thread does not come out for twice [`LONG`] though all that was done, such as one a
//! debugger holds, is ended. The kernel's work in it is then finished in the kernel's process.
//!
//! The kernel's process takes some of those locks for itself ([`Turn`]): what it shares with the kernel's
//! code in a compartment. A thread that does so has a number of its own for as long as it lives, above
//! those of all processors ([`Seats::other`]), so a lock never names a processor for it. It runs no code
//! of a guest's, and nobody has to have it run.

use std::cell::RefCell;
use std::sync::atomic::{fence, AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, RwLock};
use std::thread::Thread;
use std::time::Duration;

use crate::time::LONG;
use crate::waits::{self, Wait};

#[cfg_attr(windows, path = "lock_wait.mingw.rs")]
#[cfg_attr(target_os = "linux", path = "lock_wait.linux.rs")]
#[cfg_attr(target_os = "macos", path = "lock_wait.macos.rs")]
mod host;

/// Whom [`Seats::kick`] wakes, but for one processor's number, plus 1.
const LONGEST: u64 = 0;
const ALL: u64 = u64::MAX;

/// The kernel's `processor` lets a thread of the host process `process` run the kernel's code, in a
/// guest's compartment, until [`outside`]. `thread` is the host's number of that thread, as the process
/// says it, or 0 on a host that needs none: whatever it says, only a thread of that process is reached.
/// The process stays known to the host until then, so that its number is nobody else's.
pub fn inside(processor: usize, process: u32, thread: u32) {
    if let Some(seat) = crate::start::locks().and_then(|locks| locks.seat(processor)) {
        seat.inside(process, thread);
    }
}

/// The thread that [`inside`] said came out of the kernel's code and the guest's: it waits for the
/// kernel's answer, or its process ended.
pub fn outside(processor: usize) {
    if let Some(seat) = crate::start::locks().and_then(|locks| locks.seat(processor)) {
        seat.outside();
    }
}

/// Puts `process`, 0 for the calling one, behind the others of the host or takes it from there, for good
/// or as soon as nobody waits for it ([`inside`]). For a host that lets nobody say it of one thread.
#[cfg(target_os = "macos")]
pub fn put_behind(process: i32, behind: bool) -> std::io::Result<()> {
    host::put_behind(process, behind)
}

/// A thread that the host was asked to run, and since when, of the time the computer was awake.
struct Asked {
    since: Duration,
    /// `None` where the host lets nobody ask.
    driven: Option<host::Driven>,
}

/// One processor's part, on a cache line of its own.
#[derive(Default)]
#[repr(align(64))]
struct Seat {
    /// The address of the word the processor sleeps for, or 0.
    word: AtomicU64,
    /// The process and the thread that run the kernel's code for the processor, or 0.
    inside: AtomicU64,
    /// Whether `asked` has something.
    asks: AtomicBool,
    asked: Mutex<Option<Asked>>,
    /// The processor's own thread, or the thread that has the number now.
    thread: Mutex<Option<Thread>>,
    /// How often that thread was woken. A park may end without one.
    #[cfg(test)]
    wakes: AtomicU32,
}

impl Seat {
    fn inside(&self, process: u32, thread: u32) {
        self.inside.store(
            u64::from(process) << 32 | u64::from(thread),
            Ordering::SeqCst,
        );
    }

    fn outside(&self) {
        self.inside.store(0, Ordering::SeqCst);
        // Whoever asks says so before it looks whether the thread is still inside, so one of the two
        // sees the other.
        if self.asks.load(Ordering::SeqCst) {
            self.forget();
        }
    }

    fn asked(&self) -> MutexGuard<'_, Option<Asked>> {
        self.asked.lock().unwrap_or_else(|held| held.into_inner())
    }

    /// Undoes what the host was asked for.
    fn forget(&self) {
        let mut asked = self.asked();
        self.asks.store(false, Ordering::SeqCst);
        *asked = None;
    }

    /// Has the host run the thread that is inside. The process, and whether it was asked for so long
    /// that the process is to end. `None` when no thread is inside.
    fn run(&self, now: Duration) -> Option<(u32, bool)> {
        let inside = self.inside.load(Ordering::SeqCst);
        if inside == 0 {
            return None;
        }
        let process = (inside >> 32) as u32;
        let mut asked = self.asked();
        self.asks.store(true, Ordering::SeqCst);
        if self.inside.load(Ordering::SeqCst) != inside {
            // It came out since. Whatever came after asks for itself.
            self.asks.store(false, Ordering::SeqCst);
            *asked = None;
            return None;
        }
        let asked = asked.get_or_insert_with(|| Asked {
            since: now,
            driven: host::Driven::new(process, inside as u32),
        });
        if let Some(driven) = &mut asked.driven {
            driven.run();
        }
        Some((process, now.saturating_sub(asked.since) >= 2 * LONG))
    }

    /// As [`Seat::run`], where the host keeps the thread that is inside from running. Whether it did.
    fn run_if_held_back(&self, now: Duration) -> bool {
        let inside = self.inside.load(Ordering::SeqCst);
        if inside == 0 {
            return false;
        }
        // One that somebody had run already is.
        self.asks.load(Ordering::SeqCst)
            || (host::Driven::new((inside >> 32) as u32, inside as u32))
                .is_some_and(|thread| thread.is_held_back())
                && self.run(now).is_some()
    }

    /// The calling thread is the one that sleeps here.
    fn is_mine(&self) {
        let mut thread = self.thread.lock().unwrap_or_else(|held| held.into_inner());
        thread.get_or_insert_with(std::thread::current);
    }

    fn wake(&self) {
        let thread = self.thread.lock().unwrap_or_else(|held| held.into_inner());
        if let Some(thread) = &*thread {
            #[cfg(test)]
            self.wakes.fetch_add(1, Ordering::SeqCst);
            thread.unpark();
        }
    }
}

/// The place of one that waits for a lock, from when it first sleeps for it until it has it.
struct Place {
    /// The address of the lock's word.
    word: u64,
    /// The number of who waits, minus 1.
    index: usize,
}

/// All processors' parts. Nothing is there before the first one is used: a kernel whose locks do not
/// sleep has none.
pub(crate) struct Seats {
    processors: usize,
    seats: OnceLock<Box<[Seat]>>,
    /// Those of the threads that are no processor, by their numbers: `None` for one that is free.
    others: RwLock<Vec<Option<Arc<Seat>>>>,
    /// The places of all that wait for a lock, the one that has waited longest first. One that an
    /// interrupt has awake has its place meanwhile, and one that waits for another lock in that
    /// interrupt has two.
    places: Mutex<Vec<Place>>,
    /// How long the computer was awake.
    awake: fn() -> Duration,
    /// Ends the host process of this number.
    end: fn(u32),
}

impl Seats {
    pub(crate) fn new(processors: usize, awake: fn() -> Duration, end: fn(u32)) -> Self {
        Self {
            processors,
            seats: OnceLock::new(),
            others: RwLock::default(),
            places: Mutex::default(),
            awake,
            end,
        }
    }

    fn seat(&self, processor: usize) -> Option<&Seat> {
        self.seats
            .get_or_init(|| (0..self.processors).map(|_| Seat::default()).collect())
            .get(processor)
    }

    /// The calling thread, which is the kernel's `processor`, sleeps while `word` has `value`, which
    /// the processor `holder`, plus 1, changes, or an unknown one for 0. It may come back before, and
    /// does when an interrupt waits in `pending`, the word of a processor that takes interrupts. With
    /// `place` it has a place among those that wait for the word, until [`Seats::got`].
    pub(crate) fn wait(
        &self,
        processor: usize,
        (word, value): (&AtomicU32, u32),
        holder: u64,
        pending: Option<&AtomicU64>,
        place: bool,
    ) {
        if let Some(seat) = self.seat(processor) {
            if place {
                self.has_place(processor, word);
            }
            self.sleep(seat, processor, (word, value), holder, pending);
        }
    }

    fn places(&self) -> MutexGuard<'_, Vec<Place>> {
        self.places.lock().unwrap_or_else(|held| held.into_inner())
    }

    /// Who has the number `index`, plus 1, waits for `word`: behind all that do, unless it did already.
    /// Said before the word is looked at, as who has the lock looks here after it changed the word.
    fn has_place(&self, index: usize, word: *const AtomicU32) {
        let word = word as u64;
        let mut places = self.places();
        if !(places.iter()).any(|place| place.word == word && place.index == index) {
            places.push(Place { word, index });
        }
    }

    /// Who has the number `index`, plus 1, has the lock at `word`, and no place among those that wait
    /// for it. The number of the one that has waited longest, or 0 when none has a place, with [`FIRST`]
    /// where that was `index` until now.
    pub(crate) fn got(&self, index: usize, word: *const AtomicU32) -> u32 {
        let word = word as u64;
        let longest = |places: &[Place]| {
            let one = places.iter().find(|place| place.word == word);
            one.map(|place| place.index)
        };
        let mut places = self.places();
        let first = longest(&places) == Some(index);
        places.retain(|place| place.word != word || place.index != index);
        longest(&places).map_or(0, |index| index as u32 + 1) | if first { FIRST } else { 0 }
    }

    /// A number for the calling thread, which is no processor's and takes locks of the kernel's. The
    /// thread has it until the value goes.
    pub(crate) fn other(&self) -> Other<'_> {
        let mut others = self.others.write().unwrap_or_else(|held| held.into_inner());
        let free = others.iter().position(Option::is_none);
        let index = free.unwrap_or_else(|| {
            others.push(None);
            others.len() - 1
        });
        let number = self.processors + index + 1;
        assert!(
            number <= OWNER as usize,
            "more threads take the kernel's locks than a lock has numbers for"
        );
        let seat = Arc::new(Seat::default());
        others[index] = Some(seat.clone());
        Other {
            seats: self,
            seat,
            number: number as u32,
        }
    }

    /// As [`Seats::wait`], on `seat`, the calling thread's, whose number is `index`, plus 1.
    fn sleep(
        &self,
        seat: &Seat,
        index: usize,
        (word, value): (&AtomicU32, u32),
        holder: u64,
        pending: Option<&AtomicU64>,
    ) {
        seat.is_mine();
        // Said before the word is looked at, as whoever changes the word looks here after.
        seat.word
            .store(std::ptr::from_ref(word) as u64, Ordering::SeqCst);
        fence(Ordering::SeqCst);
        while word.load(Ordering::SeqCst) == value
            && pending.is_none_or(|pending| pending.load(Ordering::SeqCst) == 0)
        {
            // The timer's thread says whom the processor waits for if it stands still, and ends it.
            let _noted = self
                .run(index, holder)
                .map(|process| waits::noted(process, Wait::Lock));
            // A wake that came since the seat was taken has this return at once.
            std::thread::park();
        }
        seat.word.store(0, Ordering::SeqCst);
    }

    /// `word` was changed: wakes the one that has waited longest of those that have a place and sleep
    /// for it, all that sleep, or a processor's number, minus 1.
    pub(crate) fn kick(&self, word: *const AtomicU32, who: u64) {
        fence(Ordering::SeqCst);
        let processors = self.seats.get().map_or(&[][..], |seats| seats);
        let others = self.others.read().unwrap_or_else(|held| held.into_inner());
        let sleeps = |seat: &&Seat| seat.word.load(Ordering::SeqCst) == word as u64;
        let seat = |index: usize| match index.checked_sub(self.processors) {
            None => processors.get(index),
            Some(other) => others.get(other).and_then(Option::as_deref),
        };
        match who {
            LONGEST => {
                let places = self.places();
                let mut waiting = places.iter().filter(|place| place.word == word as u64);
                if let Some(seat) = waiting.find_map(|place| seat(place.index).filter(sleeps)) {
                    seat.wake();
                }
            }
            ALL => (processors.iter())
                .chain(others.iter().flatten().map(|seat| &**seat))
                .filter(sleeps)
                .for_each(Seat::wake),
            one => {
                if let Some(seat) = seat(one as usize - 1).filter(sleeps) {
                    seat.wake();
                }
            }
        }
    }

    /// The lock that `processor` sleeps for, and who has it as its word says, for a report of one that stands
    /// still. `None` when it sleeps for none.
    pub(crate) fn sleeps_for(&self, processor: usize) -> Option<String> {
        // A lock that somebody sleeps for stays, but one that was got just now may go: only a place says that
        // somebody waits still, and `got` waits until this is over.
        let Ok(places) = self.places.try_lock() else {
            return Some("somebody has the list of those that sleep for locks".to_owned());
        };
        let at = (self.seats.get()?.get(processor)?.word).load(Ordering::SeqCst);
        if !(places.iter()).any(|place| place.word == at && place.index == processor) {
            return (at != 0).then(|| format!("it sleeps for the word at {at:#x}, with no place"));
        }
        // SAFETY: as above.
        let word = unsafe { &*(at as *const AtomicU32) }.load(Ordering::SeqCst);
        let who = match word & OWNER {
            0 => "nobody".to_owned(),
            owner if owner as usize == processor + 1 => "itself".to_owned(),
            owner if owner as usize <= self.processors => format!("processor {}", owner - 1),
            owner => format!("thread {} that is no processor", owner - 1),
        };
        Some(format!(
            "it sleeps for the lock at {at:#x}, whose word is {word:#x}: {who} has it"
        ))
    }

    /// A task sleeps for what the thread that is inside for `processor` has, and no word here is waited
    /// for. Whether the host kept the thread from running: it is run from here on, until it comes out.
    /// One that nothing keeps back is left as it is, since such a lock may be wanted often.
    pub(crate) fn runs(&self, processor: usize) -> bool {
        let seat = self.seats.get().and_then(|seats| seats.get(processor));
        seat.is_some_and(|seat| seat.run_if_held_back((self.awake)()))
    }

    /// `processor` waits awake, and it is not known for whom.
    pub(crate) fn spun(&self, processor: usize) {
        self.run(processor, 0);
        std::thread::yield_now();
    }

    /// An interrupt waits for `processor` now, or it is time to look again whether the one it sleeps for
    /// runs. A processor that does not sleep here is left alone.
    pub(crate) fn interrupted(&self, processor: usize) {
        fence(Ordering::SeqCst);
        let seat = self.seats.get().and_then(|seats| seats.get(processor));
        if let Some(seat) = seat.filter(|seat| seat.word.load(Ordering::SeqCst) != 0) {
            seat.wake();
        }
    }

    /// Has the host run whom `processor` waits for: the thread inside for the processor `holder`, minus
    /// 1, or all there are but its own for 0. One of their processes. A thread that is no processor runs
    /// in the kernel's process, as whoever waits for it does, and needs nobody's help.
    fn run(&self, processor: usize, holder: u64) -> Option<u32> {
        let seats = self.seats.get()?;
        let now = (self.awake)();
        let mut one = None;
        for (index, seat) in seats.iter().enumerate() {
            if index == processor || holder != 0 && index as u64 != holder - 1 {
                continue;
            }
            if let Some((process, too_long)) = seat.run(now) {
                one = Some(process);
                if too_long {
                    (self.end)(process);
                }
            }
        }
        one
    }
}

/// The bits of a lock's word, as the kernel has them (`asm/change_queue.h`): who has it, whether somebody
/// waits awake, whether somebody sleeps, and from which bit on who gets it next or, with the last bit, how
/// often it was taken since the one that has waited longest is that.
const OWNER: u32 = 0x3fff;
const AWAKE: u32 = 0x4000;
const SLEEPS: u32 = 0x8000;
const NEXT: u32 = 16;
const COUNTS: u32 = 1 << 31;

/// After how many of those times that one is woken, and after how many it is made the next.
const WAKES: u32 = 16;
const PASSES: u32 = 64;

/// What [`Seats::got`] says beside a number: who asked had waited longest.
const FIRST: u32 = 1 << 31;

/// Who gets the lock next, or 0 where the word names nobody.
fn next_of(word: u32) -> u32 {
    if word & COUNTS != 0 {
        return 0;
    }
    word >> NEXT
}

fn passed_of(word: u32) -> u32 {
    if word & COUNTS == 0 {
        return 0;
    }
    word >> NEXT & OWNER
}

/// How often a waiter looks before it sleeps, as in the kernel (`asm/change_queue.h`).
const LOOKS: u32 = if cfg!(target_arch = "aarch64") {
    1024
} else {
    128
};
/// How often while the same one has the lock, and how often in all.
const SAME: u32 = 2 * LOOKS;
const MOST: u32 = 8 * LOOKS;

fn put(word: &AtomicU32, old: u32, new: u32) -> bool {
    word.compare_exchange(old, new, Ordering::SeqCst, Ordering::SeqCst)
        .is_ok()
}

impl Seats {
    /// Whoever has the number `me` takes the lock that `word` is, as the kernel's
    /// `hosted_spin_lock_slow()` does. `sleep` is its sleep while the word has a value, for an owner.
    fn take(&self, word: &AtomicU32, me: u32, mut sleep: impl FnMut(u32, u64)) {
        let (mut place, mut mine, mut asked) = (false, false, false);
        let (mut same, mut looks, mut last) = (0, 0, 0);
        loop {
            let seen = word.load(Ordering::SeqCst);
            let owner = seen & OWNER;
            if place && owner == me {
                return self.settle(word, me, true);
            }
            if owner == 0 {
                let sleeps = if place { SLEEPS } else { seen & SLEEPS };
                let passed = (passed_of(seen) + 1).min(PASSES);
                let count = match sleeps {
                    0 => 0,
                    _ => COUNTS | passed << NEXT,
                };
                if !put(word, seen, me | sleeps | count) {
                    continue;
                }
                // One that said that somebody waits, and had no place yet, sees to it that it is so.
                if sleeps != 0 && (place || asked || passed == PASSES) {
                    self.settle(word, me, false);
                }
                return;
            }
            debug_assert!(owner != me, "the thread has the lock already");
            if owner != last {
                (last, same) = (owner, 0);
            }
            if same < SAME && looks < MOST {
                if seen & (AWAKE | SLEEPS) == SLEEPS {
                    mine |= put(word, seen, seen | AWAKE);
                }
                (same, looks) = (same + 1, looks + 1);
                std::hint::spin_loop();
                continue;
            }
            if mine && seen & AWAKE != 0 {
                mine = !put(word, seen, seen & !AWAKE);
                continue;
            }
            if seen & SLEEPS == 0 {
                asked = true;
                word.fetch_or(SLEEPS, Ordering::SeqCst);
                continue;
            }
            sleep(seen, u64::from(owner));
            place = true;
            (same, looks) = (0, 0);
        }
    }

    /// Who has the number `me` has the lock, and its word says that somebody waits, as the kernel's
    /// `settle()` has it: one that was not `given` the lock makes the one that has waited longest the
    /// next where that was passed by often enough, and when nobody waits the word says so.
    fn settle(&self, word: &AtomicU32, me: u32, given: bool) {
        let index = me as usize - 1;
        let said = self.got(index, word);
        let next = said & OWNER;
        loop {
            let seen = word.load(Ordering::SeqCst);
            let new = if next == 0 {
                me
            } else if given {
                // It may have said itself that it waits awake.
                me | SLEEPS
            } else if said & FIRST != 0 {
                me | seen & (AWAKE | SLEEPS)
            } else if passed_of(seen) >= PASSES {
                me | seen & (AWAKE | SLEEPS) | next << NEXT
            } else {
                return;
            };
            if put(word, seen, new) {
                break;
            }
        }
        if next != 0 {
            return;
        }
        // One that got its place since may have said so before the word was changed here.
        if self.got(index, word) != 0 {
            word.fetch_or(SLEEPS, Ordering::SeqCst);
        }
    }

    /// Lets go of it, as `hosted_spin_unlock_slow()` does.
    fn let_go(&self, word: &AtomicU32, me: u32) {
        loop {
            let had = word.load(Ordering::SeqCst);
            debug_assert_eq!(had & OWNER, me);
            let next = next_of(had);
            let new = match next {
                0 => had & !OWNER,
                _ => next | had & (AWAKE | SLEEPS),
            };
            if put(word, had, new) {
                // One that waits awake takes it, and to wake another takes longer than that.
                let wakes = had & AWAKE == 0 || passed_of(had) == WAKES;
                if next != 0 || had & SLEEPS != 0 && wakes {
                    self.kick(word, u64::from(next));
                }
                return;
            }
        }
    }
}

/// The number of a thread that is no processor's ([`Seats::other`]).
pub(crate) struct Other<'a> {
    seats: &'a Seats,
    seat: Arc<Seat>,
    number: u32,
}

impl Other<'_> {
    fn take(&self, word: &AtomicU32) {
        self.seats.take(word, self.number, |value, owner| {
            let index = self.number as usize - 1;
            self.seats.has_place(index, word);
            (self.seats).sleep(&self.seat, index, (word, value), owner, None);
        });
    }

    fn let_go(&self, word: &AtomicU32) {
        self.seats.let_go(word, self.number);
    }
}

impl Drop for Other<'_> {
    fn drop(&mut self) {
        let mut others = (self.seats.others.write()).unwrap_or_else(|held| held.into_inner());
        others[self.number as usize - 1 - self.seats.processors] = None;
        // The highest numbers that are free are forgotten.
        while others.last().is_some_and(Option::is_none) {
            others.pop();
        }
    }
}

/// A lock of the kernel's that a thread of the kernel's process has, for what both change, until the
/// value goes. The thread calls nothing of the kernel's meanwhile and waits for no thread of a guest's
/// process: the kernel's code there may wait for this lock.
pub struct Turn {
    word: *const AtomicU32,
}

thread_local! {
    /// The calling thread's number, from the first lock it takes on until it ends.
    static MINE: RefCell<Option<Other<'static>>> = const { RefCell::new(None) };
}

impl Turn {
    /// Takes the lock that the word at `word` is.
    ///
    /// # Safety
    ///
    /// `word` is a lock of the kernel's (`arch_spinlock_t` of a kernel whose locks sleep), which stays
    /// there until the value went, and which the calling thread does not have.
    pub unsafe fn take(word: *const AtomicU32) -> Self {
        // Without a kernel that runs, as in a test, there are no processors.
        static ALONE: OnceLock<Seats> = OnceLock::new();
        let seats = crate::start::locks()
            .unwrap_or_else(|| ALONE.get_or_init(|| Seats::new(0, || Duration::ZERO, |_| {})));
        MINE.with_borrow_mut(|mine| {
            if mine
                .as_ref()
                .is_none_or(|it| !std::ptr::eq(it.seats, seats))
            {
                *mine = Some(seats.other());
            }
            if let Some(mine) = mine {
                // SAFETY: the caller's contract.
                mine.take(unsafe { &*word });
            }
        });
        Self { word }
    }
}

impl Drop for Turn {
    fn drop(&mut self) {
        MINE.with_borrow(|mine| {
            if let Some(mine) = mine {
                // SAFETY: the word is there, as [`Turn::take`] was told.
                mine.let_go(unsafe { &*self.word });
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Write};
    use std::process::{Child, Command, Stdio};
    use std::sync::atomic::AtomicUsize;
    use std::sync::mpsc::{channel, Receiver};

    /// Longer than anything here takes on a busy computer. Only a test that fails waits for it.
    const PATIENCE: Duration = Duration::from_secs(60);

    fn seats(processors: usize) -> Seats {
        Seats::new(processors, || Duration::from_secs(1000), |_| {})
    }

    /// Whether the seat's thread is about to sleep, or sleeps.
    fn sleeps(seats: &Seats, processor: usize, word: &AtomicU32) {
        while seats.seat(processor).unwrap().word.load(Ordering::SeqCst)
            != std::ptr::from_ref(word) as u64
        {
            std::thread::yield_now();
        }
    }

    /// A processor takes a lock, and no interrupt comes.
    fn take(seats: &Seats, word: &AtomicU32, processor: usize) {
        seats.take(word, processor as u32 + 1, |value, owner| {
            seats.wait(processor, (word, value), owner, None, true);
        });
    }

    fn let_go(seats: &Seats, word: &AtomicU32, processor: usize) {
        seats.let_go(word, processor as u32 + 1);
    }

    /// A report of a processor that stands still says which lock it sleeps for and who has that, also when it has
    /// it itself, which is the one case where nobody ever lets it go.
    #[test]
    fn nfr5_a_processor_that_sleeps_for_a_lock_says_who_has_it() {
        for (owner, who) in [
            (3, "processor 2"),
            (1, "itself"),
            (4, "thread 3 that is no processor"),
        ] {
            // A processor has one thread for good, so each round has processors of its own.
            let seats = seats(3);
            let had = owner | SLEEPS;
            let lock = AtomicU32::new(had);
            assert_eq!(seats.sleeps_for(0), None);
            let says = std::thread::scope(|scope| {
                scope.spawn(|| seats.wait(0, (&lock, had), 0, None, true));
                sleeps(&seats, 0, &lock);
                let says = seats.sleeps_for(0);
                lock.store(1, Ordering::SeqCst);
                seats.kick(&lock, ALL);
                says
            });
            let says = says.expect("it sleeps for the lock");
            assert!(says.ends_with(&format!("{had:#x}: {who} has it")), "{says}");
            seats.got(0, &lock);
            assert_eq!(seats.sleeps_for(0), None);
        }
    }

    #[test]
    fn xfr33_more_waiters_than_processors_each_get_a_lock_that_others_take_without_a_pause() {
        const ROUNDS: usize = 200;
        let host = std::thread::available_parallelism().map_or(4, usize::from);
        let (waiters, hogs) = (4 * host, 2);
        let seats = seats(waiters + hogs);
        let lock = AtomicU32::new(0);
        let (inside, left) = (AtomicUsize::new(0), AtomicUsize::new(waiters));
        let turn = |processor| {
            take(&seats, &lock, processor);
            assert_eq!(inside.fetch_add(1, Ordering::SeqCst), 0);
            inside.fetch_sub(1, Ordering::SeqCst);
            let_go(&seats, &lock, processor);
        };
        std::thread::scope(|scope| {
            for waiter in 0..waiters {
                let (turn, left) = (&turn, &left);
                scope.spawn(move || {
                    (0..ROUNDS).for_each(|_| turn(waiter));
                    left.fetch_sub(1, Ordering::SeqCst);
                });
            }
            for hog in waiters..waiters + hogs {
                let (turn, left) = (&turn, &left);
                scope.spawn(move || {
                    while left.load(Ordering::SeqCst) != 0 {
                        turn(hog);
                    }
                });
            }
        });
        assert_eq!(lock.load(Ordering::SeqCst), 0);
    }

    /// One lets go of the lock just as the other one said that it is about to sleep. Whichever of the two is
    /// faster, once nobody waits any more the word says nothing: who only tries a lock looks for that.
    #[test]
    fn xfr33_a_lock_that_nobody_waits_for_says_so() {
        const ROUNDS: usize = 20_000;
        let seats = seats(2);
        let lock = AtomicU32::new(0);
        let both = std::sync::Barrier::new(2);
        // Told at the end: the other one would wait for ever for one that gave up between.
        let mut left = None;
        std::thread::scope(|scope| {
            scope.spawn(|| {
                for _ in 0..ROUNDS {
                    both.wait();
                    take(&seats, &lock, 1);
                    let_go(&seats, &lock, 1);
                    both.wait();
                }
            });
            for round in 0..ROUNDS {
                take(&seats, &lock, 0);
                both.wait();
                while lock.load(Ordering::SeqCst) & SLEEPS == 0 {
                    std::hint::spin_loop();
                }
                let_go(&seats, &lock, 0);
                both.wait();
                let word = lock.swap(0, Ordering::SeqCst);
                if word != 0 {
                    left.get_or_insert((round, word));
                }
            }
        });
        assert_eq!(
            left, None,
            "the first round that left something in the word, and what"
        );
    }

    /// Processor 0 waits for a lock that two others take again and again, and an interrupt comes to it
    /// whenever the lock is let go of, so it is in its interrupt then and not asleep. When it looks at
    /// the lock again, one of the others is already the next.
    #[test]
    fn xfr33_a_waiter_that_interrupts_keep_from_sleeping_has_a_limit_to_being_passed_by() {
        const ENOUGH: usize = 2 * PASSES as usize;
        // The fourth has the lock first.
        let seats = seats(4);
        let lock = AtomicU32::new(0);
        take(&seats, &lock, 3);
        let pending = [const { AtomicU64::new(0) }; 3];
        let over = AtomicBool::new(false);
        let (entered, enters) = channel();
        let (has, had) = channel();
        let mut passed = 0;
        std::thread::scope(|scope| {
            // What ends a processor's interrupt, and what has it let go of the lock. Without these
            // each goes on by itself.
            let mut leave = Vec::new();
            let mut release = Vec::new();
            for (processor, pending) in pending.iter().enumerate() {
                let (leaves, left) = channel::<()>();
                let (releases, released) = channel::<()>();
                leave.push(leaves);
                release.push(releases);
                let (seats, lock, over) = (&seats, &lock, &over);
                let (entered, has) = (entered.clone(), has.clone());
                scope.spawn(move || loop {
                    let me = processor as u32 + 1;
                    seats.take(lock, me, |value, owner| {
                        seats.wait(processor, (lock, value), owner, Some(pending), true);
                        if pending.swap(0, Ordering::SeqCst) != 0 {
                            entered.send(processor).unwrap();
                            let _ = left.recv();
                        }
                    });
                    has.send(processor).unwrap();
                    let _ = released.recv();
                    seats.let_go(lock, me);
                    if processor == 0 || over.load(Ordering::SeqCst) {
                        return;
                    }
                });
                sleeps(seats, processor, lock);
            }
            let interrupt = |processor: usize| {
                pending[processor].store(1, Ordering::SeqCst);
                seats.interrupted(processor);
                assert_eq!(enters.recv(), Ok(processor));
            };
            let (mut owner, mut other) = (3, 2);
            interrupt(0);
            while passed < ENOUGH {
                // The other one looks at the lock, and then processor 0 does.
                interrupt(other);
                for processor in [other, 0] {
                    leave[processor].send(()).unwrap();
                    sleeps(&seats, processor, &lock);
                }
                interrupt(0);
                match release.get(owner) {
                    Some(release) => release.send(()).unwrap(),
                    None => let_go(&seats, &lock, owner),
                }
                // The same one may be the first again.
                let next = loop {
                    if lock.load(Ordering::SeqCst) & OWNER == 1 {
                        break 0;
                    }
                    if let Ok(next) = had.try_recv() {
                        break next;
                    }
                    std::thread::yield_now();
                };
                if next == 0 {
                    break;
                }
                passed += 1;
                owner = next;
                other = 3 - owner;
                sleeps(&seats, other, &lock);
            }
            over.store(true, Ordering::SeqCst);
        });
        // None was before it.
        assert!(passed <= PASSES as usize, "it was passed by {passed} times");
    }

    /// To wake one that sleeps takes far longer than another one has the lock. While somebody waits awake
    /// nobody is woken for it, but for the one that was passed by often.
    #[test]
    fn nfr4_a_lock_that_somebody_waits_awake_for_wakes_nobody() {
        let seats = seats(2);
        let me = 2;
        let wakes = |had: u32| {
            let lock = AtomicU32::new(had);
            seats.has_place(0, &lock);
            // It sleeps for the lock, and its thread is this one.
            let seat = seats.seat(0).unwrap();
            seat.is_mine();
            seat.word
                .store(std::ptr::from_ref(&lock) as u64, Ordering::SeqCst);
            seats.let_go(&lock, me);
            seat.word.store(0, Ordering::SeqCst);
            seats.got(0, &lock);
            // Not by when a park of this thread is over: a park may end for no wake of its own.
            let woken = seat.wakes.swap(0, Ordering::SeqCst);
            (lock.load(Ordering::SeqCst), woken)
        };
        let count = |passed: u32| COUNTS | passed << NEXT;
        assert_eq!(wakes(me | SLEEPS), (SLEEPS, 1));
        let held = SLEEPS | AWAKE | count(3);
        assert_eq!(wakes(me | held), (held, 0));
        let often = SLEEPS | AWAKE | count(WAKES);
        assert_eq!(wakes(me | often), (often, 1));
        // One that was made the next has the lock, whoever is awake.
        let next = me | SLEEPS | AWAKE | 1 << NEXT;
        assert_eq!(wakes(next), (1 | SLEEPS | AWAKE, 1));
    }

    /// One that takes the lock beside others that sleep counts that, and only the one that has waited
    /// longest has the count begin anew.
    #[test]
    fn xfr33_the_one_that_waited_longest_is_the_next_after_it_was_passed_by_often() {
        let seats = seats(3);
        let lock = AtomicU32::new(SLEEPS);
        seats.has_place(0, &lock);
        for passed in 1..PASSES {
            take(&seats, &lock, 2);
            let held = 3 | SLEEPS | COUNTS | passed << NEXT;
            assert_eq!(lock.load(Ordering::SeqCst), held);
            let_go(&seats, &lock, 2);
        }
        take(&seats, &lock, 2);
        assert_eq!(lock.load(Ordering::SeqCst), 3 | SLEEPS | 1 << NEXT);
        let_go(&seats, &lock, 2);
        assert_eq!(lock.load(Ordering::SeqCst), 1 | SLEEPS);
        seats.settle(&lock, 1, true);
        assert_eq!(lock.load(Ordering::SeqCst), 1);
        // The first of two that wait has the lock: the other one is the first from here on.
        lock.store(1 | SLEEPS | COUNTS | 9 << NEXT, Ordering::SeqCst);
        seats.has_place(0, &lock);
        seats.has_place(1, &lock);
        seats.settle(&lock, 1, false);
        assert_eq!(lock.load(Ordering::SeqCst), 1 | SLEEPS);
    }

    #[test]
    fn xfr33_threads_that_are_no_processors_share_a_lock_with_those_that_are() {
        const ROUNDS: usize = 2000;
        let processors = 3;
        let seats = seats(processors);
        let lock = AtomicU32::new(0);
        // Changed by two steps, which only who has the lock may take.
        let counts = [AtomicUsize::new(0), AtomicUsize::new(0)];
        let turn = || {
            let count = counts[0].load(Ordering::Relaxed);
            counts[0].store(count + 1, Ordering::Relaxed);
            assert_eq!(counts[1].swap(count + 1, Ordering::Relaxed), count);
        };
        std::thread::scope(|scope| {
            for processor in 0..processors {
                let (seats, lock) = (&seats, &lock);
                scope.spawn(move || {
                    for _ in 0..ROUNDS {
                        take(seats, lock, processor);
                        turn();
                        let_go(seats, lock, processor);
                    }
                });
            }
            for _ in 0..processors {
                scope.spawn(|| {
                    let mine = seats.other();
                    assert!(mine.number as usize > processors);
                    for _ in 0..ROUNDS {
                        mine.take(&lock);
                        turn();
                        mine.let_go(&lock);
                    }
                });
            }
        });
        assert_eq!(lock.load(Ordering::SeqCst), 0);
        assert_eq!(counts[1].load(Ordering::Relaxed), 2 * processors * ROUNDS);
        assert!(
            seats.others.read().unwrap().is_empty(),
            "each gave its number back"
        );
    }

    #[test]
    fn xfr33_a_number_is_one_threads_until_it_gives_it_back() {
        let seats = seats(4);
        let (first, second) = (seats.other(), seats.other());
        assert_eq!((first.number, second.number), (5, 6));
        drop(first);
        assert_eq!(seats.other().number, 5);
        assert_eq!(second.number, 6);
    }

    #[test]
    fn xfr33_the_one_that_slept_longest_is_woken_and_an_interrupt_wakes_its_own() {
        const WAITERS: usize = 4;
        let seats = seats(WAITERS);
        let word = AtomicU32::new(7);
        let pending = [const { AtomicU64::new(0) }; WAITERS];
        let (said, came) = channel();
        std::thread::scope(|scope| {
            for (processor, pending) in pending.iter().enumerate() {
                let (seats, word, said) = (&seats, &word, said.clone());
                scope.spawn(move || {
                    seats.wait(processor, (word, 7), 0, Some(pending), true);
                    said.send(processor).unwrap();
                });
                sleeps(seats, processor, word);
            }
            // Whom a kick for the longest wakes. While the word has its value none comes back but for
            // an interrupt of its own. Once it is changed, one that was about to sleep, or that looks
            // again, comes back without a wake, so the order they come back in says nothing.
            let chosen = || {
                let sleeps = |index: usize| {
                    let seat = seats.seat(index).unwrap();
                    seat.word.load(Ordering::SeqCst) != 0
                };
                let places = seats.places();
                let mut waiting = places.iter().map(|place| place.index);
                waiting.find(|&index| sleeps(index))
            };
            let interrupt = |processor: usize| {
                pending[processor].store(1, Ordering::SeqCst);
                (0..WAITERS).for_each(|each| seats.interrupted(each));
                assert_eq!(came.recv_timeout(PATIENCE), Ok(processor));
            };
            assert_eq!(chosen(), Some(0));
            interrupt(2);
            assert_eq!(chosen(), Some(0));
            interrupt(0);
            assert_eq!(chosen(), Some(1));
            // The two that are left come back for the kick of the longest and for the other's own.
            word.store(8, Ordering::SeqCst);
            seats.kick(&word, LONGEST);
            seats.kick(&word, 4);
            let mut last = [(); 2].map(|()| came.recv_timeout(PATIENCE).unwrap());
            last.sort_unstable();
            assert_eq!(last, [1, 3]);
            // One that came back has its place until it says that it has the lock.
            assert_eq!(seats.got(1, &word), 1);
            assert_eq!(seats.got(0, &word), 3 | FIRST);
        });
    }

    #[test]
    fn nfr2_a_kernel_whose_locks_do_not_sleep_has_no_seats() {
        let seats = seats(4);
        seats.interrupted(1);
        seats.kick(&AtomicU32::new(0), ALL);
        assert!(seats.seats.get().is_none());
    }

    /// A program of the host in place of a guest's process whose thread holds a lock.
    struct Holder {
        child: Child,
        says: Receiver<String>,
        thread: u32,
    }

    const HOLDS: &str = "DSX_TEST_HOLDS_A_LOCK";

    impl Holder {
        /// This test's own program again, which runs the test `name` alone, and that is
        /// [`Holder::holds`] there.
        fn start(name: &str) -> Holder {
            let mut child = Command::new(std::env::current_exe().unwrap())
                .args([name, "--exact", "--nocapture"])
                .env(HOLDS, "1")
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()
                .unwrap();
            let lines = BufReader::new(child.stdout.take().unwrap()).lines();
            let (said, says) = channel();
            std::thread::spawn(move || {
                for line in lines.map_while(Result::ok) {
                    // The test's name may be on the line before it.
                    if let Some((_, line)) = line.split_once("holder: ") {
                        let _ = said.send(line.to_owned());
                    }
                }
            });
            let thread = says.recv_timeout(PATIENCE).unwrap().parse().unwrap();
            Holder {
                child,
                says,
                thread,
            }
        }

        /// In that program: says its thread, and then answers each line. Whether this is that program.
        fn holds() -> bool {
            if std::env::var_os(HOLDS).is_none() {
                return false;
            }
            println!("holder: {}", host::this_thread());
            for line in std::io::stdin().lines().map_while(Result::ok) {
                println!("holder: {line}");
            }
            true
        }

        fn ask(&mut self, line: &str) {
            writeln!(self.child.stdin.as_mut().unwrap(), "{line}").unwrap();
        }
    }

    impl Drop for Holder {
        fn drop(&mut self) {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }

    /// Processor 0 sleeps for a lock that `holder`'s thread has for processor 1, which `meanwhile` sees
    /// to letting go of.
    fn waits_for(holder: &mut Holder, meanwhile: impl FnOnce(&Seats, &mut Holder)) {
        let seats = seats(2);
        let word = AtomicU32::new(2 | SLEEPS);
        seats
            .seat(1)
            .unwrap()
            .inside(holder.child.id(), holder.thread);
        let (said, came) = channel();
        std::thread::scope(|scope| {
            scope.spawn(|| {
                while word.load(Ordering::SeqCst) != 0 {
                    seats.wait(0, (&word, 2 | SLEEPS), 2, None, true);
                }
                said.send(()).unwrap();
            });
            sleeps(&seats, 0, &word);
            meanwhile(&seats, holder);
            // The kernel's process lets go of the lock for the thread, which has come out for it.
            word.store(0, Ordering::SeqCst);
            seats.kick(&word, LONGEST);
            came.recv_timeout(PATIENCE).unwrap();
            seats.seat(1).unwrap().outside();
        });
    }

    #[cfg(not(target_os = "linux"))]
    #[test]
    fn xfr33_a_holder_the_user_suspended_runs_until_it_lets_go_and_is_suspended_again() {
        if Holder::holds() {
            return;
        }
        let mut holder = Holder::start("lock_wait::tests::xfr33_a_holder_the_user_suspended_runs_until_it_lets_go_and_is_suspended_again");
        host::suspend(holder.child.id(), holder.thread);
        assert!(host::suspended(holder.child.id(), holder.thread));
        waits_for(&mut holder, |seats, holder| {
            holder.ask("goes on");
            assert_eq!(holder.says.recv_timeout(PATIENCE).unwrap(), "goes on");
            // The user suspends it once more while the lock is held. The next interrupt that is
            // raised for the waiter has it go on.
            host::suspend(holder.child.id(), holder.thread);
            holder.ask("goes on again");
            seats.interrupted(0);
            assert_eq!(holder.says.recv_timeout(PATIENCE).unwrap(), "goes on again");
        });
        // Its process is told as the waiter's side lets go of it, and stops when it gets to that.
        while !host::suspended(holder.child.id(), holder.thread) {
            std::thread::yield_now();
        }
    }

    #[cfg(not(target_os = "linux"))]
    #[test]
    fn xfr33_a_holder_behind_all_others_goes_before_them_until_it_lets_go() {
        if Holder::holds() {
            return;
        }
        let mut holder = Holder::start(
            "lock_wait::tests::xfr33_a_holder_behind_all_others_goes_before_them_until_it_lets_go",
        );
        let ahead = |holder: &Holder| host::ahead(holder.child.id(), holder.thread);
        host::put_all_behind(holder.child.id());
        assert!(!ahead(&holder));
        waits_for(&mut holder, |seats, holder| {
            // The waiter says that it sleeps before it asks.
            while !seats.seat(1).unwrap().asks.load(Ordering::SeqCst) {
                std::thread::yield_now();
            }
            drop(seats.seat(1).unwrap().asked());
            assert!(ahead(holder));
        });
        assert!(!ahead(&holder));
    }

    /// A lock of tasks: who waits sleeps in the kernel, and has a holder run that the host keeps back.
    /// One that nothing keeps back goes on as it is.
    #[cfg(not(target_os = "linux"))]
    #[test]
    fn xfr33_a_holder_that_a_task_sleeps_for_runs_until_it_comes_out() {
        if Holder::holds() {
            return;
        }
        let mut holder = Holder::start(
            "lock_wait::tests::xfr33_a_holder_that_a_task_sleeps_for_runs_until_it_comes_out",
        );
        let (process, thread) = (holder.child.id(), holder.thread);
        // It has the class of the tests, which may be run behind all others.
        host::put_beside_others(process);
        let seats = seats(2);
        let seat = seats.seat(1).unwrap();
        assert!(!seats.runs(1), "nobody is inside");
        seat.inside(process, thread);
        assert!(!seats.runs(1), "nothing is in its way");
        assert!(!seat.asks.load(Ordering::SeqCst));

        host::suspend(process, thread);
        assert!(seats.runs(1));
        holder.ask("goes on");
        assert_eq!(holder.says.recv_timeout(PATIENCE).unwrap(), "goes on");
        // Another task that sleeps for it finds that it is seen to.
        assert!(seats.runs(1));
        seat.outside();
        while !host::suspended(process, thread) {
            std::thread::yield_now();
        }
        assert!(!seats.runs(1), "it came out");

        // The next is a thread that is behind all others.
        let holder = Holder::start(
            "lock_wait::tests::xfr33_a_holder_that_a_task_sleeps_for_runs_until_it_comes_out",
        );
        let (process, thread) = (holder.child.id(), holder.thread);
        host::put_all_behind(process);
        seat.inside(process, thread);
        assert!(!host::ahead(process, thread));
        assert!(seats.runs(1));
        assert!(host::ahead(process, thread));
        seat.outside();
        assert!(!host::ahead(process, thread));
    }

    #[test]
    fn xfr33_a_waiter_goes_on_when_the_work_of_a_holder_that_ended_is_finished() {
        if Holder::holds() {
            return;
        }
        let mut holder = Holder::start("lock_wait::tests::xfr33_a_waiter_goes_on_when_the_work_of_a_holder_that_ended_is_finished");
        waits_for(&mut holder, |seats, holder| {
            // It runs while it is waited for, and then ends.
            holder.ask("runs");
            assert_eq!(holder.says.recv_timeout(PATIENCE).unwrap(), "runs");
            holder.child.kill().unwrap();
            // Nobody is there to be run, and asking for it does no harm.
            seats.interrupted(0);
            holder.child.wait().unwrap();
            seats.interrupted(0);
        });
    }

    #[test]
    fn xfr33_a_process_whose_thread_never_comes_out_is_ended() {
        static NOW: AtomicU64 = AtomicU64::new(0);
        static ENDED: AtomicU32 = AtomicU32::new(0);
        let seats = Seats::new(
            3,
            || Duration::from_secs(NOW.load(Ordering::SeqCst)),
            |process| ENDED.store(process, Ordering::SeqCst),
        );
        // No program has this number on any host: the number is all that is looked at here.
        const NOBODY: u32 = u32::MAX;
        seats.seat(1).unwrap().inside(NOBODY, 0);
        let long = 2 * LONG.as_secs();
        assert_eq!(seats.run(0, 2), Some(NOBODY));
        NOW.store(long - 1, Ordering::SeqCst);
        // It came out in between: that begins anew.
        seats.seat(1).unwrap().outside();
        assert_eq!(seats.run(0, 2), None);
        seats.seat(1).unwrap().inside(NOBODY, 0);
        seats.run(0, 2);
        NOW.store(long, Ordering::SeqCst);
        seats.run(0, 2);
        assert_eq!(ENDED.load(Ordering::SeqCst), 0);
        NOW.store(2 * long, Ordering::SeqCst);
        // Not for the processor itself, nor for another holder.
        seats.run(1, 0);
        seats.run(0, 3);
        assert_eq!(ENDED.load(Ordering::SeqCst), 0);
        seats.run(0, 0);
        assert_eq!(ENDED.load(Ordering::SeqCst), NOBODY);
    }
}
