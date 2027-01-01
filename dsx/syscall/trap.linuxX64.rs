//! What the trap has of an x86-64 processor: `syscall`, FS and GS, the registers and the XSAVE area
//! of a signal's frame, and the processor's exceptions as the host's kernel tells a handler.

use super::{Trapped, Waiting};
use crate::channel::{Call, Frame, Request};
use crate::extended::Layout;
use crate::own_call::own;
use crate::pass::{Processor, MARKED};
use std::arch::{asm, global_asm};
use std::sync::OnceLock;

/// The processor whose calls the trap takes.
pub(super) const THIS: Processor = Processor::X86_64;

/// How many bytes of a guest thread's signal stack the host's kernel may put a frame in: all.
pub(super) const HANDLER_STACK: usize = super::SIGNAL_STACK;

/// Where in a thread's signal stack its [`super::State`] is: at the start.
pub(super) const STATE_AT: u64 = 0;

/// The host's pages of a thread hold no code: the processor steps the guest's where it is.
pub const CODE_AT: Option<u64> = None;

/// What the trap has to know of the processor, found once.
pub(super) struct Host {
    /// The processor writes and reads FS's base itself: no call to the host's kernel is needed.
    fsgsbase: bool,
}

/// The bit of AT_HWCAP2 that says the processor's FS and GS bases may be read and written by
/// user code (`HWCAP2_FSGSBASE`).
const HWCAP2_FSGSBASE: u64 = 1 << 1;

impl Host {
    pub(super) fn new() -> Self {
        // SAFETY: plain values; the call only reads the host's auxiliary vector.
        let fsgsbase = unsafe { libc::getauxval(libc::AT_HWCAP2) } & HWCAP2_FSGSBASE != 0;
        Self { fsgsbase }
    }

    /// The thread's own data as the running code has it: FS's base.
    pub(super) fn thread_pointer(&self) -> u64 {
        fs_base(self.fsgsbase)
    }

    /// # Safety
    ///
    /// Nothing of the host's code that runs after this, up to the next change, uses the thread's
    /// own data unless `base` is the host's.
    pub(super) unsafe fn set_thread_pointer(&self, base: u64) {
        // SAFETY: the caller's contract.
        unsafe { set_fs_base(self.fsgsbase, base) }
    }
}

// Where a handler returns to: `rt_sigreturn`, marked as the filter wants it.
global_asm!(
    ".pushsection .text.dsx_signal_return, \"ax\", @progbits",
    ".hidden dsx_signal_return",
    ".globl dsx_signal_return",
    ".type dsx_signal_return, @function",
    // What unwinds the stack looks at the instruction before a return address.
    "nop",
    "dsx_signal_return:",
    "movabs r9, {marked}",
    "mov eax, 15",
    "syscall",
    ".size dsx_signal_return, . - dsx_signal_return",
    ".popsection",
    marked = const MARKED,
);

// long dsx_copy_own(void *into, u64 from, size_t len)
//
// Copies the process's own memory. 0, or 1 when it cannot be read: `copy_failed` sends the thread to
// the end for that.
global_asm!(
    ".pushsection .text.dsx_copy_own, \"ax\", @progbits",
    ".hidden dsx_copy_own",
    ".hidden dsx_copy_own_at",
    ".hidden dsx_copy_own_over",
    ".hidden dsx_copy_own_failed",
    ".globl dsx_copy_own, dsx_copy_own_at, dsx_copy_own_over, dsx_copy_own_failed",
    ".type dsx_copy_own, @function",
    "dsx_copy_own:",
    "mov rcx, rdx",
    "dsx_copy_own_at:",
    "rep movsb",
    "dsx_copy_own_over:",
    "xor eax, eax",
    "ret",
    "dsx_copy_own_failed:",
    "mov eax, 1",
    "ret",
    ".size dsx_copy_own, . - dsx_copy_own",
    ".popsection",
);

extern "C" {
    pub(super) fn dsx_signal_return();
    pub(super) fn dsx_copy_own(into: *mut u8, from: u64, len: usize) -> u64;
    fn dsx_copy_own_at();
    fn dsx_copy_own_over();
    fn dsx_copy_own_failed();
}

