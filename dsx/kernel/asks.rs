//! Where the kernel's code in a program's compartment asks for its processor's next timer interrupt.
//!
//! A call of the host's leaves the compartment. Most times that a processor asks for lie after the one
//! that the timer's thread ([`crate::time`]) sleeps until anyway, so the kernel writes the time into its
//! memory, where that thread finds it as it wakes. Only for an earlier one does it call the host.
//!
//! Neither misses the other: the kernel writes its word and then reads how long the thread sleeps, and
//! the thread writes how long it sleeps and then reads the words. While the thread is awake that is 0,
//! and nobody calls.
//!
//! A processor that computes takes its tick in the compartment too, and asks there for the next one, which
//! may be before anything the thread would sleep until. So with each time the kernel also writes when the
//! tick after it is, and after a time that found the processor in a program the thread sleeps no longer
//! than until then. The kernel asks for that tick by the very number, so nobody calls for it, and the
//! thread wakes once for each tick: when it is due.
//!
//! The times are the processor's counter's, which both sides read and which the kernel's own clock, that
//! is set right now and then, does not move. After a sleep of the computer the counter may stand
//! elsewhere. What was asked for before it is due at once then: the kernel looks what the time is, and
//! asks again.
//!
//! Where no counter is the same for both sides ([`crate::spaces::Spaces::counter`]) the kernel asks for a
//! time by a call, and has these words to say that it wants none and which of its processors sleep.

use crate::spaces::Counter;
use crate::time::Words;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

/// The first processor's word. How long the thread sleeps is the first of all, with a cache line of its
/// own.
pub(crate) const FIRST: usize = 8;
/// The word that says how many counts the kernel's tick is.
pub(crate) const TICK: usize = 1;
/// In a processor's word: it wants no interrupt. 0 says that it asked for nothing since the last look.
pub(crate) const NONE: u64 = 1;

/// In a processor's word of sleep: not its own thread sleeps, but one that carries it.
pub(crate) const CARRIED: u64 = 2;

/// What a processor asked for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Ask {
    Nothing,
    After(Duration),
}

pub(crate) struct Asks {
    words: Words,
    processors: usize,
    counter: Option<Counter>,
    /// How long the computer had slept at the last look.
    slept: AtomicU64,
}

impl Asks {
    /// How many words that many processors have.
    pub(crate) fn count(processors: usize) -> usize {
        FIRST + 4 * processors
    }

    /// `words` are [`Asks::count`] of them.
    pub(crate) fn new(words: Words, counter: Option<Counter>) -> Self {
        let slept = AtomicU64::new(counter.map_or(0, |counter| (counter.slept)()));
        // Until its first look the timer's thread is awake.
        words[0].store(0, Ordering::SeqCst);
        Self {
            processors: (words.len() - FIRST) / 4,
            words,
            counter,
            slept,
        }
    }

    pub(crate) fn words(&self) -> *const AtomicU64 {
        self.words.as_ptr()
    }

    #[cfg(test)]
    pub(crate) fn word(&self, at: usize) -> &AtomicU64 {
        &self.words[at]
    }

    /// Each processor's word.
    fn asked(&self) -> &[AtomicU64] {
        &self.words[FIRST..][..self.processors]
    }

    /// `processor` sleeps until it is rung, or does no more. The kernel's code in a compartment reads it
    /// after it wrote an interrupt for the processor ([`crate::time::Shared::rings`]).
    pub(crate) fn sleeper(&self, processor: usize, sleeps: bool) {
        self.words[FIRST + 2 * self.processors + processor].store(sleeps.into(), Ordering::SeqCst);
    }

    /// Whether a program's thread sleeps in the place of `processor`, which the kernel's code in its compartment
    /// says itself (`HOSTED_SLEEPS_CARRIED` and what is above it, in `asm/carries.h`).
    pub(crate) fn is_carried(&self, processor: usize) -> bool {
        let sleeps = &self.words[FIRST + 2 * self.processors + processor];
        sleeps.load(Ordering::SeqCst) >= CARRIED
    }

    /// A program's thread that sleeps in the place of `processor` waits for the ring of this number
    /// ([`crate::time::Shared::rings`]), and whoever wakes it rings that. With 0 none may sleep there.
    pub(crate) fn near_is(&self, processor: usize, number: u64) {
        self.words[FIRST + 3 * self.processors + processor].store(number, Ordering::SeqCst);
    }

    pub(crate) fn near_of(&self, processor: usize) -> u64 {
        self.words[FIRST + 3 * self.processors + processor].load(Ordering::SeqCst)
    }

