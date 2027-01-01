//! Interrupts that reach a processor of the kernel while it runs the kernel's own code.
//!
//! A processor of the kernel is a host thread, and an interrupt is a bit in that processor's
//! word ([`crate::time`]). The kernel looks at its word when it turns interrupts on, and a
//! processor that waits in the host or runs a guest's code is brought back for it. One that
//! runs the kernel's own code with interrupts on is brought to it here, as a machine's
//! processor is between two instructions: a processor that spins until another one answers
//! would otherwise wait for ever, and a task could never be preempted in the kernel.
//!
//! The thread is stopped where it is ([`reach`]). If it is in the kernel's code and takes
//! interrupts, its registers go on its stack as the kernel's `struct pt_regs`, below the address
//! it was at (and on x86-64 its flags), and it goes on at the kernel's entry for interrupts
//! (`kernel/interrupt_<processor>.S`), which hands them back when the interrupts are handled.
//! How the registers lie and how the way back reads them is the processor's own
//! (`interrupt_x86_64.rs`, `interrupt_aarch64.rs`).
//!
//! A thread in the host is not stopped: whenever it goes back into the kernel's code, it goes
//! through [`dsx_kernel_back`], which looks at the processor's word after the processor counts
//! as out of the host, and takes what waits there. So whatever a thread was doing when the
//! interrupt came, it takes it before it runs any more of the kernel's code with interrupts
//! on.

use std::io;
use std::ops::Range;
use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard, OnceLock, RwLock};

use crate::image::Stacks;

#[cfg_attr(windows, path = "interrupt.mingw.rs")]
#[cfg_attr(unix, path = "interrupt.posix.rs")]
mod host;

#[cfg_attr(target_arch = "x86_64", path = "interrupt_x86_64.rs")]
#[cfg_attr(target_arch = "aarch64", path = "interrupt_aarch64.rs")]
mod processor;

pub(crate) use host::frame;
pub(crate) use processor::{bring, dsx_kernel_back, resume, Frame, FRAME};
#[cfg(target_arch = "x86_64")]
pub(crate) use processor::{
    AX, BP, BX, CX, DI, DX, FLAGS, IP, R10, R11, R12, R13, R14, R15, R8, R9, SI, SP,
};
#[cfg(target_arch = "aarch64")]
pub(crate) use processor::{PC, PSTATE, SP, X15};

/// A kernel stack is this long, and its last words say whether its processor takes interrupts and
/// which processor that is. The way back into the kernel's code has these numbers in its
/// instructions, so a kernel that says others in its image is not started ([`stacks_in`]). Where
/// the stacks are is the kernel's to say.
const STACK: u64 = 16 << 10;
const IRQS_ON_AT: u64 = 2 * 8;
const PROCESSOR_AT: u64 = 3 * 8;

// What the kernel told of its entry for interrupts ([`told`]): 0 until it does.
static ENTRY: AtomicU64 = AtomicU64::new(0);
static ON: AtomicU64 = AtomicU64::new(0);
static OUT: AtomicU64 = AtomicU64::new(0);
static OUT_FLAGS: AtomicU64 = AtomicU64::new(0);
static OUT_RETURN: AtomicU64 = AtomicU64::new(0);

// The memory the kernel's stacks are in, from where one may begin, its image's code and the range
// of the code it makes, while it runs. [`dsx_kernel_back`] reads the memory's place and size, and
// the next three words, itself.
static MEMORY: AtomicU64 = AtomicU64::new(0);
static MEMORY_SIZE: AtomicU64 = AtomicU64::new(0);
static CODE: [AtomicU64; 2] = [AtomicU64::new(0), AtomicU64::new(0)];
static MADE: [AtomicU64; 2] = [AtomicU64::new(0), AtomicU64::new(0)];
// For each processor: whether its thread is in the host, its word of waiting interrupts, and
// how many processors there are.
static IN_HOST: AtomicPtr<AtomicBool> = AtomicPtr::new(std::ptr::null_mut());
static PENDING: AtomicPtr<AtomicU64> = AtomicPtr::new(std::ptr::null_mut());
static COUNT: AtomicU64 = AtomicU64::new(0);

