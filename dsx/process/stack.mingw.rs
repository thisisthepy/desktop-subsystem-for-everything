//! What a host thread's stack keeps of the computer's memory.
//!
//! Windows gives a stack a page once it is touched, and never takes one back while the thread
//! lives. What a thread needed once, to begin or to make a partition, stays for as long as it
//! waits, and most threads of a guest wait for good.
//!
//! The thread does not take them back itself. The host's calls would run on the stack they take
//! pages from, and how deep they go there is Windows's own matter and differs between its versions:
//! `DiscardVirtualMemory` has had more than a page for itself. Another thread does it while this
//! one is stopped. The stack pointer of a stopped thread says exactly what is in use, whatever the
//! thread was in, and nothing is put on its stack until it goes on.

use std::os::windows::io::{AsRawHandle, BorrowedHandle, OwnedHandle};
use windows_sys::Win32::Foundation::{GetLastError, HANDLE};
use windows_sys::Win32::System::Diagnostics::Debug::{GetThreadContext, CONTEXT};
use windows_sys::Win32::System::Memory::{
    DiscardVirtualMemory, VirtualQuery, MEMORY_BASIC_INFORMATION, MEM_COMMIT, PAGE_READWRITE,
};
use windows_sys::Win32::System::Threading::{
    GetCurrentThread, GetCurrentThreadStackLimits, ResumeThread, SuspendThread,
};

const PAGE: usize = 4 << 10;

/// The stack of the thread that takes the pages back. It is there for as long as that takes.
const OTHERS_STACK: usize = 64 << 10;

/// A function on ARM64 may use this much below its stack pointer.
#[cfg(target_arch = "aarch64")]
const BELOW: usize = 16;
#[cfg(target_arch = "x86_64")]
const BELOW: usize = 0;

/// The registers have to be 16 bytes aligned for the host to write them.
#[repr(C, align(16))]
struct Context(CONTEXT);

/// Gives the host back the pages of this thread's stack that no function has now. They stay the
/// stack's: one that is used again is a page of any contents, for which the thread faults once,
/// in less than a microsecond. Another thread is made for it, which ends before this returns. When
/// something of it fails the stack stays as it is, which only takes memory.
pub fn give_back() {
    let _ = try_give_back();
}

/// A thread's stack, for as long as somebody may want it wiped ([`wipe`]).
pub struct Whose {
    thread: OwnedHandle,
    low: usize,
}

impl Whose {
    /// The calling thread's.
    pub fn mine() -> std::io::Result<Self> {
        let mut low = 0;
        let mut high = 0;
        // SAFETY: the call writes the two numbers.
        unsafe { GetCurrentThreadStackLimits(&mut low, &mut high) };
        // SAFETY: the handle stands for the calling thread, for as long as this runs.
        let me = unsafe { BorrowedHandle::borrow_raw(GetCurrentThread() as _) };
        let thread = me.try_clone_to_owned()?;
        Ok(Self { thread, low })
    }
}

/// How deep [`clear_ahead`] goes: further than the functions of [`wipe`] and of the wait in it.
const AHEAD: usize = 16 << 10;

/// Overwrites what calls that are over left on the next pages of this thread's stack. The functions that
/// are called next have their places there, and [`wipe`] does not reach into those that wait in it: they
/// need not have written to all of theirs.
#[inline(never)]
pub fn clear_ahead() {
    let mut ahead = std::mem::MaybeUninit::<[u8; AHEAD]>::uninit();
    // SAFETY: it is this function's own, and that long.
    unsafe { ahead.as_mut_ptr().write_bytes(0, 1) };
    // Whoever has the place next is nobody the compiler sees.
    std::hint::black_box(&mut ahead);
}

/// Overwrites what no function has now of this thread's stack and of `others`', each of a thread that is
/// there, with zeros, and gives the host back those pages. What a call that is over left there is
/// nowhere then. Another thread is made for it, as for [`give_back`].
pub fn wipe(others: &[Whose]) -> std::io::Result<()> {
    let mine = Whose::mine()?;
    std::thread::scope(|scope| {
        let other = std::thread::Builder::new().stack_size(OTHERS_STACK);
        let other = other.spawn_scoped(scope, || {
            for whose in others.iter().chain([&mine]) {
                take_back(&whose.thread, whose.low, true)?;
            }
            Ok(())
        })?;
        // Nothing in it panics.
        let done: Result<(), u32> = other.join().unwrap_or(Err(0));
        done.map_err(|number| std::io::Error::from_raw_os_error(number as i32))
    })
}

/// [`give_back`], which says how many bytes the host took, or the number of its error.
pub(super) fn try_give_back() -> Result<usize, u32> {
    let mut low = 0;
    let mut high = 0;
    // SAFETY: the call writes the two numbers.
    unsafe { GetCurrentThreadStackLimits(&mut low, &mut high) };
    // SAFETY: the handle stands for the calling thread, for as long as this runs.
    let me = unsafe { BorrowedHandle::borrow_raw(GetCurrentThread() as _) };
    let number = |error: std::io::Error| error.raw_os_error().unwrap_or(0) as u32;
    let me = me.try_clone_to_owned().map_err(number)?;
    std::thread::scope(|scope| {
        let other = std::thread::Builder::new().stack_size(OTHERS_STACK);
        let other = other.spawn_scoped(scope, || take_back(&me, low, false));
        // Nothing in it panics.
        other.map_err(number)?.join().unwrap_or(Err(0))
    })
}