    /// When the tick after the last time that `processor` asked for is, by the counter, and how long that
    /// is from now. One that is over already, as the thread ran late, is followed by others: the first
    /// that is to come.
    pub(crate) fn next_tick(&self, processor: usize) -> Option<(u64, Duration)> {
        let next = self.words[FIRST + self.processors + processor].load(Ordering::Relaxed);
        let tick = self.words[TICK].load(Ordering::Relaxed);
        if next == 0 || tick == 0 {
            return None;
        }
        let counter = self.counter?;
        let now = (counter.now)();
        let next = match now.checked_sub(next) {
            Some(late) => next.checked_add((late / tick + 1).checked_mul(tick)?)?,
            None => next,
        };
        let left = u128::from(next - now) * 1_000_000_000;
        let left = left.div_ceil(u128::from(counter.frequency.max(1)));
        (left <= LONGEST).then(|| (next, Duration::from_nanos(left as u64)))
    }

    /// `processor` asks by a call now.
    pub(crate) fn forget(&self, processor: usize) {
        if let Some(word) = self.asked().get(processor) {
            word.store(0, Ordering::SeqCst);
        }
    }

    /// The timer's thread is awake: tells `asked` what each processor asked for since the last look.
    pub(crate) fn take(&self, mut asked: impl FnMut(usize, Ask)) {
        self.words[0].store(0, Ordering::SeqCst);
        let elsewhere = self.counter.is_some_and(|counter| {
            let slept = (counter.slept)();
            self.slept.swap(slept, Ordering::Relaxed) != slept
        });
        let (now, frequency) =
            (self.counter).map_or((0, 1), |it| ((it.now)(), it.frequency.max(1)));
        for (processor, word) in self.asked().iter().enumerate() {
            match word.swap(0, Ordering::SeqCst) {
                0 => {}
                NONE => asked(processor, Ask::Nothing),
                // Without a counter nobody writes one: it is looked at by a call then.
                _ if elsewhere || self.counter.is_none() => {
                    asked(processor, Ask::After(Duration::ZERO))
                }
                due => {
                    // It is a time, whatever a word says.
                    let left = u128::from(due.saturating_sub(now)) * 1_000_000_000;
                    let left = left / u128::from(frequency);
                    let left = Duration::from_nanos(left.min(LONGEST) as u64);
                    asked(processor, Ask::After(left));
                }
            }
        }
    }

    /// The timer's thread is to sleep for `time`, or for good, and no longer than until the counter says
    /// `tick`. `false` when a processor asked for an
    /// earlier time meanwhile, and the thread has to look again.
    pub(crate) fn sleeps(&self, time: Option<Duration>, tick: Option<u64>) -> bool {
        let looks = (time.zip(self.counter)).map_or(u64::MAX, |(time, counter)| {
            let counts = time.as_nanos() * u128::from(counter.frequency) / 1_000_000_000;
            (counter.now)().saturating_add(counts.try_into().unwrap_or(u64::MAX))
        });
        let looks = tick.map_or(looks, |tick| looks.min(tick));
        self.words[0].store(looks, Ordering::SeqCst);
        !(self.asked().iter()).any(|word| {
            let due = word.load(Ordering::SeqCst);
            due > NONE && due < looks
        })
    }
}

