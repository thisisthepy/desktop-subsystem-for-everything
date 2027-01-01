//! Faults on a host with POSIX calls (Linux, macOS): signals, taken on a stack of their own so that a kernel that ran out of
//! stack can still be reported.

use std::ffi::{c_int, c_void};
use std::fmt::Write as _;
use std::io;
use std::mem;
use std::ptr;

use super::{going_on, hosts_flags, leaves, note, FaultKind, Goes, Last, Seen};

/// The last two are the end of a program that stops itself: an instruction made for that, which
/// also fills the room between functions, and a library's abort.
const SIGNALS: [c_int; 6] = [
    libc::SIGSEGV,
    libc::SIGBUS,
    libc::SIGILL,
    libc::SIGFPE,
    libc::SIGTRAP,
    libc::SIGABRT,
];
const STACK_SIZE: usize = 64 * 1024;

/// What hears of a signal that is not the kernel's fault, before it does what it does to any
/// process.
#[cfg(target_os = "linux")]
static OTHERS: std::sync::OnceLock<fn(c_int)> = std::sync::OnceLock::new();

/// Has `hear` called with a signal of a fault that is not in the kernel's code, in the signal's
/// handler. Only the first `hear` counts.
#[cfg(target_os = "linux")]
pub fn others_go_to(hear: fn(c_int)) {
    let _ = OTHERS.set(hear);
}

pub struct Installed {
    before: [libc::sigaction; SIGNALS.len()],
    stack_before: libc::stack_t,
    _stack: Vec<u8>,
}

impl Installed {
    pub fn new() -> io::Result<Installed> {
        let mut stack = vec![0u8; STACK_SIZE];
        let ours = libc::stack_t {
            ss_sp: stack.as_mut_ptr().cast(),
            ss_flags: 0,
            ss_size: STACK_SIZE,
        };
        // SAFETY: the stack lives in `Installed` until the thread is given its old one back.
        let mut stack_before: libc::stack_t = unsafe { mem::zeroed() };
        if unsafe { libc::sigaltstack(&ours, &mut stack_before) } != 0 {
            return Err(io::Error::last_os_error());
        }

        // SAFETY: zeroed is a valid sigaction, and every field that matters is set below.
        let mut action: libc::sigaction = unsafe { mem::zeroed() };
        action.sa_sigaction = taken as *const () as usize;
        action.sa_flags = libc::SA_SIGINFO | libc::SA_ONSTACK;
        // SAFETY: the mask is the action's own.
        unsafe { libc::sigemptyset(&mut action.sa_mask) };

        // SAFETY: zeroed sigactions, each filled by the call that reads the old action.
        let mut before: [libc::sigaction; SIGNALS.len()] = unsafe { mem::zeroed() };
        for (index, signal) in SIGNALS.into_iter().enumerate() {
            // SAFETY: `taken` only reads the fault and words of this crate, and edits the
            // context it is given.
            if unsafe { libc::sigaction(signal, &action, &mut before[index]) } != 0 {
                let why = io::Error::last_os_error();
                for (signal, old) in SIGNALS.into_iter().zip(&before).take(index) {
                    // SAFETY: putting back what was read above.
                    unsafe { libc::sigaction(signal, old, ptr::null_mut()) };
                }
                // SAFETY: the thread's old stack for signals.
                unsafe { libc::sigaltstack(&stack_before, ptr::null_mut()) };
                return Err(why);
            }
        }
        Ok(Installed {
            before,
            stack_before,
            _stack: stack,
        })
    }
}

impl Drop for Installed {
    fn drop(&mut self) {
        for (signal, old) in SIGNALS.into_iter().zip(&self.before) {
            // SAFETY: putting back what `new` read.
            unsafe { libc::sigaction(signal, old, ptr::null_mut()) };
        }
        // SAFETY: the thread's old stack for signals; ours is freed after this.
        unsafe { libc::sigaltstack(&self.stack_before, ptr::null_mut()) };
    }
}

