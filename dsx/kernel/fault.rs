//! A fault in the kernel's code, taken and reported instead of ending the process.
//!
//! The kernel runs as code of the host process, so when it touches memory that is not there
//! or runs an instruction that cannot run, the host tells the process. While a kernel is
//! running, a [`Watch`] takes what the host says. If the instruction is one of the kernel's,
//! in its image or in code that it made as it ran,
//! the fault is written down and the thread is sent out of the kernel the way a halt sends
//! it. The kernel may name one stretch of its code that goes on elsewhere after such a touch
//! of memory ([`go_on`]), and an entry of its own that brings what other touches of its mappings
//! find missing ([`ask_at`]). A fault anywhere else is not the kernel's and is left to whoever had it before.
//! It ends the process, which first says what it was, where, and which places in code are on the
//! thread's stack ([`Last`]): whoever waits for the process only sees a number.

use std::cell::UnsafeCell;
use std::fmt::{self, Write as _};
use std::io;
use std::ops::Range;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

use crate::interrupt::Frame;
#[cfg(target_arch = "aarch64")]
use crate::interrupt::PSTATE as FLAGS_AT;
#[cfg(target_arch = "x86_64")]
use crate::interrupt::{FLAGS as FLAGS_AT, FRAME};

#[cfg_attr(windows, path = "fault.mingw.rs")]
#[cfg_attr(unix, path = "fault.posix.rs")]
mod host;

#[cfg(target_os = "linux")]
pub use host::others_go_to;

/// What the kernel's code did that the processor or the host refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FaultKind {
    /// It read, wrote or ran memory it may not.
    Access,
    /// It ran an instruction that cannot run.
    Instruction,
    /// It divided by zero, or a like error of arithmetic.
    Arithmetic,
    /// It touched something when its stack had no room for what the host writes there then.
    Stack,
    /// It touched memory of its own that the host had none left for: not the kernel's failure.
    HostMemory,
    /// Something else the host reports as a fault.
    Other,
}

/// What the host knew of a fault as it was taken. By the time anybody asks, the thread has other
/// registers, and something else may be at the address.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Seen {
    /// The thread's registers, in the order of the kernel's own frame of them.
    registers: Frame,
    /// The host's number for what happened, and for why it could not read a page if it says that.
    code: u64,
    why: Option<u64>,
    /// What is at the address that was touched, on a host that can be asked there.
    region: Option<Region>,
}

/// What a host's process has at an address, in the host's own numbers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Region {
    start: u64,
    len: u64,
    state: u32,
    protection: u32,
    kind: u32,
    /// Where the allocation or the view begins that it is in.
    allocation: u64,
}

/// One line for whoever looks for the cause: the registers show a wrong address being made, and the
/// host whether there is memory at one that is right.
impl fmt::Display for Seen {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "the host's number for the fault is {:#x}", self.code)?;
        if let Some(why) = self.why {
            write!(f, " for {why:#x}")?;
        }
        if let Some(it) = self.region {
            write!(
                f,
                ", and it has {:#x} bytes from {:#x} at the address, state {:#x}, protection {:#x}, \
                 type {:#x}, of what begins at {:#x}",
                it.len, it.start, it.state, it.protection, it.kind, it.allocation
            )?;
        }
        write!(f, "; registers:")?;
        for (number, value) in self.registers.iter().enumerate() {
            match register(number) {
                "" => write!(f, " x{number} {value:#x}")?,
                name => write!(f, " {name} {value:#x}")?,
            }
        }
        Ok(())
    }
}

/// What the register at place `number` of a frame is called.
#[cfg(target_arch = "x86_64")]
fn register(number: usize) -> &'static str {
    const NAMES: [&str; FRAME] = [
        "r15", "r14", "r13", "r12", "rbp", "rbx", "r11", "r10", "r9", "r8", "rax", "rcx", "rdx",
        "rsi", "rdi", "call", "rip", "cs", "flags", "rsp", "ss",
    ];
    NAMES[number]
}

/// As on x86-64, but nothing for x0 to x30, which are first and have their numbers.
#[cfg(target_arch = "aarch64")]
fn register(number: usize) -> &'static str {
    use crate::interrupt::{PC, PSTATE, SP};
    match number {
        SP => "sp",
        PC => "pc",
        PSTATE => "pstate",
        _ => "",
    }
}

