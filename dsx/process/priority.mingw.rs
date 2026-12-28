//! Priorities on Windows: a process's class, whether it runs in the efficiency mode Task Manager
//! shows (EcoQoS), and how soon its memory is taken back.
//!
//! A processor that every other program wants never comes to a thread of a low class, and the kernel
//! waits for a guest process now and then: to apply a change of its address space, or to come out
//! of its code. The threads that do that run ahead of their process's class, and at full speed, for as
//! long as it takes ([`Ahead`]).

#[cfg(feature = "settle-dump")]
#[path = "fast.mingw.rs"]
mod fast;

use super::Level;
use std::io::{Error, Result};
use std::os::windows::io::{AsRawHandle, BorrowedHandle};
use windows_sys::Win32::Foundation::{HANDLE, WAIT_OBJECT_0};
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, GetCurrentThread, GetPriorityClass, ProcessMemoryPriority,
    ProcessPowerThrottling, SetPriorityClass, SetProcessInformation, SetThreadInformation,
    SetThreadPriority, ThreadPowerThrottling, WaitForSingleObject, ABOVE_NORMAL_PRIORITY_CLASS,
    BELOW_NORMAL_PRIORITY_CLASS, IDLE_PRIORITY_CLASS, MEMORY_PRIORITY, MEMORY_PRIORITY_INFORMATION,
    MEMORY_PRIORITY_NORMAL, MEMORY_PRIORITY_VERY_LOW, NORMAL_PRIORITY_CLASS,
    PROCESS_CREATION_FLAGS, PROCESS_POWER_THROTTLING_CURRENT_VERSION,
    PROCESS_POWER_THROTTLING_EXECUTION_SPEED, PROCESS_POWER_THROTTLING_STATE,
    THREAD_POWER_THROTTLING_CURRENT_VERSION, THREAD_POWER_THROTTLING_EXECUTION_SPEED,
    THREAD_POWER_THROTTLING_STATE, THREAD_PRIORITY_NORMAL, THREAD_PRIORITY_TIME_CRITICAL,
};

fn check(done: i32) -> Result<()> {
    match done {
        0 => Err(Error::last_os_error()),
        _ => Ok(()),
    }
}

/// Gives the process of `handle` what `level` stands for.
pub(crate) fn give(process: BorrowedHandle<'_>, level: Level) -> Result<()> {
    set(process.as_raw_handle() as HANDLE, level)
}

/// [`give`] for the process that calls it.
pub(crate) fn own(level: Level) -> Result<()> {
    // SAFETY: a plain call with no arguments.
    set(unsafe { GetCurrentProcess() }, level)
}

/// The class and the memory priority `level` stands for.
fn wanted(level: Level) -> (PROCESS_CREATION_FLAGS, MEMORY_PRIORITY) {
    match level {
        Level::Raised => (ABOVE_NORMAL_PRIORITY_CLASS, MEMORY_PRIORITY_NORMAL),
        Level::Usual => (NORMAL_PRIORITY_CLASS, MEMORY_PRIORITY_NORMAL),
        Level::Low => (BELOW_NORMAL_PRIORITY_CLASS, MEMORY_PRIORITY_NORMAL),
        Level::Lowest => (IDLE_PRIORITY_CLASS, MEMORY_PRIORITY_VERY_LOW),
    }
}

/// What the host is told of the speed of a process. It is always told: of one that says nothing
/// and shows no window, as those of a service, the host takes it that nobody waits for it, and
/// runs it on slow processors or at a low speed.
fn throttling(level: Level) -> PROCESS_POWER_THROTTLING_STATE {
    PROCESS_POWER_THROTTLING_STATE {
        Version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
        ControlMask: PROCESS_POWER_THROTTLING_EXECUTION_SPEED,
        StateMask: match level.saves_power() {
            false => 0,
            true => PROCESS_POWER_THROTTLING_EXECUTION_SPEED,
        },
    }
}

fn set(process: HANDLE, level: Level) -> Result<()> {
    let (class, memory) = wanted(level);
    let throttling = throttling(level);
    let memory = MEMORY_PRIORITY_INFORMATION {
        MemoryPriority: memory,
    };
    // SAFETY: the caller's handle is open, and each structure is as long as the call is told.
    let done = unsafe {
        check(SetPriorityClass(process, class))
            .and_then(|()| {
                check(SetProcessInformation(
                    process,
                    ProcessPowerThrottling,
                    std::ptr::from_ref(&throttling).cast(),
                    size_of_val(&throttling) as u32,
                ))
            })
            .and_then(|()| {
                check(SetProcessInformation(
                    process,
                    ProcessMemoryPriority,
                    std::ptr::from_ref(&memory).cast(),
                    size_of_val(&memory) as u32,
                ))
            })
    };
    #[cfg(feature = "settle-dump")]
    fast::tell(process, level);
    match done {
        // One that ended meanwhile needs none.
        Err(_) if ended(process) => Ok(()),
        done => done,
    }
}

