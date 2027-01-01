//! A channel's shared memory and its two wake-ups on Windows: a section of the paging file
//! that both processes map, and one auto-reset event for each side that can sleep.

use super::{Side, Slot, Woken};
use std::io::{Error, Result};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::{
    CloseHandle, FILETIME, HANDLE, INVALID_HANDLE_VALUE, WAIT_FAILED, WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use windows_sys::Win32::System::Memory::{
    CreateFileMappingW, MapViewOfFile, UnmapViewOfFile, FILE_MAP_READ, FILE_MAP_WRITE,
    MEMORY_MAPPED_VIEW_ADDRESS, PAGE_READWRITE,
};
use windows_sys::Win32::System::Threading::{
    CreateEventW, GetCurrentThread, GetThreadTimes, SetEvent, SignalObjectAndWait,
    WaitForMultipleObjects, WaitForSingleObject, INFINITE,
};

const LEN: usize = crate::pass::CHANNEL_LEN;
const _: () = assert!(std::mem::size_of::<Slot>() <= LEN);

/// The host's clock, which both processes of a channel read alike, in nanoseconds.
pub(crate) fn now() -> u64 {
    use windows_sys::Win32::System::Performance::{
        QueryPerformanceCounter, QueryPerformanceFrequency,
    };
    static RATE: std::sync::OnceLock<i64> = std::sync::OnceLock::new();
    let rate = *RATE.get_or_init(|| {
        let mut rate = 0;
        // SAFETY: the call writes one number; it does not fail on any Windows this runs on.
        unsafe { QueryPerformanceFrequency(&mut rate) };
        rate
    });
    let mut counts = 0;
    // SAFETY: as above.
    unsafe { QueryPerformanceCounter(&mut counts) };
    // Ten million counts a second is what Windows has on nearly every computer.
    match rate {
        10_000_000 => counts as u64 * 100,
        _ => (counts as u128 * 1_000_000_000 / rate as u128) as u64,
    }
}

/// The host's number of the calling thread.
#[cfg(feature = "counts")]
pub(crate) fn thread() -> u64 {
    // SAFETY: a plain question.
    u64::from(unsafe { windows_sys::Win32::System::Threading::GetCurrentThreadId() })
}

/// The host's processor that the calling thread is on, in its group.
#[cfg(feature = "counts")]
pub(crate) fn processor() -> usize {
    // SAFETY: a plain question.
    unsafe { windows_sys::Win32::System::Threading::GetCurrentProcessorNumber() as usize }
}

/// The other processor of the core that `processor` is a half of, where it is one.
#[cfg(feature = "counts")]
pub(crate) fn beside(processor: usize) -> Option<usize> {
    use windows_sys::Win32::System::SystemInformation::{
        GetSystemCpuSetInformation, SYSTEM_CPU_SET_INFORMATION,
    };
    static CORES: std::sync::OnceLock<Vec<(usize, u8)>> = std::sync::OnceLock::new();
    let cores = CORES.get_or_init(|| {
        let mut sets = vec![SYSTEM_CPU_SET_INFORMATION::default(); 64];
        let mut length = 0;
        // SAFETY: the call is told how long the buffer is. No process is named.
        let read = unsafe {
            let room = std::mem::size_of_val(&sets[..]) as u32;
            GetSystemCpuSetInformation(
                sets.as_mut_ptr(),
                room,
                &mut length,
                std::ptr::null_mut(),
                0,
            )
        };
        let one = size_of::<SYSTEM_CPU_SET_INFORMATION>();
        sets.truncate(if read == 0 { 0 } else { length as usize / one });
        (sets.iter())
            // SAFETY: the system knows no other kind of entry, and wrote each.
            .map(|set| unsafe { set.Anonymous.CpuSet })
            .map(|set| (usize::from(set.LogicalProcessorIndex), set.CoreIndex))
            .collect()
    });
    let own = cores.iter().find(|one| one.0 == processor)?.1;
    (cores.iter())
        .find(|one| one.1 == own && one.0 != processor)
        .map(|one| one.0)
}

/// Whether one call of the host's wakes the other side and has this one sleep ([`Shared::hand_over`]).
/// The host gives the woken thread the processor that the other one leaves, or another at once, and none
/// of the two waits awake for the other.
pub(crate) const HANDS_OVER: bool = true;

/// Whether the kernel lets a thread go while its code runs ([`super::Channel::let_go`]).
pub(crate) const LETS_GO: bool = false;

/// What the host counted as the calling thread's time, in nanoseconds: what
/// [`super::Channel::let_go`] has counted. On this host a processor of the kernel's stays with a
/// thread while the thread's code runs, and only one whose process is to make something for the
/// kernel is let go.
pub(crate) fn used() -> u64 {
    parts().iter().sum()
}

/// [`used`], as the host shares it out between the thread's own code and the host's kernel. It
/// counts by its ticks.
pub(crate) fn parts() -> [u64; 2] {
    let mut times = [FILETIME::default(); 4];
    let [made, ended, host, own] = &mut times;
    // SAFETY: the call writes four times, for the calling thread, which may ask that of itself.
    unsafe { GetThreadTimes(GetCurrentThread(), made, ended, host, own) };
    // In units of 100 ns, in two halves.
    let whole = |time: &FILETIME| {
        ((u64::from(time.dwHighDateTime) << 32) | u64::from(time.dwLowDateTime)) * 100
    };
    [whole(own), whole(host)]
}

pub(crate) struct Shared {
    section: HANDLE,
    view: *mut Slot,
    kernel: HANDLE,
    caller: HANDLE,
    /// The process's bell, an event of its own that this side sets when it asks while the kernel
    /// let its thread go. It is not `kernel`: whoever hears bells would take a wake there from a
    /// thread of the kernel that sleeps. 0 for none.
    bell: AtomicUsize,
}

// SAFETY: the view is only reached through `Slot`'s atomics, and the handles are of kernel
// objects any thread may use.
unsafe impl Send for Shared {}
// SAFETY: as above.
unsafe impl Sync for Shared {}

impl Shared {
    pub(crate) fn create() -> Result<Self> {
        // No names that another program could open, and not inherited: the other process is
        // given handles of its own.
        // SAFETY: the calls take plain values; no attributes and no names are passed.
        let handles = unsafe {
            [
                CreateFileMappingW(
                    INVALID_HANDLE_VALUE,
                    std::ptr::null(),
                    PAGE_READWRITE,
                    0,
                    LEN as u32,
                    std::ptr::null(),
                ),
                CreateEventW(std::ptr::null(), 0, 0, std::ptr::null()),
                CreateEventW(std::ptr::null(), 0, 0, std::ptr::null()),
            ]
        };
        if handles.iter().any(|handle| handle.is_null()) {
            let error = Error::last_os_error();
            for handle in handles {
                if !handle.is_null() {
                    // SAFETY: a handle this function made and nothing else holds.
                    unsafe { CloseHandle(handle) };
                }
            }
            return Err(error);
        }
        // SAFETY: the three handles were made above and are owned by the result.
        unsafe { Self::open(handles.map(|handle| handle as usize)) }
    }

    /// # Safety
    ///
    /// The handles are this process's own: a section of at least `LEN` bytes and two events,
    /// in the order [`Shared::handles`] gives. The result owns them.
    pub(crate) unsafe fn open(handles: [usize; 3]) -> Result<Self> {
        let [section, kernel, caller] = handles.map(|handle| handle as HANDLE);
        // SAFETY: `section` is a section handle by the caller's contract.
        let view = unsafe { MapViewOfFile(section, FILE_MAP_READ | FILE_MAP_WRITE, 0, 0, LEN) };
        if view.Value.is_null() {
            return Err(Error::last_os_error());
        }
        Ok(Self {
            section,
            view: view.Value.cast(),
            kernel,
            caller,
            bell: AtomicUsize::new(0),
        })
    }

    /// The section, which each side reads and writes, the event the kernel sleeps on, which the
    /// other process only sets, and the one that process sleeps on.
    pub(crate) fn handles(&self) -> [usize; 3] {
        [self.section, self.kernel, self.caller].map(|handle| handle as usize)
    }

    pub(crate) fn slot(&self) -> &Slot {
        // SAFETY: the view is mapped, page aligned and `LEN` bytes long for as long as `self`
        // lives, and every field of `Slot` is an atomic, valid for any bytes.
        unsafe { &*self.view }
    }

    fn event(&self, side: Side) -> HANDLE {
        match side {
            Side::Kernel => self.kernel,
            Side::Caller => self.caller,
        }
    }

    /// The time, for how long a side waits awake.
    pub(crate) fn now(&self) -> Instant {
        Instant::now()
    }

    pub(crate) fn wake(&self, side: Side) {
        // SAFETY: the event is open for as long as `self` lives.
        unsafe { SetEvent(self.event(side)) };
    }

    pub(crate) fn ring(&self) {
        let bell = self.bell.load(Ordering::Relaxed);
        if bell != 0 {
            // SAFETY: the event is open while `self` is used.
            unsafe { SetEvent(bell as HANDLE) };
        }
    }

    pub(crate) fn rings(&self, bell: usize) {
        self.bell.store(bell, Ordering::Relaxed);
    }

    /// The thread that asked changes its process's memory itself here.
    pub(crate) fn wake_mapper(&self) -> bool {
        false
    }

    /// No thread of the process has descriptors of the guest's here.
    pub(crate) fn wake_leader(&self) {}

    /// Sleeps until `side` is woken, or for `most` if that is shorter. Returns whether it was
    /// woken.
    pub(crate) fn sleep(&self, side: Side, most: Option<Duration>) -> bool {
        let most = most.map_or(INFINITE, |most| most.as_millis() as u32);
        // SAFETY: the event is open for as long as `self` lives.
        let ended = unsafe { WaitForSingleObject(self.event(side), most) };
        ended != WAIT_TIMEOUT
    }

    /// As [`Shared::sleep`], which the event `beside` ends as well.
    pub(crate) fn sleep_beside(&self, side: Side, beside: usize, most: Option<Duration>) -> Woken {
        const BESIDE: u32 = WAIT_OBJECT_0 + 1;
        let most = most.map_or(INFINITE, |most| most.as_millis() as u32);
        // Of two that are set the first is taken, and the other stays set.
        let both = [self.event(side), beside as HANDLE];
        // SAFETY: the first event is open for as long as `self` lives, and the other one is this process's.
        match unsafe { WaitForMultipleObjects(2, both.as_ptr(), 0, most) } {
            BESIDE => Woken::Beside,
            WAIT_TIMEOUT => Woken::Late,
            // Nobody slept: whoever took this for a wake would wait again at once, and never sleep.
            WAIT_FAILED => Woken::Refused,
            _ => Woken::Itself,
        }
    }

    /// [`Shared::wake`] of the other side and [`Shared::sleep`] as `side`, in one call. A wake that comes
    /// before this side sleeps is kept in its event, as one that comes before [`Shared::sleep`].
    pub(crate) fn hand_over(&self, side: Side, most: Option<Duration>) -> bool {
        let [other, own] = [side.other(), side].map(|side| self.event(side));
        let time = most.map_or(INFINITE, |most| most.as_millis() as u32);
        // SAFETY: both events are open for as long as `self` lives.
        match unsafe { SignalObjectAndWait(other, own, time, 0) } {
            WAIT_TIMEOUT => false,
            WAIT_FAILED => {
                // Whether the other side was woken is not said. Once too often changes nothing.
                self.wake(side.other());
                self.sleep(side, most)
            }
            _ => true,
        }
    }
}

impl Drop for Shared {
    fn drop(&mut self) {
        // SAFETY: the view and the handles are this value's own.
        unsafe {
            UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS {
                Value: self.view.cast(),
            });
            CloseHandle(self.section);
            CloseHandle(self.kernel);
            CloseHandle(self.caller);
        }
    }
}
