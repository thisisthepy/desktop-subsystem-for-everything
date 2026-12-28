//! Memory that runs short again and again, for a build made to be measured or tested.
//!
//! What the kernel gives back when Windows says that memory is short is done once for each shortage, and a
//! computer may have none for days. With the file [`FILE`] beside the kernel's program the kernel is told so
//! as often as the file says, whatever the computer has. The product has none of this.
//!
//! The file has how many milliseconds memory is short and then how many it is plentiful: `50 150`. Each
//! shortage goes the way of a real one, but for the guest's own watches: Android ends apps when they say that
//! programs stall, and would do that all the time.
//!
//! With `older` as a third word a page of the kernel's records of its pages that is given back does not read as
//! zeros or as it was last, but as it was at some shortage before. Windows says that what is in discarded memory
//! is undefined. A page that it wrote to its paging file earlier and that changed since may read as that then.
//! Free pages of less than 64 KiB together that were given back have a pattern in every word.
//!
//! With `told` in its place a program's process lets go of the kernel's pieces that went by itself, and the kernel's
//! process waits for that. It takes them out of the other process from outside otherwise, whatever the kernel's code
//! does there meanwhile. A fault that is there one way and not the other is of that.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use dsx_memory::{Pool, Window, PAGE, VIEW};
use windows_sys::Win32::System::ProcessStatus::{
    K32QueryWorkingSetEx, PSAPI_WORKING_SET_EX_INFORMATION,
};
use windows_sys::Win32::System::Threading::GetCurrentProcess;

const FILE: &str = "pressure-trial.txt";
const WORDS: usize = PAGE as usize / 8;

/// What the file asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Trial {
    short: Duration,
    plentiful: Duration,
    older: bool,
    told: bool,
}

impl Trial {
    fn of(said: &str) -> Option<Self> {
        let mut words = said.split_whitespace();
        let mut time = || {
            let time = words.next()?.parse().ok().map(Duration::from_millis)?;
            (!time.is_zero()).then_some(time)
        };
        let (short, plentiful) = (time()?, time()?);
        let (older, told) = match words.next() {
            None => (false, false),
            Some("older") => (true, false),
            Some("told") => (false, true),
            Some(_) => return None,
        };
        let more = words.next().is_some();
        (!more).then_some(Self {
            short,
            plentiful,
            older,
            told,
        })
    }

    fn asked() -> Option<Self> {
        let beside = std::env::current_exe().map(|own| own.with_file_name(FILE));
        let said = std::fs::read_to_string(beside.ok()?).ok()?;
        let trial = Self::of(&said);
        if trial.is_none() {
            eprintln!("{FILE}: {said:?} is not how long memory is short and plentiful, in ms");
        }
        trial
    }
}

/// Tells of the shortages until it goes.
pub(super) struct Shortages {
    over: Arc<(Mutex<bool>, Condvar)>,
    tells: Option<std::thread::JoinHandle<()>>,
}

impl Shortages {
    /// `began` is what is called as one begins. `None` where nobody asked for any.
    pub(super) fn start(began: impl Fn() + Send + 'static) -> Option<Self> {
        let trial = Trial::asked()?;
        eprintln!("pressure: told that memory is short as {trial:?} has it");
        if trial.older {
            OLDER.store(true, Ordering::Release);
        }
        if trial.told {
            TOLD.store(true, Ordering::Release);
        }
        let over = Arc::new((Mutex::new(false), Condvar::new()));
        let ends = over.clone();
        let tells = std::thread::Builder::new()
            .name("memory short again".into())
            .spawn(move || tell(trial, &ends, began))
            .ok()?;
        Some(Self {
            over,
            tells: Some(tells),
        })
    }
}

impl Drop for Shortages {
    fn drop(&mut self) {
        *locked(&self.over.0) = true;
        self.over.1.notify_all();
        if let Some(tells) = self.tells.take() {
            let _ = tells.join();
        }
    }
}

fn locked<T>(it: &Mutex<T>) -> MutexGuard<'_, T> {
    it.lock().unwrap_or_else(PoisonError::into_inner)
}

fn tell(trial: Trial, over: &(Mutex<bool>, Condvar), began: impl Fn()) {
    let passes = |time| {
        let waited = over
            .1
            .wait_timeout_while(locked(&over.0), time, |over| !*over);
        !*waited.unwrap_or_else(PoisonError::into_inner).0
    };
    let (mut times, mut keeping) = (0u64, Duration::ZERO);
    while passes(trial.plentiful) {
        if trial.older {
            let since = Instant::now();
            keep();
            keeping += since.elapsed();
        }
        times += 1;
        began();
        crate::start::memory_low(true);
        let goes_on = passes(trial.short);
        crate::start::memory_low(false);
        if times % 64 == 0 || !goes_on {
            eprintln!(
                "pressure: told {times} times that memory is short; {} pages of records read as they \
                 were earlier, which took {} ms to keep",
                PUT.load(Ordering::Relaxed),
                keeping.as_millis()
            );
        }
        if !goes_on {
            return;
        }
    }
}

/// Whether a program's process is to let go of the kernel's pieces by itself.
static TOLD: AtomicBool = AtomicBool::new(false);