/// A fault in the kernel's code.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Fault {
    pub kind: FaultKind,
    /// Where the instruction is, counted from the start of the kernel's image: the address
    /// the image's own symbols give it. Counted from the start of the kernel's own mappings
    /// when it is in code that the kernel made there (`made`).
    pub at: u64,
    pub made: bool,
    /// The address it touched, when the host says.
    pub address: Option<u64>,
    /// Its stack pointer, and the word there when the stack is the kernel's memory: for a
    /// return that faults, the address it was to return to.
    pub stack: u64,
    pub top: Option<u64>,
    /// The processor's flags as the instruction had them.
    pub flags: u64,
}

impl fmt::Display for Fault {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let what = match self.kind {
            FaultKind::Access => "touched memory it may not",
            FaultKind::Instruction => "ran an instruction that cannot run",
            FaultKind::Arithmetic => "made an error of arithmetic",
            FaultKind::Stack => "had no room on its stack for the host's report of a touch",
            FaultKind::HostMemory => "touched its own memory, and the host had none left for it",
            FaultKind::Other => "faulted",
        };
        match self.made {
            false => write!(f, "the kernel {what} at image offset {:#x}", self.at)?,
            true => write!(f, "code the kernel made {what}, at offset {:#x}", self.at)?,
        }
        if let Some(address) = self.address {
            write!(f, " (address {address:#x})")?;
        }
        write!(f, ", stack pointer {:#x}", self.stack)?;
        if let Some(top) = self.top {
            write!(f, " holding {top:#x}")?;
        }
        write!(f, ", flags {:#x}", self.flags)
    }
}

// One kernel runs in a process, and what the host calls on a fault carries nothing of ours,
// so the image's place and the fault are words that call can read and write.
static IMAGE_START: AtomicU64 = AtomicU64::new(0);
static IMAGE_END: AtomicU64 = AtomicU64::new(0);
// Where the kernel maps memory again, the code it makes as it runs included.
static MAPS_START: AtomicU64 = AtomicU64::new(0);
static MAPS_END: AtomicU64 = AtomicU64::new(0);
static MADE: AtomicBool = AtomicBool::new(false);
static LEAVE: AtomicU64 = AtomicU64::new(0);
// The first fault has the words from here on, which its thread claims with this. `KIND` comes
// last and says that they are whole.
static CLAIMED: AtomicBool = AtomicBool::new(false);
static CLAIMED_FROM: AtomicU64 = AtomicU64::new(0);
static FOLLOWED: AtomicBool = AtomicBool::new(false);
static KIND: AtomicU32 = AtomicU32::new(0);
static AT: AtomicU64 = AtomicU64::new(0);
static ADDRESS: AtomicU64 = AtomicU64::new(0);
// Kept apart from the address: a general protection fault reports `u64::MAX`, which is an
// address like any other.
static HAS_ADDRESS: AtomicBool = AtomicBool::new(false);
static STACK: AtomicU64 = AtomicU64::new(0);
static TOP: AtomicU64 = AtomicU64::new(0);
static HAS_TOP: AtomicBool = AtomicBool::new(false);
static FLAGS: AtomicU64 = AtomicU64::new(0);
static SEEN: Kept = Kept(UnsafeCell::new(None));

/// What was seen of the first fault.
struct Kept(UnsafeCell<Option<Seen>>);

// SAFETY: only the thread that claimed the fault writes it, before `KIND` says that the words are
// whole, and nobody reads it earlier.
unsafe impl Sync for Kept {}

// The code that may touch memory that is not there, and where it goes on when it did.
static MAY_START: AtomicU64 = AtomicU64::new(0);
static MAY_END: AtomicU64 = AtomicU64::new(0);
static GO_ON: AtomicU64 = AtomicU64::new(0);
// Where the kernel brings what a touch of its mappings found missing: 0 until it says so.
static ASKED: AtomicU64 = AtomicU64::new(0);