static INTERRUPTS: AtomicPtr<Interrupts> = AtomicPtr::new(std::ptr::null_mut());
/// Held to read [`INTERRUPTS`] from a thread that is not one of the kernel's processors, which
/// may run on after the kernel ends; held to write while it goes.
static LIVES: RwLock<()> = RwLock::new(());

/// What this module keeps of a kernel while it runs.
pub(crate) struct Interrupts {
    in_host: Box<[AtomicBool]>,
    /// The host thread of each processor, once it has entered the kernel. Held while the
    /// thread is stopped, so that one thread at a time brings it to an interrupt.
    threads: Box<[Mutex<Option<host::Thread>>]>,
    /// For each processor, where the kernel goes on after a fault it may go on from, and its
    /// stack pointer: on x86-64 [`resume`] has the thread find them there.
    #[cfg(target_arch = "x86_64")]
    resumes: Box<[[AtomicU64; 2]]>,
    /// For each processor, the record of a touch on its way to the kernel's stack ([`enter`]). Only
    /// a kernel that takes its touches itself has any.
    touches: OnceLock<Box<[processor::Kept]>>,
    _host: host::Installed,
}

/// Where the kernel's stacks are, one after the other: in its `memory`, or among its mappings, for
/// which it has the addresses `window`. `None` for stacks whose words this host does not look for
/// where the kernel has them.
pub(crate) fn stacks_in(
    stacks: Stacks,
    memory: Range<u64>,
    window: Range<u64>,
) -> Option<Range<u64>> {
    let read = Stacks {
        size: STACK,
        interrupts_on: IRQS_ON_AT,
        processor: PROCESSOR_AT,
        ..stacks
    };
    if stacks != read || stacks.after >= STACK {
        return None;
    }
    let all = if stacks.mapped { window } else { memory };
    let start = all.start.checked_add(stacks.after)?;
    let length = all.end.checked_sub(start)?;
    Some(start..start + (length - length % STACK))
}

impl Interrupts {
    /// Brings `processors` processors of a kernel, whose stacks are in `stacks` ([`stacks_in`]),
    /// whose image's code is `code` and which makes code in `made`, to the interrupts in their
    /// words at `pending`, from now until this is dropped.
    pub(crate) fn new(
        stacks: Range<u64>,
        code: Range<u64>,
        made: Range<u64>,
        pending: *const AtomicU64,
        processors: usize,
    ) -> io::Result<Box<Interrupts>> {
        let interrupts = Box::new(Interrupts {
            in_host: (0..processors).map(|_| AtomicBool::new(false)).collect(),
            threads: (0..processors).map(|_| Mutex::new(None)).collect(),
            #[cfg(target_arch = "x86_64")]
            resumes: (0..processors)
                .map(|_| [AtomicU64::new(0), AtomicU64::new(0)])
                .collect(),
            touches: OnceLock::new(),
            _host: host::Installed::new()?,
        });
        CODE[0].store(code.start, Ordering::Release);
        CODE[1].store(code.end, Ordering::Release);
        MADE[0].store(made.start, Ordering::Release);
        MADE[1].store(made.end, Ordering::Release);
        IN_HOST.store(interrupts.in_host.as_ptr().cast_mut(), Ordering::Release);
        PENDING.store(pending.cast_mut(), Ordering::Release);
        COUNT.store(processors as u64, Ordering::Release);
        MEMORY.store(stacks.start, Ordering::Release);
        MEMORY_SIZE.store(stacks.end - stacks.start, Ordering::Release);
        INTERRUPTS.store(
            std::ptr::from_ref(&*interrupts).cast_mut(),
            Ordering::Release,
        );
        Ok(interrupts)
    }
}

impl Drop for Interrupts {
    fn drop(&mut self) {
        let _going = LIVES.write().unwrap_or_else(|held| held.into_inner());
        INTERRUPTS.store(std::ptr::null_mut(), Ordering::Release);
        MEMORY_SIZE.store(0, Ordering::Release);
        COUNT.store(0, Ordering::Release);
        ENTRY.store(0, Ordering::Release);
        IN_HOST.store(std::ptr::null_mut(), Ordering::Release);
        PENDING.store(std::ptr::null_mut(), Ordering::Release);
    }
}