/// What [`TOLD`] says.
pub fn pieces_are_told() -> bool {
    TOLD.load(Ordering::Acquire)
}

/// Whether pages of records are to read as they were earlier.
static OLDER: AtomicBool = AtomicBool::new(false);
/// How many did.
static PUT: AtomicU64 = AtomicU64::new(0);
/// The window's own memory: where it begins and ends in this process.
static OWN: Mutex<(u64, u64)> = Mutex::new((0, 0));
/// Each page of it as it was at the last shortage, by its address.
static KEPT: Mutex<Option<HashMap<u64, Box<[u64; WORDS]>>>> = Mutex::new(None);

/// The kernel's records are in the `len` bytes from byte `at` of `window`.
pub(crate) fn records_are(window: &Window, at: u64, len: u64) {
    let from = window.address() as u64 + at;
    *locked(&OWN) = (from, from + len);
}

/// Keeps what is in each page of the records that this process has in memory now.
fn keep() {
    const AT_ONCE: u64 = 4096;
    let (from, end) = *locked(&OWN);
    let mut kept = locked(&KEPT);
    let kept = kept.get_or_insert_default();
    for first in (from..end).step_by((AT_ONCE * PAGE) as usize) {
        let mut pages: Vec<_> = (first..end.min(first + AT_ONCE * PAGE))
            .step_by(PAGE as usize)
            .map(|page| PSAPI_WORKING_SET_EX_INFORMATION {
                VirtualAddress: page as *mut _,
                // SAFETY: plain bits, which the call writes.
                VirtualAttributes: unsafe { std::mem::zeroed() },
            })
            .collect();
        // SAFETY: room of the size that is said.
        let told = unsafe {
            K32QueryWorkingSetEx(
                GetCurrentProcess(),
                pages.as_mut_ptr().cast(),
                std::mem::size_of_val(&pages[..]) as u32,
            )
        };
        if told == 0 {
            return;
        }
        for page in pages {
            // The lowest bit says that the page is there.
            // SAFETY: both views of the union are the same word.
            if unsafe { page.VirtualAttributes.Flags } & 1 == 0 {
                continue;
            }
            let words = page.VirtualAddress as *const AtomicU64;
            let copy = kept
                .entry(words as u64)
                .or_insert_with(|| Box::new([0; WORDS]));
            for (at, word) in copy.iter_mut().enumerate() {
                // SAFETY: the page was there, and the window's own memory stays while the kernel runs. The
                // kernel writes there meanwhile.
                *word = unsafe { &*words.add(at) }.load(Ordering::Relaxed);
            }
        }
    }
}

/// The `len` bytes from `address`, whole pages of the records, were given back: each reads as it was at an
/// earlier shortage, if it was there then. Nobody looks at them before this returns.
pub(crate) fn given_back(address: u64, len: u64) {
    if !OLDER.load(Ordering::Acquire) {
        return;
    }
    // The kernel may have a spinlock of its own, and a pass of `keep` takes tens of ms: what goes meanwhile stays as
    // the host left it.
    let mut kept = match KEPT.try_lock() {
        Ok(kept) => kept,
        Err(std::sync::TryLockError::Poisoned(held)) => held.into_inner(),
        Err(std::sync::TryLockError::WouldBlock) => return,
    };
    let Some(kept) = kept.as_mut() else { return };
    for page in (address..address + len).step_by(PAGE as usize) {
        let Some(copy) = kept.remove(&page) else {
            continue;
        };
        for (at, word) in copy.iter().enumerate() {
            // SAFETY: as in `keep`: the memory stays when it is given back.
            unsafe { &*(page as *const AtomicU64).add(at) }.store(*word, Ordering::Relaxed);
        }
        PUT.fetch_add(1, Ordering::Relaxed);
    }
}

/// The `len` bytes from byte `at` of the kernel's memory were given back. Those of a part of it that is there
/// still are of any contents then, and with `older` they are of some that nothing can go by.
pub(crate) fn memory_given_back(memory: &Pool, at: u64, len: u64) {
    if !OLDER.load(Ordering::Acquire) || memory.piece(at).is_none() {
        return;
    }
    // A run of less than a piece is in one: what is given back is a block of the allocator's.
    if len >= VIEW {
        return;
    }
    for word in (at..at + len).step_by(8) {
        // SAFETY: the kernel's memory, whose piece is there, and nobody uses it before this returns.
        unsafe { &*memory.address(word).cast::<AtomicU64>() }
            .store(0x5a5a_5a5a_5a5a_5a5a, Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nfr2_what_the_file_says_is_how_often_memory_is_short() {
        let of = |short, plentiful, older, told| {
            Some(Trial {
                short: Duration::from_millis(short),
                plentiful: Duration::from_millis(plentiful),
                older,
                told,
            })
        };
        assert_eq!(Trial::of("50 150\r\n"), of(50, 150, false, false));
        assert_eq!(Trial::of("5 20 older"), of(5, 20, true, false));
        assert_eq!(Trial::of("20 30 told"), of(20, 30, false, true));
        for wrong in ["", "50", "0 50", "50 0", "50 x", "50 50 new", "5 5 older 5"] {
            assert_eq!(Trial::of(wrong), None, "{wrong:?}");
        }
    }
}