/// A touch of memory that is not there, by an instruction from `start` up to `end`, has the
/// thread go on at `at` from now on. Until a kernel says so there is no such code.
pub(crate) fn go_on(start: u64, end: u64, at: u64) {
    GO_ON.store(at, Ordering::Release);
    MAY_END.store(end, Ordering::Release);
    MAY_START.store(start, Ordering::Release);
}

/// A read or a write by the kernel's code, with interrupts on, of an address among its mappings that
/// has nothing has the thread go on at the kernel's entry `at` from now on. Until a kernel says so such
/// a touch ends it.
pub(crate) fn ask_at(at: u64) {
    ASKED.store(at, Ordering::Release);
}

/// Whether the host's report of a touch may not fit on a kernel's stack, where it goes. The kernel is told
/// then to touch nothing that may not be there, but to have [`try_copy`] do it.
pub(crate) fn reports_are_long() -> bool {
    host::reports_are_long()
}

/// Copies `length` bytes of this process from `from` to `to`, and says whether it could. What is not there
/// is no fault.
pub(crate) fn try_copy(to: u64, from: u64, length: u64) -> bool {
    host::try_copy(to, from, length)
}

/// Where a thread goes on whose fault [`note`] took.
enum Goes {
    /// At this address, in the kernel's code or out of it.
    To(u64),
    /// At the kernel's entry for a touch: the host has given the thread its registers for that.
    Asked,
}

/// Faults in the kernel's code are taken for as long as this lives.
pub(crate) struct Watch {
    _host: host::Installed,
}

impl Watch {
    /// Takes faults of code in the kernel's `image` and in the range it maps memory in, and
    /// sends the thread to `leave`.
    pub(crate) fn new(image: Range<u64>, maps: Range<u64>, leave: u64) -> io::Result<Watch> {
        KIND.store(0, Ordering::Release);
        FOLLOWED.store(false, Ordering::Release);
        CLAIMED.store(false, Ordering::Release);
        go_on(0, 0, 0);
        ask_at(0);
        LEAVE.store(leave, Ordering::Release);
        MAPS_END.store(maps.end, Ordering::Release);
        MAPS_START.store(maps.start, Ordering::Release);
        IMAGE_END.store(image.end, Ordering::Release);
        IMAGE_START.store(image.start, Ordering::Release);
        match host::Installed::new() {
            Ok(host) => Ok(Watch { _host: host }),
            Err(why) => {
                IMAGE_END.store(0, Ordering::Release);
                MAPS_END.store(0, Ordering::Release);
                Err(why)
            }
        }
    }
}

/// The first fault, on the thread whose it is: who hears of it finds the thread and its stack
/// together. The thread of a fault that followed has nothing to tell.
pub(crate) fn taken_here() -> Option<Fault> {
    taken().filter(|_| CLAIMED_FROM.load(Ordering::Acquire) == crate::start::entered_from())
}

/// The first fault that was taken since the last [`Watch`] began, if one was.
pub(crate) fn taken() -> Option<Fault> {
    let kind = match KIND.load(Ordering::Acquire) {
        0 => return None,
        1 => FaultKind::Access,
        2 => FaultKind::Instruction,
        3 => FaultKind::Arithmetic,
        5 => FaultKind::Stack,
        6 => FaultKind::HostMemory,
        _ => FaultKind::Other,
    };
    Some(Fault {
        kind,
        at: AT.load(Ordering::Acquire),
        made: MADE.load(Ordering::Acquire),
        address: HAS_ADDRESS
            .load(Ordering::Acquire)
            .then(|| ADDRESS.load(Ordering::Acquire)),
        stack: STACK.load(Ordering::Acquire),
        top: HAS_TOP
            .load(Ordering::Acquire)
            .then(|| TOP.load(Ordering::Acquire)),
        flags: FLAGS.load(Ordering::Acquire),
    })
}

/// What the host saw of the fault that [`taken`] says.
pub fn seen() -> Option<Seen> {
    if KIND.load(Ordering::Acquire) == 0 {
        return None;
    }
    // SAFETY: it was written before the word above, and no other fault is written after that.
    unsafe { *SEEN.0.get() }
}

impl Drop for Watch {
    fn drop(&mut self) {
        IMAGE_END.store(0, Ordering::Release);
        MAPS_END.store(0, Ordering::Release);
    }
}