/// For the kernel's processors, which have all left the kernel before it goes, and for threads
/// that hold [`LIVES`].
fn interrupts() -> Option<&'static Interrupts> {
    // SAFETY: `INTERRUPTS` points at the `Interrupts` of the kernel that runs, which the `run`
    // that made it drops after every processor has left the kernel, under `LIVES`.
    unsafe { INTERRUPTS.load(Ordering::Acquire).as_ref() }
}

fn slot(processor: usize) -> Option<MutexGuard<'static, Option<host::Thread>>> {
    let thread = interrupts()?.threads.get(processor)?;
    Some(thread.lock().unwrap_or_else(|held| held.into_inner()))
}

/// The kernel says where its code takes an interrupt: its host call `interrupt_entry`.
pub(crate) fn told(entry: u64, on: u64, out: u64, flags: u64, ret: u64) {
    ON.store(on, Ordering::Release);
    OUT.store(out, Ordering::Release);
    OUT_FLAGS.store(flags, Ordering::Release);
    OUT_RETURN.store(ret, Ordering::Release);
    ENTRY.store(entry, Ordering::Release);
}

/// The kernel takes touches of its mappings itself from now on: its host call `fault_entry`.
pub(crate) fn take_touches() {
    if let Some(interrupts) = interrupts() {
        interrupts.touches.get_or_init(|| {
            (0..interrupts.in_host.len())
                .map(|_| std::array::from_fn(|_| AtomicU64::new(0)))
                .collect()
        });
    }
}

/// Has the thread of the kernel's code that `state` are the registers of go on at the kernel's `entry`
/// for a touch of `address`, which was a write if `written`: `state` is what the thread is given for
/// that, and its processor's interrupts are off. `false`, with everything as it was, when the stack has
/// no room for the record.
///
/// The thread is in the host's handler of the fault, which on Windows is on the kernel's stack, right
/// below what the code has there. So the record waits in memory of the host's, and the thread writes it
/// to the stack itself once it is out of the handler, on its way to the entry. With its interrupts off
/// nothing makes another record meanwhile.
pub(crate) fn enter(state: &mut Frame, entry: u64, address: u64, written: bool) -> bool {
    interrupts()
        .and_then(|interrupts| interrupts.touches.get()?.get(crate::time::processor()))
        .and_then(|kept| processor::enter(state, kept, entry, address, written))
        .is_some()
}

/// Where the kernel keeps, for its code with its stack pointer at `sp`, whether the processor takes
/// interrupts: any word but 0 there says that it does. A stack pointer that a fault left may be
/// anywhere, so whoever reads the word looks first whether it is there.
pub(crate) fn takes_at(sp: u64) -> Option<u64> {
    stack_end(sp)?.checked_sub(IRQS_ON_AT)
}

/// The calling thread is the kernel's processor `processor` until this is dropped.
pub(crate) struct Begun {
    processor: usize,
}

/// Makes the calling thread one that is brought to the interrupts of `processor`.
pub(crate) fn begin(processor: usize) -> Option<Begun> {
    let mut slot = slot(processor)?;
    *slot = Some(host::Thread::current()?);
    Some(Begun { processor })
}

impl Drop for Begun {
    fn drop(&mut self) {
        if let Some(mut slot) = slot(self.processor) {
            *slot = None;
        }
    }
}

kernel_abi! {
/// Called on a task's stack of the kernel by each of the kernel's calls into the host, before
/// it moves to the host thread's stack: the processor is in the host until it is back through
/// [`dsx_kernel_back`]. It reads two words and writes one.
pub(crate) fn call_entered(_frame: u64) -> u64 {
    #[cfg(all(windows, any(debug_assertions, feature = "callers")))]
    if let Some(left) = LEFT_AT.get(crate::time::processor()) {
        left.store(_frame, Ordering::Relaxed);
    }
    if let Some(flag) =
        interrupts().and_then(|interrupts| interrupts.in_host.get(crate::time::processor()))
    {
        flag.store(true, Ordering::Relaxed);
    }
    crate::start::entered_from()
}
}

/// How many addresses are told of a thread's stack.
#[cfg(windows)]
const TOLD: usize = 32;