/// Whether the fault that raised `signal`, whose handler has `context`, is of a read in
/// [`dsx_copy_own`]: it then goes on, without what it could not read.
pub(super) fn copy_failed(signal: i32, context: &mut libc::ucontext_t) -> bool {
    let address = |label: unsafe extern "C" fn()| label as *const () as libc::greg_t;
    let at = &mut context.uc_mcontext.gregs[libc::REG_RIP as usize];
    if signal == libc::SIGTRAP {
        // A debugger watches the memory. The processor says so once it was read.
        return (address(dsx_copy_own_at)..=address(dsx_copy_own_over)).contains(at);
    }
    if *at != address(dsx_copy_own_at) {
        return false;
    }
    *at = address(dsx_copy_own_failed);
    true
}

/// Makes a call that the thread's filter refuses ([`super::enter`]). The thread comes back with the
/// guest's floating point and vector registers.
pub(super) fn refused_call() {
    // SAFETY: the call does not run: its handler takes the thread in, and leaves the registers as
    // they were but for those named here.
    unsafe {
        asm!(
            "syscall",
            inlateout("rax") libc::SYS_getpid => _,
            clobber_abi("C"),
        );
    }
}

/// What a guest thread keeps of its processor's.
pub(super) struct Kept {
    /// The registers [`super::enter`] had, to go back to when the thread ends.
    home: [libc::greg_t; MACHINE],
    /// GS's base as the guest's kernel set it last, which is what it is where only the host's kernel
    /// can change it.
    gs: u64,
}

impl Kept {
    pub(super) const NEW: Self = Self {
        home: [0; MACHINE],
        gs: 0,
    };
}

/// The processor steps the guest's code where it is: no thread runs any in the host's pages.
pub(super) fn in_slot(_state: &super::State, _at: u64) -> bool {
    false
}

const ARCH_SET_FS: u64 = 0x1002;
const ARCH_GET_FS: u64 = 0x1003;
const ARCH_SET_GS: u64 = 0x1001;

fn fs_base(fsgsbase: bool) -> u64 {
    if fsgsbase {
        let base: u64;
        // SAFETY: the processor and the host allow the instruction (AT_HWCAP2).
        unsafe { asm!("rdfsbase {}", out(reg) base, options(nostack, preserves_flags)) };
        return base;
    }
    let mut base = 0u64;
    // SAFETY: the host's kernel writes the base into `base`.
    unsafe {
        own(
            libc::SYS_arch_prctl,
            [
                ARCH_GET_FS,
                std::ptr::from_mut(&mut base) as u64,
                0,
                0,
                0,
                0,
            ],
        )
    };
    base
}

/// # Safety
///
/// Nothing of the host's code that runs after this, up to the next change of FS, uses the
/// thread's own data unless `base` is the host's.
unsafe fn set_fs_base(fsgsbase: bool, base: u64) {
    if fsgsbase {
        // SAFETY: as in `fs_base`; the caller's contract for what follows.
        unsafe { asm!("wrfsbase {}", in(reg) base, options(nostack, preserves_flags)) };
        return;
    }
    // SAFETY: plain values; the caller's contract for what follows.
    unsafe { own(libc::SYS_arch_prctl, [ARCH_SET_FS, base, 0, 0, 0, 0]) };
}

/// Where the thread's code is.
pub(super) fn at(context: &libc::ucontext_t) -> u64 {
    context.uc_mcontext.gregs[libc::REG_RIP as usize] as u64
}

/// What a SIGSYS of seccomp says of the call it stopped (`siginfo_t`'s `_sigsys`): the call's
/// number and the processor kind it was made as.
///
/// # Safety
///
/// `info` is the handler's own.
unsafe fn sigsys(info: *const libc::siginfo_t) -> (u64, u32) {
    // After the three words every siginfo starts with and the padding of the union: the address
    // of the call, then its number, then its processor kind.
    // SAFETY: the caller's contract; the host's kernel wrote the union for SIGSYS.
    unsafe {
        let base = info.cast::<u8>();
        (
            base.add(24).cast::<i32>().read() as u64,
            base.add(28).cast::<u32>().read(),
        )
    }
}

/// x86-64's general protection fault, which a call of another processor's kind raises where the
/// guest's kernel has no such calls.
const GENERAL_PROTECTION: u8 = 13;

/// What the guest's kernel hears of a call of another processor's kind.
pub(super) const OTHER_KIND: Request = Request::Fault {
    vector: GENERAL_PROTECTION,
};