extern "C" fn taken(signal: c_int, info: *mut libc::siginfo_t, context: *mut c_void) {
    // SAFETY: the system passes a context that lives until this returns.
    let context = unsafe { &mut *context.cast::<libc::ucontext_t>() };
    // SAFETY: the information is the handler's own.
    let code = unsafe { (*info).si_code };
    // The processor is past an instruction that stops it when it says so, on x86-64.
    let past = cfg!(target_arch = "x86_64") && signal == libc::SIGTRAP && code == PAST;
    let instruction = pc(context) - u64::from(past);
    // SAFETY: these signals carry the address in their information.
    let touched = || Some(unsafe { address(info) });
    // A page of a host file that the kernel has is refused when a program of the host cut the
    // file short meanwhile (an address the file no longer has): the page becomes zeros, and the
    // touch is done again, where the kernel's own cache would still have had the page. A page
    // the host could not read (inside the file, or a memory error) stays the fault it is.
    let cut = code == libc::BUS_ADRERR;
    if signal == libc::SIGBUS && cut && touched().is_some_and(crate::start::zero_cut_page) {
        return;
    }
    // The host makes no piece of the kernel's memory by itself where none is.
    #[cfg(target_os = "macos")]
    if matches!(signal, libc::SIGSEGV | libc::SIGBUS)
        && nothing_there(context)
        && touched().is_some_and(crate::start::touched)
    {
        return;
    }
    let (kind, address) = match signal {
        // The kernel's memory is a file of the host's memory, as long as all of it from the start:
        // a page the host has none for is refused as one past a file's end is.
        #[cfg(target_os = "linux")]
        libc::SIGBUS if cut && touched().is_some_and(crate::start::own_memory_holds) => {
            (FaultKind::HostMemory, touched())
        }
        libc::SIGSEGV | libc::SIGBUS => (FaultKind::Access, touched()),
        libc::SIGILL | libc::SIGTRAP => (FaultKind::Instruction, None),
        libc::SIGFPE => (FaultKind::Arithmetic, None),
        _ => (FaultKind::Other, None),
    };
    // One that a program sent is no fault of the code it met.
    let own = signal != libc::SIGABRT && !(signal == libc::SIGTRAP && code <= 0);
    let registers = crate::interrupt::frame(context);
    let seen = || Seen {
        registers,
        code: signal as u64,
        why: Some(code as u32 as u64),
        region: None,
    };
    match own
        .then(|| {
            note(
                instruction,
                sp(context),
                kind,
                address,
                seen,
                true,
                |entry, address| ask(signal, context, entry, address),
            )
        })
        .flatten()
    {
        Some(Goes::Asked) => {}
        Some(Goes::To(leave)) => {
            if leaves(leave) {
                let hosts = hosts_flags(flags(context));
                set_flags(context, hosts);
            }
            go_on(context, leave);
            // `leave` returns to where this thread entered the kernel: its second argument.
            // Code that goes on in the kernel has nothing in that register.
            set_second(context, crate::start::entered_from());
        }
        None => {
            // Not the kernel's code. The signal does what it does to any process: it ends
            // it, without a word of its own.
            let address = matches!(kind, FaultKind::Access).then(touched).flatten();
            tell(signal, code, instruction, address, context);
            // After those words: who hears may wait there until somebody ends the process.
            #[cfg(target_os = "linux")]
            if let Some(hear) = OTHERS.get() {
                hear(signal);
            }
            // SAFETY: setting a signal's action back to the default.
            unsafe { libc::signal(signal, libc::SIG_DFL) };
            if matches!(signal, libc::SIGTRAP | libc::SIGABRT) {
                // The instruction does not run again, so the signal is sent again: it is held
                // back until this returns, and comes before anything else runs.
                // SAFETY: a value only.
                unsafe { libc::raise(signal) };
            }
        }
    }
}