/// Where the host's thread of `processor` is, for a report of one that stands still: it is stopped for a moment.
/// The addresses in the kernel's image are counted from where that begins, and those in this program from where it
/// does, so that a build's symbols name them. `None` where the host has no way to look, or nobody runs as it.
#[cfg(windows)]
pub(crate) fn stands(processor: usize) -> Option<String> {
    let _alive = LIVES.read().unwrap_or_else(|held| held.into_inner());
    let in_host = (interrupts()?.in_host.get(processor)?).load(Ordering::SeqCst);
    // Whoever interrupts it has the thread for a moment only.
    let seen = slot(processor)?.as_ref().and_then(host::stands)?;
    let code = CODE[0].load(Ordering::Acquire);
    let in_kernel = |at: u64| match kernel_code(at) {
        true => format!(" vmlinux+{:#x}", at.wrapping_sub(code)),
        false => format!(" {at:#x}"),
    };
    // The kernel's code has frame pointers: each frame begins with the one before and where that goes on.
    let from = match in_host {
        true => LEFT_AT.get(processor)?.load(Ordering::Relaxed),
        false => seen.frame,
    };
    let (mut frame, mut kernel) = (from, String::new());
    for _ in 0..TOLD {
        let (Some(before), Some(back)) = (word(frame), word(frame.wrapping_add(8))) else {
            break;
        };
        kernel += &in_kernel(back);
        if before <= frame {
            break;
        }
        frame = before;
    }
    let host: String = seen
        .host
        .iter()
        .filter(|&&at| at != 0)
        .map(|at| format!(" {at:#x}"))
        .collect();
    let takes = stack_end(from).and_then(|end| word(end - IRQS_ON_AT));
    Some(format!(
        "it is {} at{}, with interrupts {}; the kernel's code: {kernel}; this program's own from its beginning: {host}",
        if in_host { "in the host" } else { "in the kernel's code" },
        in_kernel(seen.at),
        match takes {
            Some(0) => "off",
            Some(_) => "on",
            None => "not known",
        },
    ))
}

/// Where each processor's kernel stack was as it called the host last. Kept only in builds that are to be tested.
#[cfg(windows)]
static LEFT_AT: [AtomicU64; 256] = [const { AtomicU64::new(0) }; 256];

/// An interrupt waits for `processor`: if its thread runs the kernel's code, it is brought to
/// it. The bit is set before this is called.
pub(crate) fn reach(processor: usize) {
    let _alive = LIVES.read().unwrap_or_else(|held| held.into_inner());
    let Some(interrupts) = interrupts() else {
        return;
    };
    // A thread in the host looks at its word before it runs the kernel's code again. The bit
    // was set before this reads, and the thread counts as out of the host before it looks.
    if interrupts
        .in_host
        .get(processor)
        .is_none_or(|flag| flag.load(Ordering::SeqCst))
    {
        return;
    }
    if let Some(slot) = slot(processor) {
        if let Some(thread) = slot.as_ref() {
            host::reach(thread);
        }
    }
}

pub(crate) fn kernel_code(ip: u64) -> bool {
    let within = |range: &[AtomicU64; 2]| {
        (range[0].load(Ordering::Acquire)..range[1].load(Ordering::Acquire)).contains(&ip)
    };
    within(&CODE) || within(&MADE)
}

/// The end of the kernel stack that `sp` is on, if it is in the memory of the kernel's stacks.
pub(crate) fn stack_end(sp: u64) -> Option<u64> {
    let base = MEMORY.load(Ordering::Acquire);
    let offset = sp.checked_sub(base)?;
    if offset >= MEMORY_SIZE.load(Ordering::Acquire) {
        return None;
    }
    Some(base + (offset | (STACK - 1)) + 1)
}

/// Where the kernel stack that `sp` is on begins, below which is something else's memory.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn stack_start(sp: u64) -> Option<u64> {
    stack_end(sp).map(|end| end - STACK)
}

/// The word at `at` of the memory of the kernel's stacks. A kernel that maps its stacks has nothing at
/// some addresses there, so only a word of a stack that is in use is asked for.
pub(crate) fn word(at: u64) -> Option<u64> {
    let base = MEMORY.load(Ordering::Acquire);
    let offset = at.checked_sub(base)?;
    if offset.checked_add(8)? > MEMORY_SIZE.load(Ordering::Acquire) {
        return None;
    }
    // A stack pointer need not be a whole word: a leaf function keeps its frame only as aligned
    // as its locals (`sub rsp, 4`), and the words below it are then written there as they are.
    // SAFETY: the word is in the kernel's memory, which is this process's and committed where
    // the kernel's stacks are.
    Some(unsafe {
        match at % 8 {
            0 => std::ptr::read_volatile(at as *const u64),
            _ => std::ptr::read_unaligned(at as *const u64),
        }
    })
}