/// The registers of a frame ([`crate::x86_64::FRAME`]), up to its bases.
const R: [libc::c_int; 18] = [
    libc::REG_RAX,
    libc::REG_RCX,
    libc::REG_RDX,
    libc::REG_RBX,
    libc::REG_RSP,
    libc::REG_RBP,
    libc::REG_RSI,
    libc::REG_RDI,
    libc::REG_R8,
    libc::REG_R9,
    libc::REG_R10,
    libc::REG_R11,
    libc::REG_R12,
    libc::REG_R13,
    libc::REG_R14,
    libc::REG_R15,
    libc::REG_RIP,
    libc::REG_EFL,
];

/// Where in FXSAVE's area the host's kernel writes what software reads of the frame
/// (`struct _fpx_sw_bytes`), and the magic word that says the XSAVE area follows.
const SW_BYTES: usize = 464;
const FXSAVE_LEN: usize = 512;
const FP_XSTATE_MAGIC1: u32 = 0x4650_5853;

/// The offset of FS's and GS's bases in a frame ([`crate::x86_64::FRAME`]).
const FRAME_FS: usize = crate::x86_64::FRAME_FS_BASE;
const FRAME_GS: usize = crate::x86_64::FRAME_GS_BASE;

/// How many registers a signal's frame has one after another (`gregs`), and where they begin in what
/// a handler is given.
pub(super) const MACHINE: usize = 23;
pub(super) const MACHINE_AT: usize = std::mem::offset_of!(libc::ucontext_t, uc_mcontext)
    + std::mem::offset_of!(libc::mcontext_t, gregs);

/// The registers of the guest's code, in [`crate::x86_64::FRAME`]'s order, from those of its signal's
/// frame, its thread pointer (FS's base) and GS's base.
pub(super) fn frame(machine: &[u64; MACHINE], pointer: u64, gs: u64) -> Frame {
    let mut frame: Frame = [0; crate::channel::FRAME];
    for (to, which) in frame.iter_mut().zip(R) {
        *to = machine[which as usize];
    }
    frame[FRAME_FS] = pointer;
    frame[FRAME_GS] = gs;
    frame
}

/// The extended state of a thread that waits, as the host's kernel laid it out in its signal's frame:
/// where an XSAVE area in the standard form is, what is in it, and the parts it holds.
///
/// Each read of another process's memory is a call to the host. The kernel lays the area right behind
/// what a handler is given, at the end of the stack, and the two take less than a page with AVX-512's
/// registers. So what is in one page's length of the frame is read at once, and the rest only when the
/// area goes on after it. Not from the page behind the stack, which nothing used yet.
fn extended_area(it: &Waiting) -> Option<(u64, Vec<u8>, u64)> {
    const POINTER_AT: usize = std::mem::offset_of!(libc::ucontext_t, uc_mcontext)
        + std::mem::offset_of!(libc::mcontext_t, fpregs);
    const WORDS: usize = 20;
    let from = it.context();
    let end = (from.checked_add(4096)? & !4095).min(it.pages.end);
    let frame = it.read(from, (end.checked_sub(from)? as usize).max(POINTER_AT + 8))?;
    let read = |at: u64, len: usize| -> Option<Vec<u8>> {
        let here = (at.checked_sub(from)).and_then(|here| usize::try_from(here).ok());
        let there = here.and_then(|here| frame.get(here..here.checked_add(len)?));
        there.map_or_else(|| it.read(at, len), |bytes| Some(bytes.to_vec()))
    };
    let pointer = &frame[POINTER_AT..POINTER_AT + 8];
    let area = u64::from_le_bytes(pointer.try_into().ok()?);
    // The words the host's kernel leaves in the area's bytes for software: a magic word, the
    // whole length, the parts, and the XSAVE area's own length.
    let words = read(area.checked_add(SW_BYTES as u64)?, WORDS)?;
    let word = |at: usize| Some(u32::from_le_bytes(words.get(at..at + 4)?.try_into().ok()?));
    if word(0)? != FP_XSTATE_MAGIC1 {
        // FXSAVE alone: the x87 and SSE state.
        return Some((area, read(area, FXSAVE_LEN)?, 0b11));
    }
    let features = u64::from(word(12)?) << 32 | u64::from(word(8)?);
    Some((area, read(area, word(16)? as usize)?, features))
}