/// Whether a thread that goes on at `to` leaves the kernel, for the host's own code.
fn leaves(to: u64) -> bool {
    to == LEAVE.load(Ordering::Acquire)
}

/// The flags of a thread that leaves the kernel's code with `_kernels`: those that the host's own
/// code has where a function is called. It goes on there and not in the kernel, whose flags are
/// none of its. The host's code copies backwards with the direction flag set, and the trap flag
/// stops it after one instruction, so that the kernel's fault is never told.
#[cfg(target_arch = "x86_64")]
pub(crate) fn hosts_flags(_kernels: u64) -> u64 {
    // Interrupts are on, and the bit beside the first is always set.
    0x202
}

/// As on x86-64. The kernel's code changes no other flags here than the conditions and what kind
/// of jump came last; the rest are the thread's own from before it entered the kernel.
#[cfg(target_arch = "aarch64")]
fn hosts_flags(kernels: u64) -> u64 {
    const CONDITIONS: u64 = 0xf000_0000;
    const JUMP: u64 = 0b11 << 10;
    kernels & !(CONDITIONS | JUMP)
}

/// Where a thread whose fault [`note`] took goes on at `to` with its stack pointer at `sp`: in
/// the kernel's code, it goes there by the way that brings it to the interrupts that wait
/// ([`crate::interrupt::resume`]), unless `to` leaves the kernel.
fn going_on(to: u64, sp: u64) -> (u64, u64) {
    if !leaves(to) {
        if let Some(through) = crate::interrupt::resume(to, sp) {
            return through;
        }
    }
    (to, sp)
}

/// How many bytes one line of a process's last words has at most.
const LINE: usize = 1024;
/// How many places in code of the thread's stack they name, of how many of its words.
const PLACES: usize = 24;
const WORDS: u64 = 1024;

/// The room for one line. It is the process's and not the stack's, which may have little left.
struct Room(UnsafeCell<[u8; LINE]>);

// SAFETY: only who has the one `Last` there ever is touches it.
unsafe impl Sync for Room {}

static ROOM: Room = Room(UnsafeCell::new([0; LINE]));
static SAID: AtomicBool = AtomicBool::new(false);

/// The last words of a process that a fault of the host's code in it ends. Nothing here takes a
/// lock or allocates: the thread may have been anywhere.
struct Last {
    length: usize,
}

impl Last {
    /// One thread at a time has the room, and what goes wrong while it writes is not told.
    fn words() -> Option<Self> {
        (!SAID.swap(true, Ordering::AcqRel)).then_some(Self { length: 0 })
    }

    /// Begins the line.
    fn begin(&mut self) {
        self.length = 0;
        let _ = self.write_str("the kernel's process cannot go on: ");
    }

    /// Writes where `at` is: how far into the kernel, or into which file of the host's.
    fn place(&mut self, at: u64) {
        let start = IMAGE_START.load(Ordering::Acquire);
        if (start..IMAGE_END.load(Ordering::Acquire)).contains(&at) {
            let _ = write!(self, "the kernel+{:#x}", at - start);
        } else if crate::interrupt::kernel_code(at) {
            let start = MAPS_START.load(Ordering::Acquire);
            let _ = write!(self, "code the kernel made+{:#x}", at - start);
        } else if !host::name(self, at) {
            let _ = write!(self, "{at:#x}");
        }
    }

    /// Ends the line, and has the host write it.
    fn end(&mut self) {
        // The line's end has its place also when the rest did not fit.
        self.length = self.length.min(LINE - 1);
        let _ = self.write_str("\n");
        // SAFETY: this is the one there is, and what was written is there.
        let line = unsafe { std::slice::from_raw_parts(ROOM.0.get().cast::<u8>(), self.length) };
        host::write(line);
    }