/// Takes back the pages that `thread`, whose stack begins at `low`, has no use for, and with `wipe`
/// overwrites all that it has no use for before that. It is another
/// thread than this one, and is stopped meanwhile. It may have been stopped while it held a lock or
/// the heap, so nothing here takes one or allocates.
fn take_back(thread: &OwnedHandle, low: usize, wipe: bool) -> Result<usize, u32> {
    let thread: HANDLE = thread.as_raw_handle().cast();
    // SAFETY: zeros are a value of the registers.
    let mut context: Context = Context(unsafe { std::mem::zeroed() });
    context.0.ContextFlags = WANTED;
    // SAFETY: the handle has every right to its thread, which waits for this one.
    if unsafe { SuspendThread(thread) } == u32::MAX {
        // SAFETY: reads this thread's own word.
        return Err(unsafe { GetLastError() });
    }
    // SAFETY: the registers are aligned as the call needs. It waits until the thread has stopped.
    let took = if unsafe { GetThreadContext(thread, &mut context.0) } != 0 {
        // SAFETY: the thread stands at that stack pointer until it is resumed below, and so
        // nothing uses what is under it.
        unsafe {
            let used = pointer(&context.0) - BELOW;
            let end = used & !(PAGE - 1);
            if wipe {
                (end as *mut u8).write_bytes(0, used - end);
            }
            discard(low, end, wipe)
        }
    } else {
        // SAFETY: as above.
        Err(unsafe { GetLastError() })
    };
    // SAFETY: the suspension above is undone.
    unsafe { ResumeThread(thread) };
    took
}

/// Discards the pages from `low` to `end` that a stack had touched, and says how many bytes those are.
/// The host may leave a discarded page as it was: with `wipe` they are zeros before.
///
/// # Safety
///
/// They are pages of a stack, and nothing uses them until this returns.
unsafe fn discard(low: usize, end: usize, wipe: bool) -> Result<usize, u32> {
    let mut there = MEMORY_BASIC_INFORMATION::default();
    let (mut at, mut took) = (low, 0);
    while at < end {
        // SAFETY: the call writes the structure, whose size it is told.
        let told = unsafe { VirtualQuery(at as _, &mut there, size_of_val(&there)) };
        if told == 0 || there.RegionSize == 0 {
            // SAFETY: reads this thread's own word.
            return Err(unsafe { GetLastError() });
        }
        let next = at + there.RegionSize;
        // Below the pages that were used are those that never were, and the one that tells the
        // host that the stack grows.
        if there.State == MEM_COMMIT && there.Protect == PAGE_READWRITE {
            let length = next.min(end) - at;
            if wipe {
                // SAFETY: the pages are committed and can be written, and the caller's contract.
                unsafe { (at as *mut u8).write_bytes(0, length) };
            }
            // SAFETY: the caller's contract.
            match unsafe { DiscardVirtualMemory(at as _, length) } {
                0 => took += length,
                error => return Err(error),
            }
        }
        at = next;
    }
    Ok(took)
}

/// The registers that [`take_back`] reads: those with the stack pointer among them.
#[cfg(target_arch = "x86_64")]
const WANTED: u32 = windows_sys::Win32::System::Diagnostics::Debug::CONTEXT_CONTROL_AMD64;
#[cfg(target_arch = "aarch64")]
const WANTED: u32 = windows_sys::Win32::System::Diagnostics::Debug::CONTEXT_CONTROL_ARM64;

#[cfg(target_arch = "x86_64")]
fn pointer(context: &CONTEXT) -> usize {
    context.Rsp as usize
}
#[cfg(target_arch = "aarch64")]
fn pointer(context: &CONTEXT) -> usize {
    context.Sp as usize
}

/// How many bytes of this thread's stack are in the computer's memory.
#[cfg(test)]
pub fn held() -> usize {
    use windows_sys::Win32::System::ProcessStatus::{
        K32QueryWorkingSetEx, PSAPI_WORKING_SET_EX_INFORMATION,
    };
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    let (mut low, mut high) = (0, 0);
    // SAFETY: the call writes the two numbers.
    unsafe { GetCurrentThreadStackLimits(&mut low, &mut high) };
    let mut pages: Vec<PSAPI_WORKING_SET_EX_INFORMATION> = (low..high)
        .step_by(PAGE)
        .map(|at| PSAPI_WORKING_SET_EX_INFORMATION {
            VirtualAddress: at as _,
            ..Default::default()
        })
        .collect();
    // SAFETY: the call reads the addresses and writes what it knows of each, in the length told.
    let told = unsafe {
        K32QueryWorkingSetEx(
            GetCurrentProcess(),
            pages.as_mut_ptr().cast(),
            size_of_val(&pages[..]) as u32,
        )
    };
    assert_ne!(told, 0);
    // SAFETY: the call wrote flags, of which the lowest says whether the page is there.
    let there = pages
        .iter()
        .filter(|page| unsafe { page.VirtualAttributes.Flags } & 1 != 0);
    there.count() * PAGE
}