/// The extended state of a thread that waits, and the parts it has ([`Waiting::extended`]).
pub(super) fn extended(it: &Waiting, _length: Option<u16>) -> Option<(Vec<u8>, u64)> {
    extended_area(it).map(|(_, state, features)| (state, features))
}

/// Gives a thread that waits the extended state `state` ([`Waiting::set_extended`]), but for the
/// bytes that tell the host's kernel how to read it back.
///
/// `state` may be a program's word, from its own signal's frame. The host's kernel gives it to the
/// processor as the thread goes back to its code, and what the processor refuses there the host
/// answers, not the guest's kernel. So it is refused here, where the guest's kernel hears of it.
pub(super) fn set_extended(it: &Waiting, state: &[u8], _length: Option<u16>) -> bool {
    // The processor does not change, and in a virtual machine each question about it leaves that.
    static LAYOUT: OnceLock<Layout> = OnceLock::new();
    let layout = LAYOUT.get_or_init(Layout::of_this_processor);
    extended_area(it).is_some_and(|(area, mut now, features)| {
        layout.into_frame(state, features, &mut now) && it.write(area, &now[..state.len()])
    })
}

/// The registers of this processor have one length.
pub fn sve_length() -> Option<u16> {
    None
}

impl Trapped<'_> {
    fn reg(&self, which: libc::c_int) -> u64 {
        self.context.uc_mcontext.gregs[which as usize] as u64
    }

    fn set_reg(&mut self, which: libc::c_int, value: u64) {
        self.context.uc_mcontext.gregs[which as usize] = value as libc::greg_t;
    }

    fn arguments(&self) -> [u64; 6] {
        [
            libc::REG_RDI,
            libc::REG_RSI,
            libc::REG_RDX,
            libc::REG_R10,
            libc::REG_R8,
            libc::REG_R9,
        ]
        .map(|which| self.reg(which))
    }

    /// The call that raised SIGSYS, or `None` for one of another processor's kind.
    ///
    /// # Safety
    ///
    /// `info` is the handler's own.
    pub(super) unsafe fn call(&mut self, info: *const libc::siginfo_t) -> Option<Call> {
        // SAFETY: the caller's contract.
        let (number, arch) = unsafe { sigsys(info) };
        (arch == crate::pass::arch_word(THIS)).then(|| Call {
            number,
            arguments: self.arguments(),
            next: self.reg(libc::REG_RIP),
        })
    }

    /// The call ends with `result`.
    pub(super) fn result_is(&mut self, result: u64) {
        self.set_reg(libc::REG_RAX, result);
    }

    /// Where the guest's code has its stack.
    pub(super) fn stack(&self) -> u64 {
        self.reg(libc::REG_RSP)
    }

    /// What [`frame`] needs beside the registers and the thread pointer: GS's base, which the host's
    /// code leaves as the guest's has it. It makes no call: this is asked before each request.
    pub(super) fn more(&self) -> u64 {
        if !self.process.cpu.fsgsbase {
            return self.state.kept.gs;
        }
        let base: u64;
        // SAFETY: the processor and the host allow the instruction (AT_HWCAP2).
        unsafe { asm!("rdgsbase {}", out(reg) base, options(nostack, preserves_flags)) };
        base
    }

    pub(super) fn set_registers(&mut self, frame: &Frame) {
        for (index, which) in R.iter().enumerate() {
            self.set_reg(*which, frame[index]);
        }
        self.state.guest_pointer = frame[FRAME_FS];
        if frame[FRAME_GS] != self.more() {
            // SAFETY: plain values; GS is not the host code's.
            unsafe {
                own(
                    libc::SYS_arch_prctl,
                    [ARCH_SET_GS, frame[FRAME_GS], 0, 0, 0, 0],
                )
            };
            self.state.kept.gs = frame[FRAME_GS];
        }
    }

    /// Keeps the registers of the code that entered the thread.
    pub(super) fn keep_home(&mut self) {
        self.state.kept.home = self.context.uc_mcontext.gregs;
    }

    /// Has the thread go on where it was entered, with what [`Trapped::keep_home`] kept.
    pub(super) fn go_home(&mut self) {
        self.context.uc_mcontext.gregs = self.state.kept.home;
    }

    /// The processor steps one instruction itself, by the flag in RFLAGS that the kernel sets: the
    /// thread is never anywhere else for it.
    pub(super) fn come_back(&mut self) -> Option<Request> {
        None
    }

    /// Nothing is left to do before the guest's code runs on.
    pub(super) fn go_on(&mut self) -> Option<Request> {
        None
    }

    /// What the guest's kernel hears of the exception that raised `signal`.
    ///
    /// # Safety
    ///
    /// `info` is the handler's own.
    pub(super) unsafe fn fault(&self, signal: i32, info: *const libc::siginfo_t) -> Request {
        let gregs = &self.context.uc_mcontext.gregs;
        // SAFETY: the caller's contract; every siginfo has its code.
        let code = unsafe { (*info).si_code };
        let vector = raised(signal, code, gregs[libc::REG_TRAPNO as usize] as u64);
        let error = gregs[libc::REG_ERR as usize] as u64;
        match vector {
            PAGE_FAULT => Request::Memory {
                address: gregs[libc::REG_CR2 as usize] as u64,
                write: error & FAULT_WRITE != 0,
                execute: error & FAULT_FETCH != 0,
            },
            // The signal says whether it was a step or a breakpoint, and not which one: the
            // kernel's process, which gave the thread its breakpoints, asks the host.
            DEBUG if code == TRAP_HWBKPT => Request::Debug { status: 0 },
            DEBUG => Request::Debug {
                status: DR6_SINGLE_STEP,
            },
            vector => Request::Fault {
                vector: u8::try_from(vector).unwrap_or(u8::MAX),
            },
        }
    }
}