    /// The line that says which places in code the thread's stack has from `sp` up to `end`: who
    /// called whom, among what older calls left there. `word` reads one of its words.
    ///
    /// The kernel's own calls have a line of their own. Its functions keep the frame pointer of the
    /// one that called them, and so does the host's code that it calls or that a signal has run
    /// over it, whose stack is another one: the first such pointer leads to them.
    fn stack(&mut self, sp: u64, end: u64, word: impl Fn(u64) -> Option<u64>) {
        self.length = 0;
        let _ = self.write_str("the places in code on its stack:");
        let mut found = 0;
        let mut before = 0;
        let mut calls = None;
        for at in (sp.next_multiple_of(8)..end)
            .step_by(8)
            .take(WORDS as usize)
        {
            let Some(value) = word(at) else { break };
            if returns_to(value) || host::is_code(value) {
                // Copies of one place side by side say it once.
                if value != before {
                    let _ = self.write_str(" ");
                    self.place(value);
                    found += 1;
                }
                before = value;
                if found == PLACES {
                    break;
                }
            }
            if calls.is_none() {
                calls = [at, value].into_iter().find(|it| caller(*it).is_some());
            }
        }
        self.end();
        let Some(mut frame) = calls else { return };
        self.length = 0;
        let _ = self.write_str("the kernel's calls:");
        for _ in 0..PLACES {
            let Some((next, place)) = caller(frame) else {
                break;
            };
            let _ = self.write_str(" ");
            self.place(place);
            // Its callers lie further up the same stack.
            if next <= frame {
                break;
            }
            frame = next;
        }
        self.end();
    }
}

impl Drop for Last {
    fn drop(&mut self) {
        SAID.store(false, Ordering::Release);
    }
}

/// The frame before the one at `frame` on a stack of the kernel's, and the place in the kernel's
/// code that called the function whose frame it is. `None` where no frame of the kernel's is.
fn caller(frame: u64) -> Option<(u64, u64)> {
    let place = stack_word(frame.checked_add(8)?)?;
    let next = stack_word(frame)?;
    returns_to(place).then_some((next, place))
}

/// The word at `at` of a kernel stack, wherever a register or another word says that is: a kernel that
/// maps its stacks has nothing between them, and none is there after a stack has run over.
fn stack_word(at: u64) -> Option<u64> {
    crate::interrupt::stack_end(at)?;
    let pages = [at, at.checked_add(7)?].map(|byte| byte / dsx_memory::PAGE * dsx_memory::PAGE);
    if !pages.into_iter().all(host::is_there) {
        return None;
    }
    crate::interrupt::word(at)
}

/// Whether `at` may be where a function of the kernel's goes back to. No call comes right before
/// the first of the kernel's code, whose address is kept for other reasons.
fn returns_to(at: u64) -> bool {
    crate::interrupt::kernel_code(at)
        && [&IMAGE_START, &MAPS_START]
            .iter()
            .all(|start| start.load(Ordering::Acquire) != at)
}

impl fmt::Write for Last {
    fn write_str(&mut self, text: &str) -> fmt::Result {
        let count = text.len().min(LINE - self.length);
        // SAFETY: this is the one there is, and so many bytes are free there.
        unsafe {
            let to = ROOM.0.get().cast::<u8>().add(self.length);
            to.copy_from_nonoverlapping(text.as_ptr(), count);
        }
        self.length += count;
        Ok(())
    }
}

/// Whether `instruction` is the kernel's code, in its image or made as it ran.
#[cfg(windows)]
fn kernel_code(instruction: u64) -> bool {
    let within = |start: &AtomicU64, end: &AtomicU64| {
        (start.load(Ordering::Acquire)..end.load(Ordering::Acquire)).contains(&instruction)
    };
    within(&IMAGE_START, &IMAGE_END) || within(&MAPS_START, &MAPS_END)
}

/// A short line, on the stack of the thread that writes it: the room of [`Last`] stays free for a
/// process that ends meanwhile.
struct Short {
    text: [u8; 128],
    length: usize,
}

impl fmt::Write for Short {
    fn write_str(&mut self, text: &str) -> fmt::Result {
        let room = &mut self.text[self.length..];
        let count = text.len().min(room.len());
        room[..count].copy_from_slice(&text.as_bytes()[..count]);
        self.length += count;
        Ok(())
    }
}

