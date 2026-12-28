//! Faults on Windows: a vectored exception handler, which sees an exception before any
//! frame of the thread's stack is asked, so it does not matter that the kernel's frames
//! have no unwind tables.

use std::cell::UnsafeCell;
use std::ffi::c_void;
use std::fmt::Write as _;
use std::io;
use std::os::windows::io::AsRawHandle;
use std::sync::atomic::{AtomicPtr, Ordering};

use windows_sys::Win32::Foundation::{
    EXCEPTION_ACCESS_VIOLATION, EXCEPTION_BREAKPOINT, EXCEPTION_ILLEGAL_INSTRUCTION,
    EXCEPTION_INT_DIVIDE_BY_ZERO, EXCEPTION_INT_OVERFLOW, EXCEPTION_IN_PAGE_ERROR,
    EXCEPTION_PRIV_INSTRUCTION, EXCEPTION_SINGLE_STEP, EXCEPTION_STACK_OVERFLOW,
};
use windows_sys::Win32::Storage::FileSystem::WriteFile;
use windows_sys::Win32::System::Diagnostics::Debug::{
    AddVectoredExceptionHandler, ReadProcessMemory, RemoveVectoredExceptionHandler,
    RtlLookupFunctionEntry, SetUnhandledExceptionFilter, CONTEXT, EXCEPTION_POINTERS,
    EXCEPTION_RECORD, LPTOP_LEVEL_EXCEPTION_FILTER,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleFileNameW;
use windows_sys::Win32::System::Memory::{VirtualQuery, MEMORY_BASIC_INFORMATION};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetCurrentThreadStackLimits};

use crate::interrupt::Frame;

use super::{
    going_on, hosts_flags, kernel_code, leaves, note, stack_word, FaultKind, Goes, Last, Region,
    Seen,
};

const CONTINUE_EXECUTION: i32 = -1;
const CONTINUE_SEARCH: i32 = 0;

/// Who had the exceptions that nobody takes before [`unhandled`]: it hears of them after it.
/// Null for nobody.
static BEFORE: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());

pub struct Installed {
    handler: *mut c_void,
    before: LPTOP_LEVEL_EXCEPTION_FILTER,
}