fn set_word(at: u64, value: u64) {
    if word(at).is_some() {
        // SAFETY: as for `word`.
        unsafe {
            match at % 8 {
                0 => std::ptr::write_volatile(at as *mut u64, value),
                _ => std::ptr::write_unaligned(at as *mut u64, value),
            }
        }
    }
}

/// Turns off the interrupts of the task whose kernel stack `sp` is on, and says whether they were
/// on. The task's code ran in its program's compartment, and its processor waits in the host.
pub(crate) fn turn_off(sp: u64) -> bool {
    let Some(at) = stack_end(sp).map(|end| end - IRQS_ON_AT) else {
        return false;
    };
    let on = word(at).is_some_and(|word| word != 0);
    set_word(at, 0);
    on
}

/// What a thread had before it was sent to the kernel's entry for interrupts, when the host
/// reports a fault of the thread at the entry itself, with its stack pointer at `sp`: the
/// record there, and its processor takes interrupts again as it did. `None` for a fault
/// anywhere else.
///
/// The entry's first instructions touch no memory, so no fault comes from there. A host that
/// stops a thread from another one may stop it while the host's kernel still handles a fault
/// of the thread's instruction, and the address and stack pointer that [`bring`] gives it then
/// reach the fault's report in place of the instruction's. The fault is the one of the
/// instruction in the record, which is whole at `sp`: nothing below the record touches it.
/// A host that brings a thread to its interrupts from the thread's own handler has no such
/// fault.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn before_entry(ip: u64, sp: u64) -> Option<Frame> {
    let entry = ENTRY.load(Ordering::Acquire);
    if entry == 0 || ip != entry {
        return None;
    }
    let end = stack_end(sp)?;
    let mut frame = [0; processor::FRAME];
    for (index, value) in frame.iter_mut().enumerate() {
        *value = word(sp + index as u64 * 8)?;
    }
    set_word(end - IRQS_ON_AT, 1);
    Some(frame)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What the Linux kernel's own header gives `name`, in words.
    fn linux(name: &str) -> u64 {
        let header = include_str!("linux/arch/hosted/include/asm/stack.h");
        let line = (header.lines())
            .find_map(|line| line.strip_prefix("#define ")?.strip_prefix(name))
            .expect("the header has it");
        line.trim().parse().expect("a number")
    }

    #[test]
    fn fr48_the_words_of_a_linux_stack_are_where_they_were() {
        assert_eq!((STACK, IRQS_ON_AT, PROCESSOR_AT), (16384, 16, 24));
        assert_eq!(linux("HOSTED_STACK_IRQS_ON") * 8, IRQS_ON_AT);
        assert_eq!(linux("HOSTED_STACK_CPU") * 8, PROCESSOR_AT);
        assert_eq!(4096 << linux("THREAD_SIZE_ORDER"), STACK);
        let (memory, window) = (0x4000_0000..0x8000_0000, 0x10_0000_0000..0x20_0000_0000);
        // The whole of the memory, as before the kernel said it.
        assert_eq!(
            stacks_in(Stacks::LINUX, memory.clone(), window),
            Some(memory)
        );
    }

    #[test]
    fn gfr1_a_kernel_says_where_its_stacks_are() {
        let (memory, window) = (0x4000_0000..0x8000_0000, 0x10_0000_0000..0x10_0010_0000);
        let stacks = Stacks {
            after: 4096,
            mapped: true,
            ..Stacks::LINUX
        };
        let within = |stacks| stacks_in(stacks, memory.clone(), window.clone());
        assert_eq!(within(stacks), Some(0x10_0000_1000..0x10_000f_d000));
        for wrong in [
            Stacks {
                size: 32 << 10,
                ..stacks
            },
            Stacks {
                interrupts_on: 8,
                ..stacks
            },
            Stacks {
                processor: 32,
                ..stacks
            },
            Stacks {
                after: 16 << 10,
                ..stacks
            },
        ] {
            assert_eq!(within(wrong), None);
        }
    }
}