/// Says that another fault followed the first, and where. The words are others than those of
/// [`Fault`], as this line may be out before that one and who looks for the fault's place is to
/// find the first. It takes no lock and allocates nothing:
/// the thread is in the host's handler of the fault.
fn tell_followed(at: u64, made: bool) {
    let mut line = Short {
        text: [0; 128],
        length: 0,
    };
    let _ = match made {
        false => writeln!(
            line,
            "another fault of the kernel followed, at offset {at:#x} of its image"
        ),
        true => writeln!(
            line,
            "another fault followed in code the kernel made, at offset {at:#x}"
        ),
    };
    host::write(&line.text[..line.length]);
}

/// Called by the host's handler. If `instruction` is the kernel's, the fault is written down
/// with what the host has `seen` of it, and the address to continue the thread at is returned. Unless
/// the stack is `whole`, the host wrote past its end to say so, and the kernel does not go on
/// with what it lost there.
///
/// `ask` is called for a touch that the kernel's entry `entry` is to answer ([`ask_at`]), with the
/// entry and the address. It has the thread go on there and says `Some(true)`, says `Some(false)` when
/// the stack has no room for the record, and `None` when the instruction neither read nor wrote. It is
/// only called where the fault would end the kernel otherwise.
///
/// The fault of another processor that comes after the first does not take its place: the first is
/// nearly always the cause. That one followed is said at once, once, and its thread leaves too.
fn note(
    instruction: u64,
    stack: u64,
    mut kind: FaultKind,
    address: Option<u64>,
    seen: impl FnOnce() -> Seen,
    whole: bool,
    ask: impl FnOnce(u64, u64) -> Option<bool>,
) -> Option<Goes> {
    let within = |start: &AtomicU64, end: &AtomicU64| {
        let start = start.load(Ordering::Acquire);
        (start..end.load(Ordering::Acquire))
            .contains(&instruction)
            .then(|| instruction - start)
    };
    let (at, made) = match within(&IMAGE_START, &IMAGE_END) {
        Some(at) => (at, false),
        None => (within(&MAPS_START, &MAPS_END)?, true),
    };
    if matches!(kind, FaultKind::Access)
        && instruction >= MAY_START.load(Ordering::Acquire)
        && instruction < MAY_END.load(Ordering::Acquire)
    {
        if whole {
            return Some(Goes::To(GO_ON.load(Ordering::Acquire)));
        }
        kind = FaultKind::Stack;
    } else if matches!(kind, FaultKind::Access) {
        if let Some((entry, address)) = asked(address, stack) {
            match whole.then(|| ask(entry, address)) {
                Some(Some(true)) => return Some(Goes::Asked),
                Some(None) => {}
                None | Some(Some(false)) => kind = FaultKind::Stack,
            }
        }
    }
    if CLAIMED.swap(true, Ordering::AcqRel) {
        if !FOLLOWED.swap(true, Ordering::AcqRel) {
            tell_followed(at, made);
        }
        return Some(Goes::To(LEAVE.load(Ordering::Acquire)));
    }
    CLAIMED_FROM.store(crate::start::entered_from(), Ordering::Release);
    AT.store(at, Ordering::Release);
    MADE.store(made, Ordering::Release);
    ADDRESS.store(address.unwrap_or(0), Ordering::Release);
    HAS_ADDRESS.store(address.is_some(), Ordering::Release);
    let top = stack_word(stack);
    STACK.store(stack, Ordering::Release);
    TOP.store(top.unwrap_or(0), Ordering::Release);
    HAS_TOP.store(top.is_some(), Ordering::Release);
    let seen = seen();
    FLAGS.store(seen.registers[FLAGS_AT], Ordering::Release);
    // SAFETY: this thread claimed the fault, and nobody reads it until the word below is written.
    unsafe { *SEEN.0.get() = Some(seen) };
    KIND.store(
        match kind {
            FaultKind::Access => 1,
            FaultKind::Instruction => 2,
            FaultKind::Arithmetic => 3,
            FaultKind::Other => 4,
            FaultKind::Stack => 5,
            FaultKind::HostMemory => 6,
        },
        Ordering::Release,
    );
    Some(Goes::To(LEAVE.load(Ordering::Acquire)))
}