/// The longest time that is slept for, in nanoseconds: an hour, after which the thread fires and the
/// kernel asks again. The kernel asks for none that is longer.
const LONGEST: u128 = 3_600_000_000_000;

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use dsx_memory::Pool;
    use std::sync::{Arc, OnceLock};
    use std::time::Instant;

    /// A counter of nanoseconds.
    pub(crate) fn counter() -> Counter {
        Counter {
            frequency: 1_000_000_000,
            slack: 0,
            epoch: || 1,
            slept: || 0,
            now: || {
                static BEGAN: OnceLock<Instant> = OnceLock::new();
                1_000_000 + BEGAN.get_or_init(Instant::now).elapsed().as_nanos() as u64
            },
        }
    }

    fn asks(counter: Counter) -> Asks {
        let memory = Arc::new(Pool::create(dsx_memory::VIEW).unwrap());
        let words = Words::first_in(&memory, 0..memory.len(), Asks::count(3)).unwrap();
        Asks::new(words, Some(counter))
    }

    fn taken(asks: &Asks) -> Vec<(usize, Ask)> {
        let mut all = Vec::new();
        asks.take(|processor, ask| all.push((processor, ask)));
        all
    }

    #[test]
    fn x_nfr2_the_timers_thread_takes_each_word_once() {
        // Two counts are a nanosecond.
        let asks = asks(Counter {
            frequency: 2_000_000_000,
            now: || 5_000,
            ..counter()
        });
        assert_eq!(taken(&asks), []);
        asks.words[FIRST].store(NONE, Ordering::SeqCst);
        asks.words[FIRST + 1].store(9_000, Ordering::SeqCst);
        asks.words[FIRST + 2].store(4_000, Ordering::SeqCst);
        assert_eq!(
            taken(&asks),
            [
                (0, Ask::Nothing),
                (1, Ask::After(Duration::from_nanos(2_000))),
                (2, Ask::After(Duration::ZERO)),
            ]
        );
        assert_eq!(taken(&asks), []);
        // The processor called the host after it.
        asks.words[FIRST + 1].store(9_000, Ordering::SeqCst);
        asks.forget(1);
        assert_eq!(taken(&asks), []);
    }

    #[test]
    fn x_nfr2_the_timers_thread_does_not_sleep_past_a_word() {
        let asks = asks(Counter {
            now: || 5_000,
            ..counter()
        });
        assert!(asks.sleeps(Some(Duration::from_nanos(1_000)), None));
        assert_eq!(asks.words[0].load(Ordering::SeqCst), 6_000);
        // A later time waits for the next look, and so does one that is taken back.
        asks.words[FIRST].store(6_000, Ordering::SeqCst);
        asks.words[FIRST + 1].store(NONE, Ordering::SeqCst);
        assert!(asks.sleeps(Some(Duration::from_nanos(1_000)), None));
        assert!(!asks.sleeps(Some(Duration::from_nanos(1_001)), None));
        assert!(!asks.sleeps(None, None));
        taken(&asks);
        assert_eq!(asks.words[0].load(Ordering::SeqCst), 0, "it is awake");
        assert!(asks.sleeps(None, None));
        assert_eq!(asks.words[0].load(Ordering::SeqCst), u64::MAX);
    }

    #[test]
    fn x_nfr2_what_was_asked_for_before_the_computer_slept_is_due_at_once() {
        static SLEPT: AtomicU64 = AtomicU64::new(0);
        let asks = asks(Counter {
            now: || 5_000,
            slept: || SLEPT.load(Ordering::SeqCst),
            ..counter()
        });
        asks.words[FIRST].store(900_000, Ordering::SeqCst);
        SLEPT.store(7, Ordering::SeqCst);
        assert_eq!(taken(&asks), [(0, Ask::After(Duration::ZERO))]);
        asks.words[FIRST].store(6_000, Ordering::SeqCst);
        let after = Ask::After(Duration::from_nanos(1_000));
        assert_eq!(taken(&asks), [(0, after)]);
    }

    /// The kernel asks for a tick by the number that it said before, which is no earlier than what the
    /// thread sleeps until, however the time until then is rounded.
    #[test]
    fn x_nfr2_a_tick_is_asked_for_without_a_call_when_the_thread_sleeps_until_it() {
        // Three counts are ten nanoseconds.
        let asks = asks(Counter {
            frequency: 300_000_000,
            now: || 5_000,
            ..counter()
        });
        assert_eq!(asks.next_tick(1), None, "nobody asked for a time");
        asks.words[TICK].store(1_000, Ordering::SeqCst);
        assert_eq!(asks.next_tick(1), None);
        let said = &asks.words[FIRST + 3 + 1];
        said.store(5_100, Ordering::SeqCst);
        let (tick, left) = asks.next_tick(1).unwrap();
        assert_eq!((tick, left), (5_100, Duration::from_nanos(334)));
        assert_eq!(asks.next_tick(0), None, "it is the other processor's");
        for sleeps in [Some(left), Some(2 * left), None] {
            asks.words[FIRST + 1].store(0, Ordering::SeqCst);
            assert!(asks.sleeps(sleeps, Some(tick)));
            assert_eq!(asks.words[0].load(Ordering::SeqCst), 5_100);
            asks.words[FIRST + 1].store(5_100, Ordering::SeqCst);
            assert!(asks.sleeps(sleeps, Some(tick)), "the word is no earlier");
        }
        // Something else is due before it.
        asks.words[FIRST + 1].store(0, Ordering::SeqCst);
        assert!(asks.sleeps(Some(Duration::from_nanos(100)), Some(tick)));
        assert_eq!(asks.words[0].load(Ordering::SeqCst), 5_030);
        // The thread ran late, for less than a tick, for one, and for some.
        for (over, next) in [
            (5_000, 6_000),
            (4_001, 5_001),
            (4_000, 6_000),
            (1_700, 5_700),
        ] {
            said.store(over, Ordering::SeqCst);
            assert_eq!(asks.next_tick(1).unwrap().0, next);
        }
        // No number that a word may hold does more.
        for (tick, next) in [(u64::MAX, 1), (1, u64::MAX), (u64::MAX, u64::MAX)] {
            asks.words[TICK].store(tick, Ordering::SeqCst);
            said.store(next, Ordering::SeqCst);
            assert_eq!(asks.next_tick(1), None);
        }
    }

    #[test]
    fn x_nfr2_without_a_counter_a_processor_still_says_that_it_wants_no_time_and_that_it_sleeps() {
        let memory = Arc::new(Pool::create(dsx_memory::VIEW).unwrap());
        let words = Words::first_in(&memory, 0..memory.len(), Asks::count(2)).unwrap();
        let asks = Asks::new(words, None);
        asks.words[FIRST + 1].store(NONE, Ordering::SeqCst);
        assert!(asks.sleeps(Some(Duration::from_nanos(1_000)), None));
        assert_eq!(taken(&asks), [(1, Ask::Nothing)]);
        assert_eq!(asks.next_tick(1), None);
        asks.sleeper(1, true);
        assert_eq!(asks.words[FIRST + 2 * 2 + 1].load(Ordering::SeqCst), 1);
    }
}
