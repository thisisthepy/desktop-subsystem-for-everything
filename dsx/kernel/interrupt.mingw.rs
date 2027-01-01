//! Interrupts on Windows: the processor's thread is suspended, its registers are read and, if
//! it is to take the interrupt, changed, and it is resumed.
//!
//! The thread is suspended only for that. Nothing between the suspension and the resumption
//! takes a lock or allocates, so a thread suspended while it held one is never waited for.

use std::io;
use std::mem;

use windows_sys::Win32::Foundation::{CloseHandle, DuplicateHandle, HANDLE};
use windows_sys::Win32::System::Diagnostics::Debug::{GetThreadContext, SetThreadContext, CONTEXT};
#[cfg(target_arch = "x86_64")]
use windows_sys::Win32::System::Diagnostics::Debug::{
    CONTEXT_CONTROL_AMD64, CONTEXT_INTEGER_AMD64,
};
#[cfg(target_arch = "aarch64")]
use windows_sys::Win32::System::Diagnostics::Debug::{
    CONTEXT_CONTROL_ARM64, CONTEXT_INTEGER_ARM64,
};
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, GetCurrentThread, GetCurrentThreadId, ResumeThread, SuspendThread,
    THREAD_GET_CONTEXT, THREAD_SET_CONTEXT, THREAD_SUSPEND_RESUME,
};

use super::{bring, Frame};

/// Nothing is installed for the whole process on Windows.
pub(super) struct Installed;

impl Installed {
    pub(super) fn new() -> io::Result<Installed> {
        Ok(Installed)
    }
}

/// A processor's thread, which another thread suspends.
pub(super) struct Thread {
    handle: HANDLE,
    id: u32,
}

// SAFETY: the handle is the process's own for the thread, valid until the value is dropped,
// and any thread may use it.
unsafe impl Send for Thread {}

impl Thread {
    /// The calling thread.
    pub(super) fn current() -> Option<Thread> {
        let mut handle: HANDLE = std::ptr::null_mut();
        // SAFETY: the pseudo handles of this process and thread are duplicated into a real
        // handle for the thread, with only what suspending it and its registers need.
        let made = unsafe {
            DuplicateHandle(
                GetCurrentProcess(),
                GetCurrentThread(),
                GetCurrentProcess(),
                &mut handle,
                THREAD_SUSPEND_RESUME | THREAD_GET_CONTEXT | THREAD_SET_CONTEXT,
                0,
                0,
            )
        };
        // SAFETY: no argument.
        let id = unsafe { GetCurrentThreadId() };
        (made != 0).then_some(Thread { handle, id })
    }
}

impl Drop for Thread {
    fn drop(&mut self) {
        // SAFETY: the handle DuplicateHandle made, closed once.
        unsafe { CloseHandle(self.handle) };
    }
}

/// The registers have to be 16 bytes aligned for the system to read and write them.
#[repr(C, align(16))]
struct Context(CONTEXT);

/// Suspends `thread`, brings it to its interrupts if it runs the kernel's code, and resumes it.
pub(super) fn reach(thread: &Thread) {
    // SAFETY: no argument.
    if thread.id == unsafe { GetCurrentThreadId() } {
        // Its own interrupt: it is in the host, and looks at its word on the way back.
        return;
    }
    // SAFETY: the handle has the right to suspend the thread.
    if unsafe { SuspendThread(thread.handle) } == u32::MAX {
        return;
    }
    // SAFETY: zeros are a valid CONTEXT; the flags say which registers are wanted.
    let mut context: Context = Context(unsafe { mem::zeroed() });
    context.0.ContextFlags = WANTED;
    // SAFETY: the thread is suspended, so this waits until it has stopped and reads what it
    // has; the context is aligned as the call needs.
    if unsafe { GetThreadContext(thread.handle, &mut context.0) } != 0 {
        if let Some((at, sp)) = bring(&frame(&context.0)) {
            go_on(&mut context.0, at, sp);
            // SAFETY: the same registers that were read, two of them changed, for a thread
            // that is still suspended.
            unsafe { SetThreadContext(thread.handle, &context.0) };
        }
    }
    // SAFETY: the suspension above is undone.
    unsafe { ResumeThread(thread.handle) };
}

/// Where a thread was, as [`super::stands`] tells it.
pub(super) struct Seen {
    pub(super) at: u64,
    pub(super) frame: u64,
    /// The addresses in this program on the host's own stack, from the innermost on, by their distance from where it
    /// begins. Some may be of calls that are over.
    pub(super) host: [u64; super::TOLD],
}