/// The kernel's entry for a touch of `address` by its code with its stack pointer at `stack`, and that
/// address, if the kernel has one and the touch is one it answers.
fn asked(address: Option<u64>, stack: u64) -> Option<(u64, u64)> {
    let entry = ASKED.load(Ordering::Acquire);
    if entry == 0 {
        return None;
    }
    let address = address?;
    let maps = MAPS_START.load(Ordering::Acquire)..MAPS_END.load(Ordering::Acquire);
    if !maps.contains(&address) {
        return None;
    }
    let takes = stack_word(crate::interrupt::takes_at(stack)?)?;
    (takes != 0).then_some((entry, address))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Mutex, MutexGuard};

    /// The tests share the words above.
    fn alone() -> MutexGuard<'static, ()> {
        static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());
        ONE_AT_A_TIME
            .lock()
            .unwrap_or_else(|held| held.into_inner())
    }

    fn with_flags(flags: u64) -> Seen {
        let mut registers = [0; crate::interrupt::FRAME];
        registers[FLAGS_AT] = flags;
        Seen {
            registers,
            code: 0xc000_0005,
            why: None,
            region: None,
        }
    }

    /// A wrong address is told from memory that went by the registers it was made of.
    #[test]
    fn nfr5_a_fault_is_told_with_the_registers_and_what_the_host_has_there() {
        let _one = alone();
        let _watch = Watch::new(0x1000..0x2000, 0..0, 0).unwrap();
        assert_eq!(seen(), None);
        let mut first = with_flags(0x246);
        first.registers[0] = 0xabc;
        first.region = Some(Region {
            start: 0x7000,
            len: 0x2000,
            state: 0x1_0000,
            protection: 1,
            kind: 0,
            allocation: 0x6000,
        });
        note(
            0x1010,
            0,
            FaultKind::Access,
            Some(0x7008),
            || first,
            true,
            |_, _| None,
        );
        // One that follows leaves it as it is.
        let second = || with_flags(0);
        note(0x1020, 0, FaultKind::Access, None, second, true, |_, _| {
            None
        });
        assert_eq!(seen(), Some(first));
        let said = seen().unwrap().to_string();
        for part in [
            "is 0xc0000005,",
            "0x2000 bytes from 0x7000 at the address, state 0x10000, protection 0x1,",
            "begins at 0x6000; registers:",
            " 0xabc ",
            " 0x246",
        ] {
            assert!(said.contains(part), "{part}: {said}");
        }
    }

    #[test]
    fn nfr5_a_fault_at_the_highest_address_keeps_its_address() {
        let _one = alone();
        for (kind, address) in [
            (FaultKind::Access, Some(u64::MAX)),
            (FaultKind::Access, None),
            (FaultKind::HostMemory, Some(8)),
        ] {
            let _watch = Watch::new(0x1000..0x2000, 0..0, 0).unwrap();
            note(
                0x1010,
                0,
                kind,
                address,
                || with_flags(0x246),
                true,
                |_, _| None,
            );
            let fault = taken().unwrap();
            assert_eq!((fault.kind, fault.address), (kind, address));
            assert_eq!(fault.flags, 0x246);
        }
    }

    /// The Linux kernel never calls `fault_entry`: its touches go the way they went before there was
    /// one, and nothing of the new way is reached.
    #[test]
    fn nfr1_a_kernel_that_named_no_entry_is_never_asked() {
        let _one = alone();
        let _watch = Watch::new(0x1000..0x2000, 0x10_0000..0x20_0000, 0x77).unwrap();
        let touch = |at| {
            let address = Some(0x10_1000);
            note(
                at,
                0,
                FaultKind::Access,
                address,
                || with_flags(0x246),
                true,
                |_, _| panic!("the kernel named no entry"),
            )
        };
        go_on(0x1000, 0x1008, 0x1800);
        assert!(matches!(touch(0x1000), Some(Goes::To(0x1800))));
        assert_eq!(taken(), None);
        assert!(matches!(touch(0x1010), Some(Goes::To(0x77))));
        assert_eq!(taken().unwrap().kind, FaultKind::Access);

        // Nor is one that has an entry for what the stretch it named touches.
        ask_at(0x1900);
        assert!(matches!(touch(0x1000), Some(Goes::To(0x1800))));
    }
}