/// Has the thread go on at the kernel's `entry` for its touch of `address`, as `note` asks. What the host
/// could not read from a file is no memory that is missing: the kernel would have the instruction run
/// again and again.
fn ask(signal: c_int, context: &mut libc::ucontext_t, entry: u64, address: u64) -> Option<bool> {
    // macOS says SIGBUS for an address that is taken and may not be touched, as the addresses of the
    // kernel's mappings are, and Linux only for a file.
    if signal != libc::SIGSEGV && !cfg!(target_os = "macos") {
        return None;
    }
    let written = written(context)?;
    let mut state = crate::interrupt::frame(context);
    let goes = crate::interrupt::enter(&mut state, entry, address, written);
    if goes {
        restore(context, &state);
    }
    Some(goes)
}

/// Whether the instruction that made the fault wrote (`true`) or read. `None` when it was fetched from
/// there, or the host does not say.
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
fn written(context: &libc::ucontext_t) -> Option<bool> {
    // The processor's error of a page fault.
    const WRITE: i64 = 1 << 1;
    const FETCH: i64 = 1 << 4;
    let error = context.uc_mcontext.gregs[libc::REG_ERR as usize];
    (error & FETCH == 0).then_some(error & WRITE != 0)
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn written(context: &libc::ucontext_t) -> Option<bool> {
    // The records behind the registers (the host kernel's `asm/sigcontext.h`): each begins with what it
    // is and how long, and one of nothing ends them. They begin at a multiple of 16 bytes.
    const ESR: u32 = 0x4553_5201;
    const RECORDS: usize = 4096;
    let last = std::ptr::from_ref(&context.uc_mcontext.pstate) as usize;
    let mut at = (last + 8).next_multiple_of(16);
    let end = at + RECORDS;
    while at + 16 <= end {
        // SAFETY: the words are in the context, whose records are as long as they say.
        let (what, length, word) = unsafe {
            (
                *(at as *const u32),
                *((at + 4) as *const u32) as usize,
                *((at + 8) as *const u64),
            )
        };
        if what == ESR {
            return wrote(word);
        }
        if what == 0 || length < 16 {
            return None;
        }
        at += length;
    }
    None
}

#[cfg(target_os = "macos")]
fn written(context: &libc::ucontext_t) -> Option<bool> {
    // SAFETY: as in pc.
    wrote(unsafe { (*context.uc_mcontext).__es.__esr }.into())
}

/// What an ARM64 processor's syndrome of a fault says: only one of data says whether it was a write.
#[cfg(target_arch = "aarch64")]
fn wrote(syndrome: u64) -> Option<bool> {
    // The class without its lowest bit, which says whether the host's kernel made the touch.
    const DATA: u64 = 0b10010;
    const WRITE: u64 = 1 << 6;
    (syndrome >> 27 & 0b11111 == DATA).then_some(syndrome & WRITE != 0)
}

/// Gives the thread the registers of `state`.
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
fn restore(context: &mut libc::ucontext_t, state: &crate::interrupt::Frame) {
    use crate::interrupt::*;
    for (register, index) in [
        (libc::REG_R15, R15),
        (libc::REG_R14, R14),
        (libc::REG_R13, R13),
        (libc::REG_R12, R12),
        (libc::REG_RBP, BP),
        (libc::REG_RBX, BX),
        (libc::REG_R11, R11),
        (libc::REG_R10, R10),
        (libc::REG_R9, R9),
        (libc::REG_R8, R8),
        (libc::REG_RAX, AX),
        (libc::REG_RCX, CX),
        (libc::REG_RDX, DX),
        (libc::REG_RSI, SI),
        (libc::REG_RDI, DI),
        (libc::REG_RIP, IP),
        (libc::REG_RSP, SP),
    ] {
        context.uc_mcontext.gregs[register as usize] = state[index] as i64;
    }
    set_flags(context, state[FLAGS]);
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn restore(context: &mut libc::ucontext_t, state: &crate::interrupt::Frame) {
    use crate::interrupt::{PC, SP};
    let registers = &mut context.uc_mcontext;
    registers.regs.copy_from_slice(&state[..31]);
    registers.sp = state[SP];
    registers.pc = state[PC];
}

#[cfg(target_os = "macos")]
fn restore(context: &mut libc::ucontext_t, state: &crate::interrupt::Frame) {
    use crate::interrupt::{PC, SP};
    // SAFETY: as in pc.
    let registers = unsafe { &mut (*context.uc_mcontext).__ss };
    registers.__x.copy_from_slice(&state[..29]);
    registers.__fp = state[29];
    registers.__lr = state[30];
    registers.__sp = state[SP];
    registers.__pc = state[PC];
}

/// The code of a signal that the host's kernel sends for an instruction made to stop the program
/// (`SI_KERNEL`).
const PAST: c_int = 0x80;

/// Writes what a fault of the host's own code was to the standard error, with the registers the
/// thread had in `context` and what is on its stack.
fn tell(signal: c_int, code: c_int, at: u64, address: Option<u64>, context: &libc::ucontext_t) {
    let Some(mut last) = Last::words() else {
        return;
    };
    last.begin();
    let _ = write!(last, "signal {signal} (code {code}) in the host's code at ");
    last.place(at);
    // Where the program lies differs from run to run, and this distance does not.
    let far = at.wrapping_sub(taken as *const () as u64);
    let _ = write!(last, ", {far:#x} from the handler of its signals");
    if let Some(address) = address {
        let _ = write!(last, ", for address {address:#x}");
    }
    last.end();
    // Each said on its own: if something cannot be read after all, the lines before it are out.
    last.length = 0;
    state(&mut last, context);
    code_at(&mut last, at);
    last.end();
    let sp = sp(context);
    let end = crate::interrupt::stack_end(sp).unwrap_or(u64::MAX - 7);
    last.stack(sp, end, word);
}

/// Writes the thread's registers: the flags among them say whether the processor was told to stop
/// after each instruction, and the number of the exception and its error what it stopped for.
fn state(last: &mut Last, context: &libc::ucontext_t) {
    let _ = last.write_str("its registers:");
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    for (name, register) in [
        ("flags", libc::REG_EFL),
        ("exception", libc::REG_TRAPNO),
        ("error", libc::REG_ERR),
        ("rax", libc::REG_RAX),
        ("rbx", libc::REG_RBX),
        ("rcx", libc::REG_RCX),
        ("rdx", libc::REG_RDX),
        ("rsi", libc::REG_RSI),
        ("rdi", libc::REG_RDI),
        ("rbp", libc::REG_RBP),
        ("rsp", libc::REG_RSP),
        ("r8", libc::REG_R8),
        ("r9", libc::REG_R9),
        ("r10", libc::REG_R10),
        ("r11", libc::REG_R11),
        ("r12", libc::REG_R12),
        ("r13", libc::REG_R13),
        ("r14", libc::REG_R14),
        ("r15", libc::REG_R15),
    ] {
        let value = context.uc_mcontext.gregs[register as usize];
        let _ = write!(last, " {name} {value:#x}");
    }
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    {
        let registers = &context.uc_mcontext;
        let _ = write!(
            last,
            " flags {:#x} sp {:#x} lr {:#x}",
            registers.pstate, registers.sp, registers.regs[30]
        );
    }
    #[cfg(target_os = "macos")]
    {
        // SAFETY: as in pc.
        let registers = unsafe { &(*context.uc_mcontext).__ss };
        let _ = write!(
            last,
            " flags {:#x} sp {:#x} lr {:#x}",
            registers.__cpsr, registers.__sp, registers.__lr
        );
    }
}

/// Writes the bytes of the code before `at` and those from there on, as far as they are in one
/// page that is there.
fn code_at(last: &mut Last, at: u64) {
    const NEAR: u64 = 16;
    let page = at / PAGE * PAGE;
    if !is_there(page) {
        return;
    }
    let _ = last.write_str(", the code before it");
    for byte in at.saturating_sub(NEAR).max(page)..(at + NEAR).min(page + PAGE) {
        if byte == at {
            let _ = last.write_str(" and there");
        }
        // SAFETY: the page is there, and what ran in it can be read.
        let _ = write!(last, " {:02x}", unsafe {
            (byte as *const u8).read_volatile()
        });
    }
}

const PAGE: u64 = 4096;

/// A signal's handler has a stack of its own, and so has the report.
pub(super) fn reports_are_long() -> bool {
    false
}

/// The kernel is not told to ask for it.
pub(super) fn try_copy(_to: u64, _from: u64, _length: u64) -> bool {
    false
}

/// Whether the page `page` can be read. That something is there does not say so: right above a
/// thread's stack may be the page that keeps the next one apart, which nobody can read. The host's
/// kernel reads it here, for which such a page is an error and no signal.
#[cfg(target_os = "linux")]
pub(super) fn is_there(page: u64) -> bool {
    let mut byte = 0u8;
    let to = libc::iovec {
        iov_base: (&raw mut byte).cast(),
        iov_len: 1,
    };
    let from = libc::iovec {
        iov_base: page as *mut c_void,
        iov_len: 1,
    };
    // SAFETY: the host writes at most the one byte there is room for.
    unsafe { libc::process_vm_readv(libc::getpid(), &to, 1, &from, 1, 0) == 1 }
}

#[cfg(target_os = "macos")]
pub(super) fn is_there(page: u64) -> bool {
    extern "C" {
        static mach_task_self_: u32;
        fn mach_vm_read_overwrite(task: u32, from: u64, size: u64, to: u64, read: *mut u64) -> i32;
    }
    let (mut byte, mut read) = (0u8, 0u64);
    // SAFETY: the host writes at most the one byte there is room for, and how many it did.
    let error = unsafe {
        mach_vm_read_overwrite(mach_task_self_, page, 1, &raw mut byte as u64, &mut read)
    };
    error == 0 && read == 1
}

/// The word of the thread's stack at `at`, if the page there can be read.
fn word(at: u64) -> Option<u64> {
    if at % PAGE == 0 && !is_there(at) {
        return None;
    }
    // SAFETY: the first word is on the stack, and each page after it was asked for.
    Some(unsafe { (at as *const u64).read_volatile() })
}

pub(super) fn write(line: &[u8]) {
    // SAFETY: the bytes live for the call.
    unsafe { libc::write(libc::STDERR_FILENO, line.as_ptr().cast(), line.len()) };
}

/// The file with code at an address, as the host's loader knows it.
#[cfg(target_os = "linux")]
struct Found {
    at: u64,
    base: u64,
    name: *const std::ffi::c_char,
}

#[cfg(target_os = "linux")]
unsafe extern "C" fn each(info: *mut libc::dl_phdr_info, _: usize, found: *mut c_void) -> c_int {
    // SAFETY: the loader's description of one file, and what `found` passed.
    let (info, found) = unsafe { (&*info, &mut *found.cast::<Found>()) };
    if info.dlpi_phdr.is_null() {
        return 0;
    }
    // SAFETY: as many as the loader says.
    let parts = unsafe { std::slice::from_raw_parts(info.dlpi_phdr, info.dlpi_phnum.into()) };
    let within = found.at.wrapping_sub(info.dlpi_addr);
    let holds = parts.iter().any(|part| {
        part.p_type == libc::PT_LOAD
            && part.p_flags & libc::PF_X != 0
            && within.wrapping_sub(part.p_vaddr) < part.p_memsz
    });
    if holds {
        found.base = info.dlpi_addr;
        found.name = info.dlpi_name;
    }
    holds.into()
}

#[cfg(target_os = "linux")]
fn found(at: u64) -> Option<Found> {
    let mut found = Found {
        at,
        base: 0,
        name: ptr::null(),
    };
    // SAFETY: `each` gets what it takes, for as long as the call lasts.
    let holds = unsafe { libc::dl_iterate_phdr(Some(each), (&raw mut found).cast()) };
    (holds != 0).then_some(found)
}

#[cfg(target_os = "linux")]
pub(super) fn is_code(at: u64) -> bool {
    found(at).is_some()
}

/// Writes which file has the code at `at`, and how far into it. Whether one has.
#[cfg(target_os = "linux")]
pub(super) fn name(last: &mut Last, at: u64) -> bool {
    let Some(found) = found(at) else { return false };
    let path = match found.name.is_null() {
        true => &[][..],
        // SAFETY: the loader's name of the file, which ends with a zero.
        false => unsafe { std::ffi::CStr::from_ptr(found.name) }.to_bytes(),
    };
    let file = path.rsplit(|byte| *byte == b'/').next().unwrap_or_default();
    // The loader has no name for the program itself.
    let file = match std::str::from_utf8(file) {
        Ok("") | Err(_) => "the program",
        Ok(file) => file,
    };
    let _ = write!(last, "{file}+{:#x}", at - found.base);
    true
}

/// macOS's loader does not say which of a file's parts are code, so no word of the stack is
/// taken for a place in it.
#[cfg(target_os = "macos")]
pub(super) fn is_code(_: u64) -> bool {
    false
}

/// As on Linux, by what the loader says of one address.
#[cfg(target_os = "macos")]
pub(super) fn name(last: &mut Last, at: u64) -> bool {
    // SAFETY: zeros are what the call fills.
    let mut about: libc::Dl_info = unsafe { mem::zeroed() };
    // SAFETY: the call only looks the address up.
    if unsafe { libc::dladdr(at as *const c_void, &mut about) } == 0 || about.dli_fname.is_null() {
        return false;
    }
    // SAFETY: the loader's name of the file, which ends with a zero.
    let path = unsafe { std::ffi::CStr::from_ptr(about.dli_fname) }.to_bytes();
    let file = path.rsplit(|byte| *byte == b'/').next().unwrap_or_default();
    let file = std::str::from_utf8(file).unwrap_or("the program");
    let _ = write!(last, "{file}+{:#x}", at - about.dli_fbase as u64);
    true
}

/// Whether the fault was a read or a write where the processor found no page at all. Another
/// kind of fault (a page that may not be touched so, an address that is not aligned) would come
/// again however often the touch is done.
#[cfg(target_os = "macos")]
fn nothing_there(context: &libc::ucontext_t) -> bool {
    // SAFETY: the system's context of a signal points at its registers.
    let syndrome = u64::from(unsafe { (*context.uc_mcontext).__es.__esr });
    // A data abort taken from code at the same level or below, a translation fault at any level.
    matches!(syndrome >> 26, 0x24 | 0x25) && syndrome & 0x3c == 0x04
}

/// The address a fault touched.
///
/// # Safety
///
/// info is what the system passed with a fault's signal.
unsafe fn address(info: *const libc::siginfo_t) -> u64 {
    #[cfg(target_os = "linux")]
    return unsafe { (*info).si_addr() } as u64;
    #[cfg(target_os = "macos")]
    unsafe {
        (*info).si_addr as u64
    }
}

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
fn pc(context: &libc::ucontext_t) -> u64 {
    context.uc_mcontext.gregs[libc::REG_RIP as usize] as u64
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn pc(context: &libc::ucontext_t) -> u64 {
    context.uc_mcontext.pc
}

#[cfg(target_os = "macos")]
fn pc(context: &libc::ucontext_t) -> u64 {
    // SAFETY: the system's context of a signal points at its registers.
    unsafe { (*context.uc_mcontext).__ss.__pc }
}

fn sp(context: &libc::ucontext_t) -> u64 {
    #[cfg(target_os = "macos")]
    // SAFETY: as in pc.
    return unsafe { (*context.uc_mcontext).__ss.__sp };
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    return context.uc_mcontext.gregs[libc::REG_RSP as usize] as u64;
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    return context.uc_mcontext.sp;
}

/// The processor's flags of the thread.
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
fn flags(context: &libc::ucontext_t) -> u64 {
    context.uc_mcontext.gregs[libc::REG_EFL as usize] as u64
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn flags(context: &libc::ucontext_t) -> u64 {
    context.uc_mcontext.pstate
}

#[cfg(target_os = "macos")]
fn flags(context: &libc::ucontext_t) -> u64 {
    // SAFETY: as in pc.
    unsafe { (*context.uc_mcontext).__ss.__cpsr }.into()
}

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
fn set_flags(context: &mut libc::ucontext_t, flags: u64) {
    const NESTED: i32 = 0x4000;
    context.uc_mcontext.gregs[libc::REG_EFL as usize] = flags as i64;
    // The host does not take the nested task flag from the context: the thread keeps the one it
    // has when the handler returns, and nobody's code is to have it.
    // SAFETY: only that flag changes, which no code of the host's looks at.
    unsafe {
        std::arch::asm!(
            "pushfq",
            "and dword ptr [rsp], {others}",
            "popfq",
            others = const !NESTED,
        );
    }
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn set_flags(context: &mut libc::ucontext_t, flags: u64) {
    context.uc_mcontext.pstate = flags;
}

#[cfg(target_os = "macos")]
fn set_flags(context: &mut libc::ucontext_t, flags: u64) {
    // SAFETY: as in pc.
    unsafe { (*context.uc_mcontext).__ss.__cpsr = flags as u32 };
}

/// The register of a call's second argument: rsi, or x1.
fn set_second(context: &mut libc::ucontext_t, value: u64) {
    #[cfg(target_os = "macos")]
    // SAFETY: as in pc.
    unsafe {
        (*context.uc_mcontext).__ss.__x[1] = value;
    }
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    {
        context.uc_mcontext.gregs[libc::REG_RSI as usize] = value as i64;
    }
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    {
        context.uc_mcontext.regs[1] = value;
    }
}

/// Has the thread go on at `to`, by the way back into the kernel's code where it is that
/// ([`going_on`]). On ARM64 that way goes on at x15.
fn go_on(context: &mut libc::ucontext_t, to: u64) {
    #[cfg(target_os = "macos")]
    {
        // SAFETY: as in pc.
        let registers = unsafe { &mut (*context.uc_mcontext).__ss };
        let (at, sp) = going_on(to, registers.__sp);
        registers.__pc = at;
        registers.__sp = sp;
        registers.__x[crate::interrupt::X15] = to;
    }
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    {
        let registers = &mut context.uc_mcontext.gregs;
        let (at, sp) = going_on(to, registers[libc::REG_RSP as usize] as u64);
        registers[libc::REG_RIP as usize] = at as i64;
        registers[libc::REG_RSP as usize] = sp as i64;
    }
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    {
        let registers = &mut context.uc_mcontext;
        let (at, sp) = going_on(to, registers.sp);
        registers.pc = at;
        registers.sp = sp;
        registers.regs[crate::interrupt::X15] = to;
    }
}

#[cfg(all(test, target_arch = "aarch64"))]
mod tests {
    use super::*;

    #[test]
    fn nfr5_the_hosts_code_gets_no_flags_of_the_kernels() {
        const OWN: u64 = 1 << 12;
        // SAFETY: zeros are a valid context.
        let mut context: libc::ucontext_t = unsafe { mem::zeroed() };
        #[cfg(target_os = "macos")]
        // SAFETY: as above.
        let mut machine = unsafe { mem::zeroed() };
        #[cfg(target_os = "macos")]
        {
            context.uc_mcontext = &raw mut machine;
        }
        set_flags(&mut context, 0xf000_0c00 | OWN);
        assert_eq!(flags(&context), 0xf000_0c00 | OWN);
        let hosts = hosts_flags(flags(&context));
        set_flags(&mut context, hosts);
        assert_eq!(flags(&context), OWN, "only the thread's own is left");
    }

    #[test]
    fn nfr5_arm64_only_a_touch_of_data_is_a_read_or_a_write() {
        // Aborts of data and of code from a program, for a page that is not there.
        assert_eq!(wrote(0x9200_0007), Some(false));
        assert_eq!(wrote(0x9200_0047), Some(true));
        assert_eq!(wrote(0x8200_0007), None);
    }
}