/// Stops `thread` and says where it is. `None` for the calling thread, which is here.
pub(super) fn stands(thread: &Thread) -> Option<Seen> {
    use windows_sys::Win32::System::Diagnostics::Debug::ReadProcessMemory;
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    // SAFETY: no argument.
    if thread.id == unsafe { GetCurrentThreadId() } {
        return None;
    }
    // SAFETY: the name of none is this program.
    let base = unsafe { GetModuleHandleW(std::ptr::null()) } as u64;
    let code = code_of(base);
    // SAFETY: zeros are a valid CONTEXT; the flags say which registers are wanted.
    let mut context: Context = Context(unsafe { mem::zeroed() });
    context.0.ContextFlags = WANTED;
    let mut stack = [0u64; 1024];
    // SAFETY: the handle has the right to suspend the thread, and it is resumed below. Between the two nothing is
    // allocated and no lock is taken. The words are read as another process's are, so that a stack that is shorter
    // gives an error and no fault.
    let known = unsafe {
        if SuspendThread(thread.handle) == u32::MAX {
            return None;
        }
        let known = GetThreadContext(thread.handle, &mut context.0) != 0;
        if known {
            let sp = frame(&context.0)[super::SP];
            for (page, words) in stack.chunks_mut(128).enumerate() {
                let from = (sp + page as u64 * 1024) as *const _;
                let to = words.as_mut_ptr().cast();
                if ReadProcessMemory(GetCurrentProcess(), from, to, 1024, std::ptr::null_mut()) == 0
                {
                    break;
                }
            }
        }
        ResumeThread(thread.handle);
        known
    };
    if !known {
        return None;
    }
    let mut seen = Seen {
        at: context_at(&context.0),
        frame: context_frame(&context.0),
        host: [0; super::TOLD],
    };
    let ours = stack.iter().filter_map(|&word| {
        let from = word.checked_sub(base)?;
        code.contains(&from).then_some(from)
    });
    for (to, from) in seen.host.iter_mut().zip(ours) {
        *to = from;
    }
    Some(seen)
}

/// Where the code of the program at `base` is, from there on, as the program's own header says.
fn code_of(base: u64) -> std::ops::Range<u64> {
    // The optional header is behind a mark of 4 bytes and the file's header of 20.
    const HEADER: u64 = 24;
    // SAFETY: a program's headers are at its beginning for as long as it runs, and these are at multiples of 4.
    let read = |at: u64| u64::from(unsafe { std::ptr::read((base + at) as *const u32) });
    let header = read(0x3C) + HEADER;
    let (length, from) = (read(header + 4), read(header + 20));
    from..from + length
}

#[cfg(target_arch = "x86_64")]
fn context_at(c: &CONTEXT) -> u64 {
    c.Rip
}
#[cfg(target_arch = "x86_64")]
fn context_frame(c: &CONTEXT) -> u64 {
    c.Rbp
}
#[cfg(target_arch = "aarch64")]
fn context_at(c: &CONTEXT) -> u64 {
    c.Pc
}
#[cfg(target_arch = "aarch64")]
fn context_frame(c: &CONTEXT) -> u64 {
    // SAFETY: both views of the union are the 31 general registers, as words.
    unsafe { c.Anonymous.X[29] }
}

/// The registers [`reach`] reads and writes: the control and the integer ones.
#[cfg(target_arch = "x86_64")]
const WANTED: u32 = CONTEXT_CONTROL_AMD64 | CONTEXT_INTEGER_AMD64;
#[cfg(target_arch = "aarch64")]
const WANTED: u32 = CONTEXT_CONTROL_ARM64 | CONTEXT_INTEGER_ARM64;

/// The registers of a stopped thread, in the order of the kernel's `struct pt_regs`.
#[cfg(target_arch = "x86_64")]
pub(crate) fn frame(c: &CONTEXT) -> Frame {
    [
        c.R15,
        c.R14,
        c.R13,
        c.R12,
        c.Rbp,
        c.Rbx,
        c.R11,
        c.R10,
        c.R9,
        c.R8,
        c.Rax,
        c.Rcx,
        c.Rdx,
        c.Rsi,
        c.Rdi,
        u64::MAX,
        c.Rip,
        u64::from(c.SegCs),
        u64::from(c.EFlags),
        c.Rsp,
        u64::from(c.SegSs),
    ]
}

#[cfg(target_arch = "aarch64")]
pub(crate) fn frame(c: &CONTEXT) -> Frame {
    let mut frame = [0; super::FRAME];
    // SAFETY: both views of the union are the 31 general registers, as words.
    frame[..31].copy_from_slice(unsafe { &c.Anonymous.X });
    frame[super::SP] = c.Sp;
    frame[super::PC] = c.Pc;
    frame[super::PSTATE] = u64::from(c.Cpsr);
    frame
}

/// Has the stopped thread go on at `at` with its stack pointer at `sp`.
fn go_on(c: &mut CONTEXT, at: u64, sp: u64) {
    #[cfg(target_arch = "x86_64")]
    {
        c.Rip = at;
        c.Rsp = sp;
    }
    #[cfg(target_arch = "aarch64")]
    {
        c.Pc = at;
        c.Sp = sp;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::mpsc::channel;

    /// A report of a processor that stands still says where its thread is, on a stack as large as that is, and the
    /// thread goes on.
    #[test]
    fn nfr5_a_thread_is_found_in_the_code_that_it_runs() {
        static TURNS: AtomicU64 = AtomicU64::new(0);
        static OVER: AtomicU64 = AtomicU64::new(0);
        #[inline(never)]
        fn turns() {
            while OVER.load(Ordering::SeqCst) == 0 {
                TURNS.fetch_add(1, Ordering::SeqCst);
            }
        }
        assert!(
            stands(&Thread::current().unwrap()).is_none(),
            "it asks itself"
        );
        let (says, said) = channel();
        std::thread::scope(|scope| {
            scope.spawn(move || {
                says.send(Thread::current().unwrap()).unwrap();
                turns();
            });
            let thread = said.recv().unwrap();
            for _ in 0..100 {
                let seen = stands(&thread).unwrap();
                assert_ne!(seen.at, 0);
                assert_ne!(seen.host[0], 0, "nobody called it");
                let before = TURNS.load(Ordering::SeqCst);
                while TURNS.load(Ordering::SeqCst) == before {
                    std::thread::yield_now();
                }
            }
            OVER.store(1, Ordering::SeqCst);
        });
    }
}
