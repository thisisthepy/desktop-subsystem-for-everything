//! A channel's shared memory and its two wake-ups on macOS: a shared memory object that both
//! processes map, with a word at its end for each side that can sleep.

use super::{Side, Slot, Woken};
use crate::shared::{self, Mapping};
use std::io::Result;
use std::sync::atomic::{AtomicI32, AtomicU32, Ordering};
use std::time::{Duration, Instant};

const LEN: usize = crate::pass::CHANNEL_LEN;
/// Where the two sides' wake-ups are, behind the slot.
const KERNEL: usize = LEN - 8;
const CALLER: usize = LEN - 4;
const _: () = assert!(std::mem::size_of::<Slot>() <= KERNEL);

/// The host's clock, which both processes of a channel read alike, in nanoseconds.
pub(crate) fn now() -> u64 {
    let mut now = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: the call writes one time.
    unsafe { libc::clock_gettime(libc::CLOCK_UPTIME_RAW, &mut now) };
    now.tv_sec as u64 * 1_000_000_000 + now.tv_nsec as u64
}

/// The host's number of the calling thread.
#[cfg(feature = "counts")]
pub(crate) fn thread() -> u64 {
    let mut number = 0;
    // SAFETY: the call writes one number; 0 stands for the calling thread.
    unsafe { libc::pthread_threadid_np(0, &mut number) };
    number
}

/// The host's processor that the calling thread is on.
#[cfg(feature = "counts")]
pub(crate) fn beside(_processor: usize) -> Option<usize> {
    None
}

#[cfg(feature = "counts")]
pub(crate) fn processor() -> usize {
    let mut processor = 0;
    // SAFETY: the call writes one number.
    unsafe { libc::pthread_cpu_number_np(&mut processor) };
    processor
}

/// Whether one call of the host's wakes the other side and has this one sleep. A wait on an address has
/// no such call: a wake and a wait are two.
pub(crate) const HANDS_OVER: bool = false;

/// Whether the kernel lets a thread go while its code runs ([`super::Channel::let_go`]).
pub(crate) const LETS_GO: bool = false;

/// The nanoseconds the calling thread has run until now, which [`super::Channel::let_go`] has
/// counted. On this host a processor of the kernel's stays with a thread while the thread's code
/// runs, and only one whose process is to make something for the kernel is let go.
pub(crate) fn used() -> u64 {
    let mut now = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: the call writes one time.
    unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &mut now) };
    now.tv_sec as u64 * 1_000_000_000 + now.tv_nsec as u64
}

/// [`used`], as the host shares it out between the thread's own code and the host's kernel.
pub(crate) fn parts() -> [u64; 2] {
    // SAFETY: zeros are a valid record, which the call fills.
    let mut about: libc::thread_basic_info = unsafe { std::mem::zeroed() };
    let mut count = libc::THREAD_BASIC_INFO_COUNT;
    // SAFETY: the record has room for `count` words. The thread's port is the C library's own,
    // which this only borrows.
    unsafe {
        libc::thread_info(
            libc::pthread_mach_thread_np(libc::pthread_self()),
            libc::THREAD_BASIC_INFO as _,
            std::ptr::from_mut(&mut about).cast(),
            &mut count,
        )
    };
    [about.user_time, about.system_time]
        .map(|time| time.seconds as u64 * 1_000_000_000 + time.microseconds as u64 * 1_000)
}

pub(crate) struct Shared {
    memory: Mapping,
    /// The process's bell, which this side rings when it asks while the kernel let its thread go:
    /// the end of a pipe, which carries no descriptors. -1 for none.
    bell: AtomicI32,
}

impl Shared {
    pub(crate) fn create() -> Result<Self> {
        Ok(Self {
            memory: Mapping::create(LEN)?,
            bell: AtomicI32::new(-1),
        })
    }

    /// # Safety
    ///
    /// The first handle is this process's own descriptor of a channel's memory, in the order
    /// [`Shared::handles`] gives. The result owns it.
    pub(crate) unsafe fn open(handles: [usize; 3]) -> Result<Self> {
        Ok(Self {
            // SAFETY: by the caller's contract.
            memory: unsafe { Mapping::open(handles[0] as i32, LEN)? },
            bell: AtomicI32::new(-1),
        })
    }

    pub(crate) fn handles(&self) -> [usize; 3] {
        [self.memory.fd() as usize, 0, 0]
    }

    pub(crate) fn slot(&self) -> &Slot {
        // SAFETY: every field of `Slot` is an atomic, and it fits at the start of the mapping.
        unsafe { self.memory.at(0) }
    }

    fn word(&self, side: Side) -> &AtomicU32 {
        let at = match side {
            Side::Kernel => KERNEL,
            Side::Caller => CALLER,
        };
        // SAFETY: an atomic word, aligned, behind the slot.
        unsafe { self.memory.at(at) }
    }

    /// The time, for how long a side waits awake.
    pub(crate) fn now(&self) -> Instant {
        Instant::now()
    }

    pub(crate) fn wake(&self, side: Side) {
        shared::wake(self.word(side));
    }

    pub(crate) fn ring(&self) {
        let bell = self.bell.load(Ordering::Relaxed);
        if bell < 0 {
            return;
        }
        // One byte. A pipe that is full already wakes whoever hears it as well.
        // SAFETY: the byte lives for the call; the descriptor is open while `self` is used.
        unsafe { libc::write(bell, [0u8].as_ptr().cast(), 1) };
    }

    pub(crate) fn rings(&self, bell: usize) {
        self.bell.store(bell as i32, Ordering::Relaxed);
    }

    /// The thread that asked changes its process's memory itself here.
    pub(crate) fn wake_mapper(&self) -> bool {
        false
    }

    /// No thread of the process has descriptors of the guest's here.
    pub(crate) fn wake_leader(&self) {}

    /// [`Shared::wake`] of the other side, and then [`Shared::sleep`] as `side`.
    pub(crate) fn hand_over(&self, side: Side, most: Option<Duration>) -> bool {
        self.wake(side.other());
        self.sleep(side, most)
    }

    /// As [`Shared::sleep`]. No thread of the guest's carries a processor of the kernel's on this host, so
    /// nobody has anything beside its own word to sleep on.
    pub(crate) fn sleep_beside(&self, side: Side, _beside: usize, most: Option<Duration>) -> Woken {
        match self.sleep(side, most) {
            true => Woken::Itself,
            false => Woken::Late,
        }
    }

    /// Sleeps until `side` is woken, or for `most` if that is shorter. Returns whether it was
    /// woken.
    pub(crate) fn sleep(&self, side: Side, most: Option<Duration>) -> bool {
        shared::sleep(self.word(side), most)
    }
}