impl Installed {
    pub fn new() -> io::Result<Installed> {
        // SAFETY: `taken` is a handler for the life of the process's code, and it is removed
        // when this is dropped.
        let handler = unsafe { AddVectoredExceptionHandler(1, Some(taken)) };
        if handler.is_null() {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: as above.
        let before = unsafe { SetUnhandledExceptionFilter(Some(unhandled)) };
        let hears = before.map_or(std::ptr::null_mut(), |before| before as *mut c_void);
        BEFORE.store(hears, Ordering::Release);
        Ok(Installed { handler, before })
    }
}

impl Drop for Installed {
    fn drop(&mut self) {
        // SAFETY: `handler` is what AddVectoredExceptionHandler returned.
        unsafe {
            SetUnhandledExceptionFilter(self.before);
            RemoveVectoredExceptionHandler(self.handler);
        }
    }
}

unsafe extern "system" fn taken(exception: *mut EXCEPTION_POINTERS) -> i32 {
    // SAFETY: the system passes a record and a context that live until this returns.
    let (record, context) = unsafe {
        (
            &*(*exception).ExceptionRecord,
            &mut *(*exception).ContextRecord,
        )
    };
    // A thread stopped for an interrupt while the system still handled the fault of one of its
    // instructions: the fault is that instruction's, with the registers it had.
    if let Some(frame) = crate::interrupt::before_entry(pc(context), sp(context)) {
        restore(context, &frame);
    }
    let touched = || (record.NumberParameters >= 2).then(|| record.ExceptionInformation[1] as u64);
    // Whether what is below the thread's stack is as it was.
    let here = std::ptr::from_ref(&touched) as u64;
    let whole = !crate::start::passed_the_stack(sp(context), here);
    // The processor says whether it was a read (0), a write (1) or code (8).
    let there = match record.ExceptionCode == EXCEPTION_ACCESS_VIOLATION
        && record.NumberParameters >= 2
        && record.ExceptionInformation[0] <= 1
    {
        true => crate::start::touched(record.ExceptionInformation[1] as u64, sp(context)),
        false => Ok(false),
    };
    if matches!(there, Ok(true)) {
        if whole {
            // The instruction is done again. One of the kernel's gets there as from any call
            // into the host, looking at its interrupts on the way.
            if kernel_code(pc(context)) {
                go_on(context, pc(context));
            }
            return CONTINUE_EXECUTION;
        }
        let registers = crate::interrupt::frame(context);
        return leave(
            note(
                pc(context),
                sp(context),
                FaultKind::Stack,
                touched(),
                || seen(record, registers, touched()),
                whole,
                |_, _| None,
            ),
            record,
            context,
        );
    }
    // Nothing in this process steps through code, so the trap flag was set by a flags word that
    // should not have had it (a popf of a wrong word), and the words at the stack say which.
    if record.ExceptionCode == EXCEPTION_SINGLE_STEP {
        say_step(context);
    }
    let (kind, address) = match record.ExceptionCode {
        _ if there.is_err() => (FaultKind::HostMemory, touched()),
        EXCEPTION_ACCESS_VIOLATION | EXCEPTION_IN_PAGE_ERROR => (FaultKind::Access, touched()),
        EXCEPTION_STACK_OVERFLOW => (FaultKind::Access, None),
        EXCEPTION_ILLEGAL_INSTRUCTION | EXCEPTION_PRIV_INSTRUCTION => {
            (FaultKind::Instruction, None)
        }
        EXCEPTION_INT_DIVIDE_BY_ZERO | EXCEPTION_INT_OVERFLOW => (FaultKind::Arithmetic, None),
        // The kernel's code has none but what fills the room between its functions, and nobody
        // has the processor stop after each of its instructions.
        EXCEPTION_BREAKPOINT | EXCEPTION_SINGLE_STEP if kernel_code(pc(context)) => {
            (FaultKind::Instruction, None)
        }
        // Not a fault of running code: a debugger's message, a language's own exception, what a
        // call of the host's raises.
        _ => return leave(None, record, context),
    };
    let registers = crate::interrupt::frame(context);
    leave(
        note(
            pc(context),
            sp(context),
            kind,
            address,
            || seen(record, registers, address),
            whole,
            |entry, address| ask(record, context, entry, address),
        ),
        record,
        context,
    )
}

/// What there is to say of the fault `record`, on the thread with these `registers`.
fn seen(record: &EXCEPTION_RECORD, registers: Frame, touched: Option<u64>) -> Seen {
    // The third word of one that could not read a page is why.
    let why = record.ExceptionCode == EXCEPTION_IN_PAGE_ERROR && record.NumberParameters >= 3;
    Seen {
        registers,
        code: u64::from(record.ExceptionCode as u32),
        why: why.then(|| record.ExceptionInformation[2] as u64),
        region: touched.and_then(region),
    }
}

/// What this process has at `at`. Nothing where no address is.
fn region(at: u64) -> Option<Region> {
    // SAFETY: a plain structure the call fills.
    let mut it: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: the call only looks the address up, and the structure is as long as said.
    let known = unsafe { VirtualQuery(at as _, &mut it, size_of::<MEMORY_BASIC_INFORMATION>()) };
    (known != 0).then_some(Region {
        start: it.BaseAddress as u64,
        len: it.RegionSize as u64,
        state: it.State,
        protection: it.Protect,
        kind: it.Type,
        allocation: it.AllocationBase as u64,
    })
}

/// Says where a thread of this process stopped on a single step, which nothing here asks for:
/// the address (also from this function, for the program's map), the stack pointer, the
/// flags and the two words at the stack pointer.
fn say_step(context: &CONTEXT) {
    // A function of this program, for placing the address in its map.
    let base = say_step as *const () as u64;
    let at = pc(context);
    let word = |offset| stack_word(sp(context) + offset);
    let line = format!(
        "hosted: a processor stopped on a single step at {at:#x} (say_step + {:#x}), \
         stack {:#x}, flags {:#x}, words at the stack {:x?} {:x?}\n",
        at.wrapping_sub(base),
        sp(context),
        flags(context),
        word(0),
        word(8),
    );
    crate::start::say(&line);
}

/// An exception that nobody took on a thread of the host's own: the process ends by it, unless
/// who had it before says otherwise.
unsafe extern "system" fn unhandled(exception: *const EXCEPTION_POINTERS) -> i32 {
    // SAFETY: as in `taken`.
    let (record, context) =
        unsafe { (&*(*exception).ExceptionRecord, &*(*exception).ContextRecord) };
    // On a thread that is in the kernel it was told already, and heard of (`leave`).
    if ends_at_once(record) {
        return CONTINUE_SEARCH;
    }
    tell(record, context);
    // SAFETY: the exception is the one this was given.
    unsafe { pass_on(exception) }
}

/// Whether an error of the host's code ends the process without the system asking [`unhandled`]:
/// one on a thread that is in the kernel.
fn ends_at_once(record: &EXCEPTION_RECORD) -> bool {
    is_error(record) && crate::start::entered_from() != 0
}

/// Has who had the unhandled exceptions before hear of this one, and gives its answer. It may
/// wait there until somebody ends the process, so it hears after the last words.
///
/// # Safety
///
/// `exception` is as the system gives it to a filter.
unsafe fn pass_on(exception: *const EXCEPTION_POINTERS) -> i32 {
    let before = BEFORE.load(Ordering::Acquire);
    // SAFETY: the word is null, which is `None`, or what the system gave as the filter it had.
    let before =
        unsafe { std::mem::transmute::<*mut c_void, LPTOP_LEVEL_EXCEPTION_FILTER>(before) };
    match before {
        // SAFETY: the caller's promise is passed on.
        Some(before) => unsafe { before(exception) },
        None => CONTINUE_SEARCH,
    }
}

/// Whether an exception is an error of the host's own kind, and not a language's or a message.
fn is_error(record: &EXCEPTION_RECORD) -> bool {
    const ERROR: u32 = 0xc000_0000;
    const SOMEBODYS: u32 = 0x2000_0000;
    let code = record.ExceptionCode as u32;
    code & (ERROR | SOMEBODYS) == ERROR
        || matches!(
            record.ExceptionCode,
            EXCEPTION_BREAKPOINT | EXCEPTION_SINGLE_STEP
        )
}

/// Whether the page `page` can be read. The host's kernel reads it here, for which one that is not there
/// is an error and no exception.
pub(super) fn is_there(page: u64) -> bool {
    let (mut byte, mut read) = (0u8, 0usize);
    // SAFETY: the host writes at most the one byte there is room for, and how many it did.
    let done = unsafe {
        ReadProcessMemory(
            GetCurrentProcess(),
            page as *const c_void,
            (&raw mut byte).cast(),
            1,
            &mut read,
        )
    };
    done != 0 && read == 1
}

/// How many bytes the processor's registers take that its system saves with `xsave`, all of which Windows
/// writes on the stack of a thread as it reports an exception to it. AMX alone has 8 KiB.
#[cfg(target_arch = "x86_64")]
pub(super) fn registers_len() -> u64 {
    use std::arch::x86_64::{__cpuid, __cpuid_count};
    const STATES: u32 = 0xd;
    match __cpuid(0).eax {
        most if most >= STATES => __cpuid_count(STATES, 0).ebx.into(),
        _ => 0,
    }
}

/// An ARM64 processor's vector registers are the 128-bit ones here, which are in the context itself.
#[cfg(target_arch = "aarch64")]
pub(super) fn registers_len() -> u64 {
    0
}

/// A kernel's stack is 16 KiB. The report is the registers, the context of 1.2 KiB and a few hundred bytes,
/// and what takes it needs 2 KiB or more, so half of a stack is what is left for the registers beside the
/// calls of the kernel's that led to the touch.
pub(super) fn reports_are_long() -> bool {
    registers_len() > 8 << 10
}

/// The host's kernel copies, for which memory that is not there is an error and no exception.
pub(super) fn try_copy(to: u64, from: u64, length: u64) -> bool {
    let mut read = 0usize;
    // SAFETY: the host looks at both ranges itself, and the kernel says that the bytes at `to` are its to
    // write.
    let done = unsafe {
        ReadProcessMemory(
            GetCurrentProcess(),
            from as *const c_void,
            to as *mut c_void,
            length as usize,
            &mut read,
        )
    };
    done != 0 && read as u64 == length
}

/// Writes what the exception was to the standard error, and what is on the thread's stack.
fn tell(record: &EXCEPTION_RECORD, context: &CONTEXT) {
    let Some(mut last) = Last::words() else {
        return;
    };
    last.begin();
    let code = record.ExceptionCode as u32;
    let _ = write!(last, "exception {code:#010x} in the host's code at ");
    last.place(pc(context));
    if record.ExceptionCode == EXCEPTION_ACCESS_VIOLATION && record.NumberParameters >= 2 {
        let _ = write!(last, ", for address {:#x}", record.ExceptionInformation[1]);
    }
    last.end();
    let sp = sp(context);
    let (mut low, mut high) = (0, 0);
    // SAFETY: room for both.
    unsafe { GetCurrentThreadStackLimits(&mut low, &mut high) };
    let end = crate::interrupt::stack_end(sp).or_else(|| {
        (low as u64..high as u64)
            .contains(&sp)
            .then_some(high as u64)
    });
    if let Some(end) = end {
        last.stack(sp, end, |at| {
            // SAFETY: a word of a page of the thread's stack that can be read.
            is_there(at).then(|| unsafe { (at as *const u64).read_volatile() })
        });
    }
}

pub(super) fn write(line: &[u8]) {
    let to = std::io::stderr().as_raw_handle();
    let mut went = 0;
    // SAFETY: the bytes live for the call.
    unsafe {
        WriteFile(
            to,
            line.as_ptr(),
            line.len() as u32,
            &mut went,
            std::ptr::null_mut(),
        )
    };
}

/// Where the program or library begins that has the function `at` is in.
#[allow(clippy::unnecessary_cast)] // The system has another type for it on ARM64.
fn begins(at: u64) -> Option<u64> {
    let mut base = 0;
    // SAFETY: the call only looks the address up.
    let known = unsafe { RtlLookupFunctionEntry(at as _, &mut base, std::ptr::null_mut()) };
    (!known.is_null()).then_some(base as u64)
}

pub(super) fn is_code(at: u64) -> bool {
    begins(at).is_some()
}

/// The longest path of a file on Windows, with the zero at its end: one cut short has no name of
/// the file any more.
const LONGEST: usize = 32 << 10;

/// Room for one, which costs no memory until it is used: the thread's stack may be nearly full.
struct Path(UnsafeCell<[u16; LONGEST]>);

// SAFETY: only the one there is of `Last` uses it.
unsafe impl Sync for Path {}

static PATH: Path = Path(UnsafeCell::new([0; LONGEST]));

/// Writes which file has the code at `at`, and how far into it. Whether one has.
pub(super) fn name(last: &mut Last, at: u64) -> bool {
    let Some(base) = begins(at) else { return false };
    // SAFETY: only the one there is of `Last` uses the room, and it is as large as is said.
    let path = unsafe {
        let room = PATH.0.get().cast::<u16>();
        let length = GetModuleFileNameW(base as _, room, LONGEST as u32);
        std::slice::from_raw_parts(room, length as usize)
    };
    let file = path.rsplit(|unit| *unit == u16::from(b'\\')).next();
    for letter in char::decode_utf16(file.unwrap_or_default().iter().copied()) {
        let _ = last.write_char(letter.unwrap_or(char::REPLACEMENT_CHARACTER));
    }
    let _ = write!(last, "+{:#x}", at - base);
    true
}

/// Has the thread go on at the kernel's `entry` for its touch of `address`, as `note` asks. What the host
/// could not read from a file is no memory that is missing: the kernel would have the instruction run
/// again and again.
fn ask(record: &EXCEPTION_RECORD, context: &mut CONTEXT, entry: u64, address: u64) -> Option<bool> {
    if record.ExceptionCode != EXCEPTION_ACCESS_VIOLATION {
        return None;
    }
    // As in `taken`: a read, a write, or code.
    let written = match record.ExceptionInformation[0] {
        0 => false,
        1 => true,
        _ => return None,
    };
    let mut state = crate::interrupt::frame(context);
    let goes = crate::interrupt::enter(&mut state, entry, address, written);
    if goes {
        restore(context, &state);
    }
    Some(goes)
}

/// Has the thread go on at `to`, if the fault was the kernel's. Otherwise who had it before gets
/// it. For a thread that is in the kernel nobody does: the host cannot go through the kernel's
/// functions to the one that would, nor asks [`unhandled`], and ends the process.
fn leave(to: Option<Goes>, record: &EXCEPTION_RECORD, context: &mut CONTEXT) -> i32 {
    match to {
        Some(Goes::Asked) => CONTINUE_EXECUTION,
        Some(Goes::To(to)) => {
            // The way out of the kernel returns to where this thread entered it: its second
            // argument. Code that goes on in the kernel has nothing in that register.
            set_second(context, crate::start::entered_from());
            if leaves(to) {
                let hosts = hosts_flags(flags(context));
                set_flags(context, hosts);
            }
            go_on(context, to);
            CONTINUE_EXECUTION
        }
        None => {
            if ends_at_once(record) {
                tell(record, context);
                let exception = EXCEPTION_POINTERS {
                    ExceptionRecord: std::ptr::from_ref(record).cast_mut(),
                    ContextRecord: context,
                };
                // SAFETY: both live until this returns. The process ends whatever the answer is.
                unsafe { pass_on(&exception) };
            }
            CONTINUE_SEARCH
        }
    }
}

#[cfg(target_arch = "x86_64")]
fn pc(context: &CONTEXT) -> u64 {
    context.Rip
}

#[cfg(target_arch = "x86_64")]
fn sp(context: &CONTEXT) -> u64 {
    context.Rsp
}

/// The processor's flags of the thread. After a single step they have no trap flag: Windows takes
/// it out before it tells of the stop that the flag made. With an instruction that cannot run it stays.
#[cfg(target_arch = "x86_64")]
fn flags(context: &CONTEXT) -> u64 {
    context.EFlags.into()
}

#[cfg(target_arch = "aarch64")]
fn flags(context: &CONTEXT) -> u64 {
    context.Cpsr.into()
}

#[cfg(target_arch = "aarch64")]
fn pc(context: &CONTEXT) -> u64 {
    context.Pc
}

#[cfg(target_arch = "aarch64")]
fn sp(context: &CONTEXT) -> u64 {
    context.Sp
}

#[cfg(target_arch = "x86_64")]
fn set_flags(context: &mut CONTEXT, flags: u64) {
    context.EFlags = flags as u32;
}

#[cfg(target_arch = "aarch64")]
fn set_flags(context: &mut CONTEXT, flags: u64) {
    context.Cpsr = flags as u32;
}

/// Gives the thread the registers of `state`.
#[cfg(target_arch = "x86_64")]
fn restore(context: &mut CONTEXT, state: &crate::interrupt::Frame) {
    use crate::interrupt::*;
    context.R15 = state[R15];
    context.R14 = state[R14];
    context.R13 = state[R13];
    context.R12 = state[R12];
    context.Rbp = state[BP];
    context.Rbx = state[BX];
    context.R11 = state[R11];
    context.R10 = state[R10];
    context.R9 = state[R9];
    context.R8 = state[R8];
    context.Rax = state[AX];
    context.Rcx = state[CX];
    context.Rdx = state[DX];
    context.Rsi = state[SI];
    context.Rdi = state[DI];
    context.Rip = state[IP];
    context.EFlags = state[FLAGS] as u32;
    context.Rsp = state[SP];
}

/// Gives the thread the registers of `state`: x0 to x30,
/// the stack pointer, the address and the condition flags.
#[cfg(target_arch = "aarch64")]
fn restore(context: &mut CONTEXT, state: &crate::interrupt::Frame) {
    use crate::interrupt::{PC, PSTATE, SP};
    const NZCV: u64 = 0xf000_0000;
    // SAFETY: both views of the union are the general registers, as words.
    unsafe { context.Anonymous.X.copy_from_slice(&state[..31]) };
    context.Sp = state[SP];
    context.Pc = state[PC];
    context.Cpsr = (context.Cpsr & !(NZCV as u32)) | (state[PSTATE] & NZCV) as u32;
}

/// The register of a call's second argument: rsi, or x1.
fn set_second(context: &mut CONTEXT, value: u64) {
    #[cfg(target_arch = "x86_64")]
    {
        context.Rsi = value;
    }
    #[cfg(target_arch = "aarch64")]
    // SAFETY: both views of the union are the general registers, as words.
    unsafe {
        context.Anonymous.X[1] = value;
    }
}

/// Has the thread go on at `to`, by the way back into the kernel's code where it is that
/// ([`going_on`]). On ARM64 that way goes on at x15.
fn go_on(context: &mut CONTEXT, to: u64) {
    let (at, sp) = going_on(to, sp(context));
    #[cfg(target_arch = "x86_64")]
    {
        context.Rip = at;
        context.Rsp = sp;
    }
    #[cfg(target_arch = "aarch64")]
    {
        context.Pc = at;
        context.Sp = sp;
        // SAFETY: as in `set_second`.
        unsafe { context.Anonymous.X[crate::interrupt::X15] = to };
    }
}