/// The exception that raised `signal` with `code`, whose frame names `vector`.
///
/// The host's kernel also raises SIGSEGV by itself, for a frame of its own that it cannot take back.
/// The thread had no exception then, and the frame names its last one: a page fault, mostly, whose page
/// is there by now, so the guest's kernel would have the thread go on. It hears of a general protection
/// fault instead, which ends the program or runs its handler.
fn raised(signal: i32, code: i32, vector: u64) -> u64 {
    /// Overflow, bounds, a wrong task segment and general protection: the exceptions that raise it too.
    const ALSO: [u64; 4] = [4, 5, 10, GENERAL_PROTECTION as u64];
    if signal == libc::SIGSEGV && code == libc::SI_KERNEL && !ALSO.contains(&vector) {
        return u64::from(GENERAL_PROTECTION);
    }
    vector
}

/// The processor's exception numbers that a fault's frame names (`REG_TRAPNO`), which the
/// guest's kernel takes as its own processor's.
const PAGE_FAULT: u64 = 14;
const DEBUG: u64 = 1;
/// The bit of a page fault's error code for a write, and the one for fetching an instruction.
const FAULT_WRITE: u64 = 1 << 1;
const FAULT_FETCH: u64 = 1 << 4;
/// The code of a SIGTRAP for a breakpoint of the processor's debug registers.
const TRAP_HWBKPT: i32 = 4;
/// DR6's bit for one instruction run (`BS`).
const DR6_SINGLE_STEP: u64 = 1 << 14;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fr49_the_frame_holds_the_registers_in_the_order_of_a_frame() {
        assert_eq!(R.len() + 2, crate::x86_64::FRAME.len());
        assert_eq!(R[crate::x86_64::FRAME_RIP], libc::REG_RIP);
        assert_eq!(R[crate::x86_64::FRAME_RFLAGS], libc::REG_EFL);
    }

    #[test]
    fn x_fr33_a_segfault_of_the_hosts_own_is_not_told_as_the_threads_last_page_fault() {
        let general = u64::from(GENERAL_PROTECTION);
        for last in [0, DEBUG, 6, PAGE_FAULT, 16, general] {
            assert_eq!(raised(libc::SIGSEGV, libc::SI_KERNEL, last), general);
        }
        // What the processor raised is told as it was: SEGV_MAPERR, SEGV_ACCERR, and an overflow.
        assert_eq!(raised(libc::SIGSEGV, 1, PAGE_FAULT), PAGE_FAULT);
        assert_eq!(raised(libc::SIGSEGV, 2, PAGE_FAULT), PAGE_FAULT);
        assert_eq!(raised(libc::SIGSEGV, libc::SI_KERNEL, 4), 4);
        assert_eq!(raised(libc::SIGBUS, 2, PAGE_FAULT), PAGE_FAULT);
        assert_eq!(raised(libc::SIGTRAP, libc::SI_KERNEL, 3), 3);
    }
}