fn ended(process: HANDLE) -> bool {
    // SAFETY: the handle is open; the call does not wait.
    unsafe { WaitForSingleObject(process, 0) == WAIT_OBJECT_0 }
}

/// Whether this process has a class that another program's work can keep from every processor.
pub(crate) fn low() -> bool {
    // SAFETY: a plain call on this process's own handle.
    let class = unsafe { GetPriorityClass(GetCurrentProcess()) };
    class == BELOW_NORMAL_PRIORITY_CLASS || class == IDLE_PRIORITY_CLASS
}

/// A thread of a low process that runs ahead of its process's class, because the kernel waits for
/// what it does. Until this is dropped, by the thread that made it.
pub(crate) struct Ahead(());

impl Ahead {
    /// The calling thread runs ahead, if its process is a low one.
    pub(crate) fn now() -> Option<Ahead> {
        low().then(|| {
            // SAFETY: this thread's own handle, which is always open.
            unsafe { ahead(GetCurrentThread()) };
            Ahead(())
        })
    }

    /// The calling thread always runs ahead: it only ever does what the kernel waits for.
    pub(crate) fn always() {
        // SAFETY: as in `now`.
        unsafe { ahead(GetCurrentThread()) };
    }

    /// The thread of `thread` runs ahead from now on, if this process is a low one, until it
    /// calls [`Ahead::over`]. Whether it does.
    pub(crate) fn other(thread: BorrowedHandle<'_>) -> bool {
        // SAFETY: the handle is open, and is of a thread of this process.
        low() && unsafe { ahead(thread.as_raw_handle() as HANDLE) }
    }

    /// The calling thread runs as its process does again.
    pub(crate) fn over() {
        // SAFETY: as in `now`.
        unsafe {
            SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_NORMAL);
            say_speed(GetCurrentThread(), 0);
        }
    }
}

/// Has `thread` run before the threads of every other class, and not at the low speed of its
/// process. It only takes longer where the host refuses. Whether it runs before them.
///
/// # Safety
///
/// The handle is open.
unsafe fn ahead(thread: HANDLE) -> bool {
    // SAFETY: the caller's.
    unsafe {
        say_speed(thread, THREAD_POWER_THROTTLING_EXECUTION_SPEED);
        SetThreadPriority(thread, THREAD_PRIORITY_TIME_CRITICAL) != 0
    }
}

/// Says of `thread` itself that it is never slowed (`said` is the speed), or nothing (0), so that
/// what its process has holds for it.
///
/// # Safety
///
/// The handle is open.
unsafe fn say_speed(thread: HANDLE, said: u32) {
    let state = THREAD_POWER_THROTTLING_STATE {
        Version: THREAD_POWER_THROTTLING_CURRENT_VERSION,
        ControlMask: said,
        StateMask: 0,
    };
    // SAFETY: the caller's handle, and a structure as long as the call is told.
    unsafe {
        SetThreadInformation(
            thread,
            ThreadPowerThrottling,
            std::ptr::from_ref(&state).cast(),
            size_of_val(&state) as u32,
        )
    };
}

impl Drop for Ahead {
    fn drop(&mut self) {
        Ahead::over();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nfr10_the_host_is_told_of_every_process_whether_it_is_slowed() {
        const SPEED: u32 = PROCESS_POWER_THROTTLING_EXECUTION_SPEED;
        let told = [Level::Raised, Level::Usual, Level::Low, Level::Lowest].map(|level| {
            let told = throttling(level);
            (told.ControlMask, told.StateMask)
        });
        assert_eq!(
            told,
            [(SPEED, 0), (SPEED, 0), (SPEED, SPEED), (SPEED, SPEED)]
        );
    }

    #[test]
    fn nfr10_only_what_the_user_waits_for_runs_before_other_programs() {
        let classes = [Level::Raised, Level::Usual, Level::Low].map(|level| wanted(level).0);
        assert_eq!(
            classes,
            [
                ABOVE_NORMAL_PRIORITY_CLASS,
                NORMAL_PRIORITY_CLASS,
                BELOW_NORMAL_PRIORITY_CLASS
            ]
        );
    }
}
