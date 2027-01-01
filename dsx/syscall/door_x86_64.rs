//! The way of a guest thread into the kernel's code in its own compartment, and back, on an x86-64
//! processor.
//!
//! A `syscall` lands in a few instructions of ring 0 beside the system call target. They are at the
//! same address in the process's page tables and in the kernel's, change from one to the other, and
//! put the thread's registers on its kernel stack as the kernel's `struct pt_regs` before the first
//! function of the kernel runs. The way back takes them from there.
//!
//! A touch of memory that the process does not have comes in beside them ([`Doorway::fault`]). It is a
//! page fault, the one exception that the compartment has a handler for ([`gate`]). The processor
//! writes where the thread was into the slot ([`Slot::ist`]). From there on the way is that of a call:
//! the kernel's function is the same for both, and hears of a touch by its error code. Only a write
//! to a page that is not there goes in, and only while the thread is to hear of them
//! ([`Slot::hears`]). Every other fault leaves the compartment at once ([`Doorway::told`]), one of the
//! kernel's own code too ([`Doorway::failed`]).
//!
//! A thread that the host stopped in its own code for an interrupt of the kernel's processor comes in
//! by [`Doorway::interrupt`], with a code that no touch has. The host writes into the slot what the
//! processor would have, and has the thread begin there in ring 0.
//!
//! What they hold while they run:
//!
//! - No lock, and nothing that another thread has, changes. The thread's [`Slot`] and its own kernel
//!   stack are all they write to, and the one word that says where the thread is.
//! - That word says [`INSIDE`] from when the registers and the stack are in the kernel's memory until
//!   the kernel's last function has returned. Outside of that the thread has nothing of the kernel's
//!   to finish.
//! - Before it says that, the word on the kernel stack where the kernel's code notes how far it is
//!   ([`NOTE`]) is made empty. Whoever finishes the work of a thread that ended goes by it, and would
//!   take what work that is over has left there for this one's.
//! - The kernel's code leaves the compartment from the middle of its work by one function
//!   ([`Doorway::out`]), which writes every register into the kernel's memory before the word says
//!   [`OUTSIDE`]: whoever has that memory can go on from there. Where it leaves by a touch or a stop
//!   instead, the host writes them.
//! - A thread that the host sees on its way goes on by itself where it can: behind the `hlt` of the way back
//!   it goes to its own code as its slot says, and behind that of a fault of the kernel's code or of
//!   [`Doorway::out`], where somebody else finished the work meanwhile, it takes the way back with what is on the kernel stack by then
//!   ([`Slot::back`]). To give a processor registers is a call of the hypervisor's. Either way takes the
//!   process's page tables out of the slot before the thread's own code runs, so the host has the processor
//!   forget where they led by what it writes there.
//! - The way back can begin again from the kernel stack at any of its instructions, since it only
//!   reads there. So a thread that is stopped on it needs nothing undone.

use super::*;
use crate::defences::Way;
use crate::x86_64::{ENTRY_PAGE, PAGE, RING0_BASE};
use std::sync::OnceLock;

/// The words [`Doorway::out`] writes, in this order: the registers in the order of
/// [`crate::x86_64::FRAME`] up to the flags, two that are the address and the error code of a page fault
/// where the host writes them and 0 here, and the bases of FS and GS that the thread's own code has.
pub const OUTSIDE_WORDS: usize = 22;
const _: () = assert!(OUTSIDE_WORDS == crate::channel::LEFT_WORDS);

/// The length of the kernel's `struct pt_regs`.
pub const REGISTERS_LEN: u64 = 21 * 8;
/// Where the call's number is in it.
pub const NUMBER_AT: u64 = 15 * 8;
/// The kernel has what the host writes of a thread, from [`Door::state`] on, in as many bytes at a multiple
/// of that, so that it is in one piece of its memory.
pub const TOGETHER: u64 = 256;

/// The thread's registers as the way back takes them from its kernel stack, up from their beginning: the
/// kernel's `struct pt_regs`, of a thread that is in no call. `frame` has them in the order of
/// [`crate::x86_64::FRAME`].
pub(crate) fn on_stack(
    frame: &[u64; crate::x86_64::FRAME.len()],
) -> [u64; REGISTERS_LEN as usize / 8] {
    let [rax, rcx, rdx, rbx, rsp, rbp, rsi, rdi, r8, r9, r10, r11, r12, r13, r14, r15, rip, flags, _, _] =
        *frame;
    const NO_CALL: u64 = u64::MAX;
    [
        r15, r14, r13, r12, rbp, rbx, r11, r10, r9, r8, rax, rcx, rdx, rsi, rdi, NO_CALL, rip,
        USER_CS, flags, rsp, USER_SS,
    ]
}

/// Where the kernel's code notes how far it is with its work, from [`Door::stack`].
pub(crate) const NOTE: u64 = note(said(KERNELS_DOOR, "HOSTED_DOOR_STACK"));

/// What the instructions need of one thread, in a page that ring 0 alone reaches, under the
/// process's tables too. GS leads to it while they run.
#[repr(C, align(16))]
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct Slot {
    /// The processor's error code of a page fault. It and the five words behind it are what the
    /// processor writes for one, down from [`FRAME_END`].
    ///
    /// The kernel's code has its own use for it right before a `hlt` that asks the host for something, with no
    /// touch of memory between the two: the number it rings with ([`crate::Exit::Rings`]). For
    /// [`Doorway::out`] it is the base of FS that the thread's own code has, and `address` that of GS.
    pub code: u64,
    /// What `iretq` takes: where the thread goes on, with which flags and which stack, and ring 3's
    /// selectors. The stack pointer is here on every way in and out.
    pub ip: u64,
    pub cs: u64,
    pub flags: u64,
    pub sp: u64,
    pub ss: u64,
    /// Where that is for ring 0: the address of `ip`.
    pub here: u64,
    /// What CR3 is given on the way in and on the way out. The host writes both before each run
    /// ([`crate::partition::Thread::goes_by`]): on a processor that tells address spaces apart they have the
    /// numbers of the two, and say that what was looked up in either is kept.
    pub kernel_tables: u64,
    pub user_tables: u64,
    pub stack: u64,
    pub state: u64,
    pub enter: u64,
    /// Not 0 when the thread is to leave its compartment before its own code goes on.
    pub asked: u64,
    /// Always 0: the selector that `verw` is given.
    pub none: u16,
    /// Not 0 when a thread behind [`Doorway::failed`] or [`Doorway::gone`] does not go on in the kernel's code, but takes the way
    /// back with the registers on its kernel stack. [`GOES_ON`] behind [`Doorway::gone`] has it go on in that
    /// code instead, where the word on top of its stack says.
    pub back: u16,
    /// Not 0 when the kernel's code in the compartment is to hear of the thread's writes to pages that
    /// are not there.
    pub hears: u32,
    /// The address of the last page fault.
    pub address: u64,
    /// The address of [`FRAME_END`]: the stack that the processor takes for a page fault. It finds it
    /// in the thread's state segment, of which this is the only word there is ([`state_segment`]).
    pub ist: u64,
}

/// What [`Slot::back`] says to a thread that goes on where it left.
pub(crate) const GOES_ON: u16 = 2;

/// Where the words end that the processor writes into a slot. Its stacks begin at a multiple of 16.
pub(crate) const FRAME_END: u64 = std::mem::offset_of!(Slot, ss) as u64 + 8;
const _: () = assert!(FRAME_END == 48 && std::mem::offset_of!(Slot, code) == 0);

/// Where the first of the processor's interrupt stacks is in a state segment, and the segment's last
/// byte's place here. The rest of one is for other stacks, which no gate names, and for ports, of
/// which a program has none: the processor refuses what is behind the end.
const IST1: u64 = 0x24;
pub(crate) const STATE_SEGMENT_LIMIT: u32 = IST1 as u32 + 7;
const _: () = assert!(std::mem::offset_of!(Slot, ist) as u64 + 8 == SLOT);

/// The address of the state segment of the thread whose slot is at `slot`, both for ring 0. It ends
/// where the slot does.
pub(crate) fn state_segment(slot: u64) -> u64 {
    slot + std::mem::offset_of!(Slot, ist) as u64 - IST1
}

/// The length of a slot, and where the slots are: in the compartment, and for ring 0.
pub(crate) const SLOT: u64 = size_of::<Slot>() as u64;
pub(crate) use crate::inside::SLOTS;
pub(crate) const SLOTS_BASE: u64 = RING0_BASE + (1 << 30);
/// How many slots there is room for before the kernel's page tables.
pub(crate) const SLOT_COUNT: usize = ((crate::inside::TOP - SLOTS) / SLOT) as usize;

const _: () = assert!(crate::stop::PLACES <= SLOT_COUNT);
// The kernel's code writes them there.
const _: () = assert!(
    std::mem::offset_of!(Slot, asked) as u64 == said(KERNELS_DOOR, "HOSTED_SLOT_ASKED"),
    "the kernel writes elsewhere that a thread is to leave"
);
const _: () = assert!(
    std::mem::offset_of!(Slot, code) as u64 == said(KERNELS_DOOR, "HOSTED_SLOT_RINGS"),
    "the kernel writes elsewhere which processor it wakes"
);
/// Where in a slot is what `iretq` takes ([`Slot::here`]).
pub(crate) const HERE: u64 = std::mem::offset_of!(Slot, ip) as u64;

/// The flags a program can have. The others are the kernel's to change, and it never does.
pub(crate) const USER_FLAGS: u64 = 0x25_0FD5;
/// The one that always reads as 1.
pub(crate) const FLAGS_FIXED: u64 = 1 << 1;

/// Ring 3's selectors, as every thread has them.
pub(crate) const USER_CS: u64 = crate::x86_64::SELECTOR_USER_CODE as u64;
pub(crate) const USER_SS: u64 = crate::x86_64::SELECTOR_USER_DATA as u64;

/// Where the instructions are in the page of the system call target.
const AT: u64 = 0x200;
const BASE: u64 = RING0_BASE + ENTRY_PAGE + AT;
// The first of them is what the kernel's code goes to by its address.
const _: () = assert!(
    BASE == said(KERNELS_DOOR, "HOSTED_DOOR_OUT"),
    "the kernel leaves its compartment elsewhere"
);

core::arch::global_asm!(
    ".section .rdata,\"dr\"",
    // The compiler may put what names them in another object file than this.
    ".globl dsx_door_begin",
    ".globl dsx_door_leave",
    ".globl dsx_door_last",
    ".globl dsx_door_last_whole",
    ".globl dsx_door_parting",
    ".globl dsx_door_left",
    ".globl dsx_door_parted",
    ".globl dsx_door_out",
    ".globl dsx_door_gone",
    ".globl dsx_door_resumes",
    ".globl dsx_door_resumes_apart",
    ".globl dsx_door_resumes_end",
    ".globl dsx_door_interrupt",
    ".globl dsx_door_fault",
    ".globl dsx_door_seen",
    ".globl dsx_door_heard",
    ".globl dsx_door_told",
    ".globl dsx_door_failed",
    ".globl dsx_door_end",
    ".globl dsx_door_tables_1",
    ".globl dsx_door_tables_2",
    ".globl dsx_door_tables_3",
    ".globl dsx_door_tables_4",
    ".globl dsx_door_tables_5",
    ".globl dsx_door_forget",
    ".globl dsx_door_forgot",
    ".globl dsx_door_guards_1",
    ".globl dsx_door_guards_2",
    ".globl dsx_door_guards_3",
    ".globl dsx_door_guards_4",
    ".globl dsx_door_into_1",
    ".globl dsx_door_into_2",
    ".globl dsx_door_into_3",
    ".globl dsx_door_whole_1",
    ".globl dsx_door_whole_2",
    ".globl dsx_door_whole_3",
    ".globl dsx_door_fills",
    ".globl dsx_door_rounds",
    ".globl dsx_door_of",
    ".globl dsx_door_on",
    ".globl dsx_door_off",
    ".globl dsx_door_fills_again",
    ".globl dsx_door_rounds_again",
    ".globl dsx_door_of_again",
    ".globl dsx_door_on_again",
    // The page has them where a cache line begins too.
    ".balign 64",
    // The kernel's code comes here by its address, with where to write in rdi, where it goes on in rsi and its
    // stack as it is to be then. Nothing changes but rax, rcx and rdx, which no function keeps for whoever
    // calls it: so what the registers have goes on at rsi from each of these instructions.
    "dsx_door_out:",
    "mov [rdi], rax",
    "mov [rdi + 1 * 8], rcx",
    "mov [rdi + 2 * 8], rdx",
    "mov [rdi + 3 * 8], rbx",
    "mov [rdi + 4 * 8], rsp",
    "mov [rdi + 5 * 8], rbp",
    "mov [rdi + 6 * 8], rsi",
    "mov [rdi + 7 * 8], rdi",
    "mov [rdi + 8 * 8], r8",
    "mov [rdi + 9 * 8], r9",
    "mov [rdi + 10 * 8], r10",
    "mov [rdi + 11 * 8], r11",
    "mov [rdi + 12 * 8], r12",
    "mov [rdi + 13 * 8], r13",
    "mov [rdi + 14 * 8], r14",
    "mov [rdi + 15 * 8], r15",
    "mov [rdi + 16 * 8], rsi",
    // No function hands flags over, and it leaves for no fault.
    "mov qword ptr [rdi + 17 * 8], {flags_fixed}",
    "mov qword ptr [rdi + 18 * 8], 0",
    "mov qword ptr [rdi + 19 * 8], 0",
    "mov ecx, {fs_base}",
    "rdmsr",
    "shl rdx, 32",
    "or rax, rdx",
    "mov [rdi + 20 * 8], rax",
    "mov ecx, {own_gs_base}",
    "rdmsr",
    "shl rdx, 32",
    "or rdx, rax",
    "mov [rdi + 21 * 8], rdx",
    "mov rcx, [rdi + 20 * 8]",
    "mov rax, gs:[{state}]",
    "mov dword ptr [rax], {outside}",
    // For the host, which then asks the hypervisor for nothing.
    "mov gs:[{code}], rcx",
    "mov gs:[{address}], rdx",
    // Whoever finishes the work may take the thread to its own code with no way back through here.
    "verw word ptr gs:[{none}]",
    "hlt",
    "dsx_door_gone:",
    "cmp word ptr gs:[{back}], {goes_on}",
    "je dsx_door_resumes",
    "cmp word ptr gs:[{back}], 0",
    "jne 16f",
    "ud2",
    "16:",
    "mov word ptr gs:[{back}], 0",
    "mov rsp, gs:[{stack}]",
    "sub rsp, {registers}",
    "jmp dsx_door_leave",
    // The registers that a function keeps are as they were, and rsi. So up to the last of these the kernel's
    // process can go on where that says, as from any instruction of the way out. It waited meanwhile, and
    // code of the program's may have run on this processor, or this is another one: so the processor is
    // guarded as on the way in, with nothing outside of this stretch, before a branch whose target is not in
    // the instruction.
    "dsx_door_resumes:",
    "mov word ptr gs:[{back}], 0",
    "mov rax, gs:[{state}]",
    "mov dword ptr [rax], {inside}",
    "mov rdi, rsp",
    // From here on the stack is as it was only in rdi.
    "dsx_door_resumes_apart:",
    "dsx_door_guards_4:",
    "call dsx_door_fills_again",
    "mov rdx, [rdi]",
    "lea rsp, [rdi + 8]",
    "dsx_door_into_3:",
    "call 21f",
    "20:",
    "pause",
    "lfence",
    "jmp 20b",
    ".balign 64, 0xCC",
    ".skip 28, 0xCC",
    "21:",
    "mov [rsp], rdx",
    "ret",
    "int3",
    "dsx_door_whole_3:",
    "mov rax, rsp",
    "push {ring0_data}",
    "push rax",
    "pushfq",
    "push {ring0_code}",
    "push rdx",
    "xor eax, eax",
    "iretq",
    // As dsx_door_fills and dsx_door_on.
    ".balign 64, 0xCC",
    "dsx_door_fills_again:",
    "dsx_door_rounds_again:",
    "mov ecx, 12",
    "call 22f",
    "jmp 26f",
    ".balign 64, 0xCC",
    ".skip 27, 0xCC",
    "22:",
    "call 23f",
    "ret",
    "int3",
    ".balign 64, 0xCC",
    ".skip 14, 0xCC",
    "23:",
    "dsx_door_of_again:",
    "mov eax, 7",
    "24:",
    "jmp 25f",
    "nop",
    "25:",
    "sub eax, 1",
    "jnz 24b",
    "sub ecx, 1",
    "jnz 22b",
    "ret",
    "int3",
    ".balign 64, 0xCC",
    ".skip 29, 0xCC",
    "26:",
    "lfence",
    "ret",
    "int3",
    "dsx_door_on_again:",
    "mov ecx, {controls}",
    "rdmsr",
    "or eax, 1",
    "wrmsr",
    "ret",
    "int3",
    "dsx_door_resumes_end:",
    ".balign 16",
    "dsx_door_begin:",
    // The processor changed neither the stack nor GS, and no page of the kernel's is there yet.
    "swapgs",
    "mov gs:[{sp}], rsp",
    "dsx_door_tables_1:",
    "mov rsp, gs:[{kernel_tables}]",
    "mov cr3, rsp",
    "mov rsp, gs:[{stack}]",
    "mov qword ptr [rsp + {note}], 0",
    // `struct pt_regs`, from its end.
    "push {ss}",
    "push qword ptr gs:[{sp}]",
    "push r11",
    "push {cs}",
    "push rcx",
    "push rax",
    "push rdi",
    "push rsi",
    "push rdx",
    "push rcx",
    "push rax",
    "push r8",
    "push r9",
    "push r10",
    "push r11",
    "push rbx",
    "push rbp",
    "push r12",
    "push r13",
    "push r14",
    "push r15",
    // Before any branch whose target is not in the instruction, and before the thread has anything of the
    // kernel's to finish.
    "dsx_door_guards_1:",
    "call dsx_door_fills",
    "mov rdi, rsp",
    "mov rdx, gs:[{enter}]",
    "mov rax, gs:[{state}]",
    "mov dword ptr [rax], {inside}",
    "lea rax, [rip + dsx_door_leave]",
    "push rax",
    // Nothing the thread chose is left in a register for the kernel's code to go wrong with.
    "xor eax, eax",
    "xor ecx, ecx",
    // The second argument: it is a call, and no touch.
    "xor esi, esi",
    "xor r8d, r8d",
    "xor r9d, r9d",
    "xor r10d, r10d",
    "xor r11d, r11d",
    "xor ebx, ebx",
    "xor ebp, ebp",
    "xor r12d, r12d",
    "xor r13d, r13d",
    "xor r14d, r14d",
    "xor r15d, r15d",
    // To the function by a return, which the processor cannot foresee from what the thread did. It is in the
    // upper half of a cache line, where no processor takes it for another branch.
    "dsx_door_into_1:",
    "call 3f",
    "2:",
    "pause",
    "lfence",
    "jmp 2b",
    ".balign 64, 0xCC",
    ".skip 28, 0xCC",
    "3:",
    "mov [rsp], rdx",
    "ret",
    "int3",
    // Where the processor may foresee a return from what the thread did ([`Way::Unforeseen`]): an `iretq` is
    // never foreseen.
    "dsx_door_whole_1:",
    "mov rax, rsp",
    "push {ring0_data}",
    "push rax",
    "pushfq",
    "push {ring0_code}",
    "push rdx",
    "xor eax, eax",
    "iretq",
    "dsx_door_whole_2:",
    "mov rcx, rsp",
    "push {ring0_data}",
    "push rcx",
    "pushfq",
    "push {ring0_code}",
    "push rax",
    "xor eax, eax",
    "xor ecx, ecx",
    "iretq",
    // [`Way::FillsHistory`]: branches that are taken, as many as the processor remembers, so that nothing of
    // the thread's is left there. It is the kernel's clear_bhb_loop(). Each return is in the upper half of a
    // cache line.
    ".balign 64, 0xCC",
    "dsx_door_fills:",
    "dsx_door_rounds:",
    "mov ecx, 12",
    "call 31f",
    "jmp 35f",
    ".balign 64, 0xCC",
    ".skip 27, 0xCC",
    "31:",
    "call 32f",
    "ret",
    "int3",
    ".balign 64, 0xCC",
    ".skip 14, 0xCC",
    "32:",
    "dsx_door_of:",
    "mov eax, 7",
    "33:",
    "jmp 34f",
    "nop",
    "34:",
    "sub eax, 1",
    "jnz 33b",
    "sub ecx, 1",
    "jnz 31b",
    "ret",
    "int3",
    ".balign 64, 0xCC",
    ".skip 29, 0xCC",
    "35:",
    "lfence",
    "ret",
    "int3",
    // [`Way::KeepsApart`]: the control, on while the kernel's code runs. The others that the processor has on
    // stay as they are.
    "dsx_door_on:",
    "mov ecx, {controls}",
    "rdmsr",
    "or eax, 1",
    "wrmsr",
    "ret",
    "int3",
    "dsx_door_off:",
    "mov ecx, {controls}",
    "rdmsr",
    "and eax, -2",
    "wrmsr",
    "ret",
    "int3",
    ".balign 16",
    "dsx_door_leave:",
    // No branch from here on but to where the instruction says.
    "dsx_door_guards_3:",
    "call dsx_door_off",
    // `sysretq` takes the address from rcx and the flags from r11, and no trap or resume flag. It is
    // the shorter way for a call that leaves the rest as it was.
    "cmp qword ptr gs:[{asked}], 0",
    "jne 4f",
    "mov rcx, [rsp + 16 * 8]",
    "cmp rcx, [rsp + 11 * 8]",
    "jne 4f",
    "mov r11, [rsp + 18 * 8]",
    "cmp r11, [rsp + 6 * 8]",
    "jne 4f",
    "test r11d, 0x10100",
    "jnz 4f",
    // At an address that is not a process's it would fail in ring 0.
    "shr rcx, 47",
    "jnz 4f",
    "mov rax, gs:[{state}]",
    "mov dword ptr [rax], {user}",
    "pop r15",
    "pop r14",
    "pop r13",
    "pop r12",
    "pop rbp",
    "pop rbx",
    "pop r11",
    "pop r10",
    "pop r9",
    "pop r8",
    "pop rax",
    "pop rcx",
    "pop rdx",
    "pop rsi",
    "mov rdi, [rsp + 5 * 8]",
    "mov gs:[{sp}], rdi",
    "pop rdi",
    "dsx_door_tables_2:",
    "mov rsp, gs:[{user_tables}]",
    "mov cr3, rsp",
    "mov rsp, gs:[{sp}]",
    // Clears what the kernel's code left in the processor's buffers, where they can be read.
    "verw word ptr gs:[{none}]",
    "swapgs",
    "dsx_door_last:",
    "sysretq",
    // `iretq` takes everything from memory: a signal's handler begins and ends this way, and so does
    // a new program.
    "4:",
    "mov rax, [rsp + 16 * 8]",
    "mov gs:[{ip}], rax",
    "mov rax, [rsp + 18 * 8]",
    "and eax, {user_flags}",
    "or eax, {flags_fixed}",
    "mov gs:[{flags}], rax",
    // A page fault of the kernel's code has the processor write ring 0's there.
    "mov qword ptr gs:[{from}], {cs}",
    "mov qword ptr gs:[{on}], {ss}",
    "mov rax, gs:[{state}]",
    "mov dword ptr [rax], {user}",
    "pop r15",
    "pop r14",
    "pop r13",
    "pop r12",
    "pop rbp",
    "pop rbx",
    "pop r11",
    "pop r10",
    "pop r9",
    "pop r8",
    "pop rax",
    "pop rcx",
    "pop rdx",
    "pop rsi",
    "mov rdi, [rsp + 5 * 8]",
    "mov gs:[{sp}], rdi",
    "pop rdi",
    // It would fail in ring 0 for an address that is not a process's too.
    "cmp qword ptr gs:[{asked}], 0",
    "jne 5f",
    "cmp dword ptr gs:[{ip} + 4], 0x7fff",
    "ja 5f",
    "14:",
    "dsx_door_tables_3:",
    "mov rsp, gs:[{user_tables}]",
    "mov cr3, rsp",
    "mov rsp, gs:[{here}]",
    "verw word ptr gs:[{none}]",
    "swapgs",
    "dsx_door_last_whole:",
    "iretq",
    // The host takes the thread back to its code. GS is the thread's own from here on, so that the
    // host need not ask for it.
    "5:",
    "verw word ptr gs:[{none}]",
    "swapgs",
    "dsx_door_parting:",
    "hlt",
    "dsx_door_left:",
    // The host left the rest to the thread after all. The slot has everything that `iretq` takes.
    "swapgs",
    "dsx_door_parted:",
    "jmp 14b",
    // The host has a processor run this alone, with no thread on its way: rax is CR4 with its global bit
    // the other way round and rcx CR4 as it was. Any change of that bit has the processor forget all it
    // looked up, whatever address space it was of.
    ".balign 16",
    "dsx_door_forget:",
    "mov cr4, rax",
    "mov cr4, rcx",
    "hlt",
    "dsx_door_forgot:",
    // The registers are those of the thread's own code but for the instruction, the flags and the
    // segments. The stack is not used before it is the kernel's.
    ".balign 16",
    "dsx_door_interrupt:",
    "swapgs",
    "mov gs:[{sp}], rsp",
    "dsx_door_tables_4:",
    "mov rsp, gs:[{kernel_tables}]",
    "mov cr3, rsp",
    "mov rsp, gs:[{stack}]",
    // A touch is on the same way from here on.
    "8:",
    "mov qword ptr [rsp + {note}], 0",
    "push {ss}",
    "push qword ptr gs:[{sp}]",
    "push qword ptr gs:[{flags}]",
    "push {cs}",
    "push qword ptr gs:[{ip}]",
    // It is no call.
    "push -1",
    "push rdi",
    "push rsi",
    "push rdx",
    "push rcx",
    "push rax",
    "push r8",
    "push r9",
    "push r10",
    "push r11",
    "push rbx",
    "push rbp",
    "push r12",
    "push r13",
    "push r14",
    "push r15",
    "dsx_door_guards_2:",
    "call dsx_door_fills",
    "mov rdi, rsp",
    "mov rsi, gs:[{code}]",
    "mov rdx, gs:[{address}]",
    "mov rax, gs:[{state}]",
    "mov dword ptr [rax], {inside}",
    "lea rax, [rip + dsx_door_leave]",
    "push rax",
    "mov rax, gs:[{enter}]",
    "xor ecx, ecx",
    "xor r8d, r8d",
    "xor r9d, r9d",
    "xor r10d, r10d",
    "xor r11d, r11d",
    "xor ebx, ebx",
    "xor ebp, ebp",
    "xor r12d, r12d",
    "xor r13d, r13d",
    "xor r14d, r14d",
    "xor r15d, r15d",
    "dsx_door_into_2:",
    "call 7f",
    "6:",
    "pause",
    "lfence",
    "jmp 6b",
    ".balign 64, 0xCC",
    ".skip 28, 0xCC",
    "7:",
    "mov [rsp], rax",
    "ret",
    "int3",
    // The processor's way in for a page fault, with the stack pointer at the slot and every other
    // register as the code had it, ring 3's or the kernel's. GS is still that code's.
    ".balign 16",
    "dsx_door_fault:",
    "mov [rsp + {address}], rax",
    "mov rax, cr2",
    "dsx_door_seen:",
    "xchg [rsp + {address}], rax",
    "dsx_door_heard:",
    "test byte ptr [rsp + {from}], 3",
    "jz 12f",
    "cmp dword ptr [rsp + {hears}], 0",
    "je 9f",
    "test byte ptr [rsp + {code}], {wrote}",
    "jz 9f",
    "test byte ptr [rsp + {code}], {no_new_page}",
    "jz 13f",
    // The host is told. When it changed none of the registers the thread goes on behind this.
    "9:",
    "hlt",
    "dsx_door_told:",
    "add rsp, {ip}",
    "iretq",
    "12:",
    "hlt",
    "dsx_door_failed:",
    "cmp word ptr [rsp + {back}], 0",
    "jne 15f",
    "add rsp, {ip}",
    "iretq",
    // GS leads to the slot, as it does for the kernel's code.
    "15:",
    "mov word ptr [rsp + {back}], 0",
    "mov rsp, [rsp + {stack}]",
    "sub rsp, {registers}",
    "jmp dsx_door_leave",
    "13:",
    "swapgs",
    // The processor does not go on with the thread's own GS before it knows which one it has.
    "lfence",
    "or qword ptr gs:[{asked}], {touch}",
    "dsx_door_tables_5:",
    "mov rsp, gs:[{kernel_tables}]",
    "mov cr3, rsp",
    "mov rsp, gs:[{stack}]",
    // The flags are the thread's yet, but for those that the gate turned off.
    "push {flags_fixed}",
    "popfq",
    "jmp 8b",
    "dsx_door_end:",
    ".text",
    sp = const std::mem::offset_of!(Slot, sp),
    kernel_tables = const std::mem::offset_of!(Slot, kernel_tables),
    user_tables = const std::mem::offset_of!(Slot, user_tables),
    stack = const std::mem::offset_of!(Slot, stack),
    note = const NOTE,
    state = const std::mem::offset_of!(Slot, state),
    enter = const std::mem::offset_of!(Slot, enter),
    asked = const std::mem::offset_of!(Slot, asked),
    ip = const std::mem::offset_of!(Slot, ip),
    flags = const std::mem::offset_of!(Slot, flags),
    none = const std::mem::offset_of!(Slot, none),
    back = const std::mem::offset_of!(Slot, back),
    goes_on = const GOES_ON,
    registers = const REGISTERS_LEN,
    fs_base = const 0xC000_0100u32,
    own_gs_base = const 0xC000_0102u32,
    controls = const 0x48u32,
    ring0_code = const crate::x86_64::SELECTOR_RING0_CODE,
    ring0_data = const crate::x86_64::SELECTOR_RING0_CODE + 8,
    address = const std::mem::offset_of!(Slot, address),
    code = const std::mem::offset_of!(Slot, code),
    here = const std::mem::offset_of!(Slot, here),
    from = const std::mem::offset_of!(Slot, cs),
    on = const std::mem::offset_of!(Slot, ss),
    hears = const std::mem::offset_of!(Slot, hears),
    touch = const ASKED_TOUCH,
    wrote = const FAULT_WROTE,
    no_new_page = const FAULT_THERE | FAULT_BROKEN | FAULT_RAN | FAULT_KEY,
    user_flags = const USER_FLAGS,
    flags_fixed = const FLAGS_FIXED,
    ss = const USER_SS,
    cs = const USER_CS,
    user = const USER,
    inside = const INSIDE,
    outside = const OUTSIDE,
);

extern "C" {
    static dsx_door_begin: u8;
    static dsx_door_leave: u8;
    static dsx_door_last: u8;
    static dsx_door_last_whole: u8;
    static dsx_door_parting: u8;
    static dsx_door_left: u8;
    static dsx_door_parted: u8;
    static dsx_door_out: u8;
    static dsx_door_gone: u8;
    static dsx_door_resumes: u8;
    static dsx_door_resumes_apart: u8;
    static dsx_door_resumes_end: u8;
    static dsx_door_interrupt: u8;
    static dsx_door_fault: u8;
    static dsx_door_seen: u8;
    static dsx_door_heard: u8;
    static dsx_door_told: u8;
    static dsx_door_failed: u8;
    static dsx_door_end: u8;
    static dsx_door_tables_1: u8;
    static dsx_door_tables_2: u8;
    static dsx_door_tables_3: u8;
    static dsx_door_tables_4: u8;
    static dsx_door_tables_5: u8;
    static dsx_door_forget: u8;
    static dsx_door_forgot: u8;
    static dsx_door_guards_1: u8;
    static dsx_door_guards_2: u8;
    static dsx_door_guards_3: u8;
    static dsx_door_guards_4: u8;
    static dsx_door_into_1: u8;
    static dsx_door_into_2: u8;
    static dsx_door_into_3: u8;
    static dsx_door_whole_1: u8;
    static dsx_door_whole_2: u8;
    static dsx_door_whole_3: u8;
    static dsx_door_fills: u8;
    static dsx_door_rounds: u8;
    static dsx_door_of: u8;
    static dsx_door_on: u8;
    static dsx_door_off: u8;
    static dsx_door_fills_again: u8;
    static dsx_door_rounds_again: u8;
    static dsx_door_of_again: u8;
    static dsx_door_on_again: u8;
}

/// The addresses of the instructions, for ring 0.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Doorway {
    /// Where `syscall` lands.
    pub(crate) begin: u64,
    /// Where the way back begins, with the stack pointer at the thread's registers.
    pub(crate) leave: u64,
    /// The way back's last instruction: `sysretq`, with everything as the thread has it.
    pub(crate) last: u64,
    /// The last one of the way for every other thread: `iretq`, with the general registers as the
    /// thread has them and the rest in its slot.
    pub(crate) last_whole: u64,
    /// The `hlt` with which the host takes over the rest of the way back, with the general registers
    /// and GS as the thread has them.
    pub(crate) parting: u64,
    /// Behind it, where the thread goes on by itself, and where GS leads to its slot again.
    pub(crate) left: u64,
    pub(crate) parted: u64,
    /// Where the kernel's code in a compartment goes to leave it, with every register written where rdi
    /// says, [`OUTSIDE_WORDS`] words of the kernel's memory. Whoever has that goes on at the address in rsi.
    pub out: u64,
    /// Behind its `hlt`, where the thread takes the way back once [`Slot::back`] says so.
    pub(crate) gone: u64,
    /// From where to where the thread goes on in the kernel's code after that, with [`GOES_ON`], and between
    /// them from where on its stack pointer is as it was only in rdi.
    pub(crate) resumes: [u64; 3],
    /// Where a thread begins in ring 0 that the host stopped in its own code, with its slot saying
    /// where it was.
    pub(crate) interrupt: u64,
    /// Where the processor begins with a page fault.
    pub(crate) fault: u64,
    /// Where rax has the address of the fault and the slot has rax, and where each is in its place. Up
    /// to there the address is in a register that is the processor's and no thread's own.
    pub(crate) seen: u64,
    pub(crate) heard: u64,
    /// Behind the `hlt` for a fault of the thread's own code that the host is told of, and behind the
    /// one for a fault of the kernel's. The slot says where the thread was and what it touched, and
    /// every register that is not in it is as it was. Behind either the thread goes on where it was.
    pub(crate) told: u64,
    pub(crate) failed: u64,
    pub(crate) end: u64,
    /// Where the way takes the address of other page tables out of the slot. The instruction behind it
    /// gives that to the processor.
    pub(crate) tables: [u64; 5],
    /// Where a processor forgets all it looked up, and behind the `hlt` of that.
    pub(crate) forget: u64,
    pub(crate) forgot: u64,
}

/// The length of the instruction at each of [`Doorway::tables`].
const TAKES_TABLES: u64 = 9;

impl Doorway {
    pub fn get() -> &'static Self {
        static FOUND: OnceLock<Doorway> = OnceLock::new();
        FOUND.get_or_init(|| {
            // Only the addresses of the names are taken.
            let first = &raw const dsx_door_out as u64;
            let at = |name: *const u8| BASE + (name as u64 - first);
            Doorway {
                begin: at(&raw const dsx_door_begin),
                leave: at(&raw const dsx_door_leave),
                last: at(&raw const dsx_door_last),
                last_whole: at(&raw const dsx_door_last_whole),
                parting: at(&raw const dsx_door_parting),
                left: at(&raw const dsx_door_left),
                parted: at(&raw const dsx_door_parted),
                out: at(&raw const dsx_door_out),
                gone: at(&raw const dsx_door_gone),
                resumes: [
                    at(&raw const dsx_door_resumes),
                    at(&raw const dsx_door_resumes_apart),
                    at(&raw const dsx_door_resumes_end),
                ],
                interrupt: at(&raw const dsx_door_interrupt),
                fault: at(&raw const dsx_door_fault),
                seen: at(&raw const dsx_door_seen),
                heard: at(&raw const dsx_door_heard),
                told: at(&raw const dsx_door_told),
                failed: at(&raw const dsx_door_failed),
                end: at(&raw const dsx_door_end),
                tables: [
                    at(&raw const dsx_door_tables_1),
                    at(&raw const dsx_door_tables_2),
                    at(&raw const dsx_door_tables_3),
                    at(&raw const dsx_door_tables_4),
                    at(&raw const dsx_door_tables_5),
                ],
                forget: at(&raw const dsx_door_forget),
                forgot: at(&raw const dsx_door_forgot),
            }
        })
    }

    /// Where a thread at `at` takes the address of the page tables out of its slot once more, when it has
    /// that in its stack pointer and is about to give it to the processor: the slot may say another by now.
    /// Nothing but the stack pointer changes between the two instructions.
    pub(crate) fn takes_tables_again(&self, at: u64) -> Option<u64> {
        let from = at.wrapping_sub(TAKES_TABLES);
        self.tables.contains(&from).then_some(from)
    }

    /// Whether `at` is in [`Doorway::out`], or on the way back from there to that code: all that the kernel's
    /// code goes on with is in the registers, with the address in rsi.
    pub(crate) fn is_going_out(&self, at: u64) -> bool {
        (self.out..self.gone).contains(&at) || (self.resumes[0]..self.resumes[2]).contains(&at)
    }

    /// Whether the stack pointer at `at`, which [`Doorway::is_going_out`], is in rdi.
    pub(crate) fn has_stack_apart(&self, at: u64) -> bool {
        (self.resumes[1]..self.resumes[2]).contains(&at)
    }

    /// Whether `at` is on the way back, where it can begin again.
    pub(crate) fn is_leaving(&self, at: u64) -> bool {
        at == self.parted
            || (self.leave..self.left).contains(&at)
                && ![self.last, self.last_whole, self.parting].contains(&at)
    }

    /// Whether `at` is behind a fault that the host was told of, where only the thread's own code is
    /// left to go on.
    pub(crate) fn is_told(&self, at: u64) -> bool {
        const HALT: u64 = 1;
        (self.told..self.failed - HALT).contains(&at)
    }

    /// Whether `at` is on the way that begins with a page fault, before the kernel's part of it.
    pub(crate) fn is_faulting(&self, at: u64) -> bool {
        (self.fault..self.end).contains(&at)
    }
}

/// The bits of the processor's error code of a page fault: the page is there, it was written to, the
/// code was ring 3's, the tables are not ones, an instruction was taken from it, and its protection key
/// refused it.
const FAULT_THERE: u32 = 1;
pub(crate) const FAULT_WROTE: u32 = 1 << 1;
pub(crate) const FAULT_RING3: u32 = 1 << 2;
const FAULT_BROKEN: u32 = 1 << 3;
const FAULT_RAN: u32 = 1 << 4;
const FAULT_KEY: u32 = 1 << 5;

/// The exception that the compartment has a handler for: a page fault. Every other one leaves it.
pub(crate) const PAGE_FAULT: u8 = 14;
/// Where the table of the handlers is in the page of the system call target, up to its last one's end.
/// Those before it are none.
const GATES_AT: u64 = 0x100;
const GATE: u64 = 16;
const GATES_LEN: u64 = (PAGE_FAULT as u64 + 1) * GATE;
const _: () = assert!(GATES_AT + GATES_LEN <= AT);
/// The address of that table for ring 0, and its last byte's place: what a processor's IDTR holds.
pub(crate) const GATES_REGISTER: (u64, u16) =
    (RING0_BASE + ENTRY_PAGE + GATES_AT, GATES_LEN as u16 - 1);

/// The handler of a page fault as the processor reads it, and where it goes in the page of the system
/// call target: ring 0's code at [`Doorway::fault`], on the first interrupt stack, with interrupts off.
/// A program does not get there by an instruction of its own.
pub(crate) fn gate() -> (usize, [u8; GATE as usize]) {
    const STACK: u64 = 1;
    const INTERRUPT: u64 = 0x8E;
    let to = Doorway::get().fault;
    let low = to & 0xFFFF
        | u64::from(crate::x86_64::SELECTOR_RING0_CODE) << 16
        | STACK << 32
        | INTERRUPT << 40
        | (to >> 16 & 0xFFFF) << 48;
    let mut gate = [0; GATE as usize];
    gate[..8].copy_from_slice(&low.to_le_bytes());
    gate[8..].copy_from_slice(&(to >> 32).to_le_bytes());
    ((GATES_AT + GATES_LEN - GATE) as usize, gate)
}

/// Where the segments' table is in the page of the system call target, and what is in it: ring 0's
/// two, of which a page fault takes the code's, and ring 3's two, which `iretq` looks up there.
/// They are marked as used, so that the processor
/// writes nothing to the page.
const SEGMENTS_AT: u64 = 0x40;
const SEGMENTS: [u64; 5] = [
    0,
    0x00AF_9B00_0000_FFFF,
    0x00CF_9300_0000_FFFF,
    0x00CF_F300_0000_FFFF,
    0x00AF_FB00_0000_FFFF,
];

/// The segments' table as bytes, and where it goes in the page of the system call target.
pub(crate) fn segments() -> (usize, Vec<u8>) {
    let bytes = SEGMENTS.iter().flat_map(|one| one.to_le_bytes()).collect();
    (SEGMENTS_AT as usize, bytes)
}

/// The address of the segments' table for ring 0, and its last byte's place: what a processor's
/// GDTR holds.
pub(crate) const SEGMENTS_REGISTER: (u64, u16) = (
    RING0_BASE + ENTRY_PAGE + SEGMENTS_AT,
    size_of::<[u64; SEGMENTS.len()]>() as u16 - 1,
);
const _: () = assert!(SEGMENTS_AT + SEGMENTS_REGISTER.1 as u64 <= GATES_AT);

/// The instructions for a processor that needs `way`, and where they go in the page of the system call
/// target.
pub(crate) fn instructions(way: Way) -> (usize, Vec<u8>) {
    let (at, bytes) = written();
    let mut bytes = bytes.to_vec();
    // Only the addresses of the names are taken.
    let first = &raw const dsx_door_out as usize;
    let place = |name: *const u8| name as usize - first;
    // A `call`, a `jmp` and a word that is part of one are each an instruction's first byte and four more.
    let mut puts = |at: usize, first: u8, word: u32| {
        bytes[at] = first;
        bytes[at + 1..at + 5].copy_from_slice(&word.to_le_bytes());
    };
    let mut goes = |from: *const u8, how: Option<u8>, to: *const u8| {
        let (from, to) = (place(from), place(to));
        match how {
            Some(how) => puts(from, how, to.wrapping_sub(from + 5) as u32),
            // nop dword ptr [rax + rax]
            None => puts(from, 0x0F, u32::from_le_bytes([0x1F, 0x44, 0, 0])),
        }
    };
    const CALL: Option<u8> = Some(0xE8);
    const JUMP: Option<u8> = Some(0xE9);
    let [fills, on, off] = [
        &raw const dsx_door_fills,
        &raw const dsx_door_on,
        &raw const dsx_door_off,
    ];
    let [fills_again, on_again] = [
        &raw const dsx_door_fills_again,
        &raw const dsx_door_on_again,
    ];
    let (begins, guard, again) = match way {
        Way::Plain | Way::Unforeseen => (None, fills, fills_again),
        Way::FillsHistory { .. } => (CALL, fills, fills_again),
        Way::KeepsApart => (CALL, on, on_again),
    };
    goes(&raw const dsx_door_guards_1, begins, guard);
    goes(&raw const dsx_door_guards_2, begins, guard);
    goes(&raw const dsx_door_guards_4, begins, again);
    let ends = if way == Way::KeepsApart { CALL } else { None };
    goes(&raw const dsx_door_guards_3, ends, off);
    if way == Way::Unforeseen {
        goes(
            &raw const dsx_door_into_1,
            JUMP,
            &raw const dsx_door_whole_1,
        );
        goes(
            &raw const dsx_door_into_2,
            JUMP,
            &raw const dsx_door_whole_2,
        );
        goes(
            &raw const dsx_door_into_3,
            JUMP,
            &raw const dsx_door_whole_3,
        );
    }
    if let Way::FillsHistory { rounds, of } = way {
        // mov ecx, and mov eax.
        puts(place(&raw const dsx_door_rounds), 0xB9, rounds);
        puts(place(&raw const dsx_door_of), 0xB8, of);
        puts(place(&raw const dsx_door_rounds_again), 0xB9, rounds);
        puts(place(&raw const dsx_door_of_again), 0xB8, of);
    }
    (at, bytes)
}

/// The bytes of the instructions as they were written.
fn written() -> (usize, &'static [u8]) {
    // SAFETY: the bytes between the two names are this program's, and never written.
    let bytes = unsafe {
        let begin = &raw const dsx_door_out;
        let len = &raw const dsx_door_end as usize - begin as usize;
        std::slice::from_raw_parts(begin, len)
    };
    assert!(AT as usize + bytes.len() <= PAGE as usize);
    (AT as usize, bytes)
}

/// The bits of CR4 that keep ring 0 from running a process's pages, and from using them by
/// mistake, as far as this processor has them.
pub(crate) fn guards() -> u64 {
    const SMEP: (u32, u64) = (1 << 7, 1 << 20);
    const SMAP: (u32, u64) = (1 << 20, 1 << 21);
    let has = core::arch::x86_64::__cpuid_count(7, 0).ebx;
    [SMEP, SMAP]
        .iter()
        .filter(|(told, _)| has & told != 0)
        .map(|(_, guard)| guard)
        .sum()
}

/// The flags `syscall` turns off: every one that means something to the code that runs next.
pub(crate) const FLAGS_OFF: u64 = 0x25_7FD5;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::x86_64::{Reg, Value};

    #[test]
    fn x_fr2_the_way_in_is_beside_the_system_call_target_and_in_order() {
        let (at, bytes) = written();
        // The target's own four bytes come first.
        assert!(at >= 4 && !bytes.is_empty());
        let way = Doorway::get();
        let order = [
            way.out,
            way.gone,
            way.begin,
            way.leave,
            way.last,
            way.last_whole,
            way.parting,
            way.left,
            way.forget,
            way.forgot,
            way.interrupt,
            way.fault,
            way.seen,
            way.heard,
            way.told,
            way.failed,
            way.end,
        ];
        assert!(order.is_sorted(), "{order:x?}");
        let byte = |at: u64| bytes[(at - BASE) as usize];
        // swapgs, sysretq, iretq, and the two hlt.
        for begins in [way.begin, way.interrupt] {
            assert_eq!([0, 1, 2].map(|n| byte(begins + n)), [0x0F, 0x01, 0xF8]);
        }
        assert_eq!([0, 1, 2].map(|n| byte(way.last + n)), [0x48, 0x0F, 0x07]);
        assert_eq!([0, 1].map(|n| byte(way.last_whole + n)), [0x48, 0xCF]);
        for halted in [way.left, way.gone, way.forgot, way.told, way.failed] {
            assert_eq!(byte(halted - 1), 0xF4);
        }
        for takes in way.tables {
            // `mov rsp, gs:[...]`, and `mov cr3, rsp` behind it.
            assert_eq!([0, 1, 2].map(|n| byte(takes + n)), [0x65, 0x48, 0x8B]);
            let gives = takes + TAKES_TABLES;
            assert_eq!([0, 1, 2].map(|n| byte(gives + n)), [0x0F, 0x22, 0xDC]);
            assert_eq!(way.takes_tables_again(gives), Some(takes));
            assert_eq!(way.takes_tables_again(takes), None);
            assert_eq!(way.takes_tables_again(gives + 3), None);
        }
        assert_eq!(way.parting, way.left - 1);
        // GS is the thread's own again before the first of them.
        let own = [3, 2, 1].map(|n| byte(way.parting - n));
        assert_eq!(own, [0x0F, 0x01, 0xF8]);
    }

    /// `iretq` gives the thread the segments that `sysretq` and the host give it.
    #[test]
    fn x_fr1_the_segments_table_has_what_a_thread_starts_with() {
        let start = crate::x86_64::user_start(0, 0, true, 0);
        for (register, selector) in [(Reg::Cs, USER_CS), (Reg::Ss, USER_SS)] {
            let held = start.iter().find(|(one, _)| *one == register).unwrap().1;
            let Value::Segment(held) = held else { panic!() };
            assert_eq!(u64::from(held.selector), selector);
            let entry = SEGMENTS[selector as usize / 8];
            // The base is 0 and the length the longest.
            assert_eq!(entry & 0xFF0F_00FF_FFFF_FFFF, 0x000F_0000_0000_FFFF);
            assert_eq!((entry >> 40) as u16 & 0xF0FF, held.attributes);
        }
    }

    /// The way in for each processor: it does what that one needs before anything branches, and nothing of
    /// another's. What the host knows the addresses of is the same in all of them.
    #[test]
    fn x_nfr5_the_way_in_guards_the_kernels_branches_as_the_processor_needs() {
        let (at, written) = written();
        let first = &raw const dsx_door_out as usize;
        let place = |name: *const u8| name as usize - first;
        let sites = [
            &raw const dsx_door_guards_1,
            &raw const dsx_door_guards_2,
            &raw const dsx_door_guards_3,
            &raw const dsx_door_into_1,
            &raw const dsx_door_into_2,
            &raw const dsx_door_into_3,
        ]
        .map(place);
        let whole = [
            &raw const dsx_door_whole_1,
            &raw const dsx_door_whole_2,
            &raw const dsx_door_whole_3,
        ]
        .map(place);
        let [fills, on, off, resumes, fills_again, on_again] = [
            &raw const dsx_door_fills,
            &raw const dsx_door_on,
            &raw const dsx_door_off,
            &raw const dsx_door_guards_4,
            &raw const dsx_door_fills_again,
            &raw const dsx_door_on_again,
        ]
        .map(place);
        // Where the call or the jump at `from` leads.
        let leads = |bytes: &[u8], from: usize| {
            let word = i32::from_le_bytes(bytes[from + 1..from + 5].try_into().unwrap());
            (bytes[from], (from + 5).wrapping_add_signed(word as isize))
        };
        const NOTHING: [u8; 5] = [0x0F, 0x1F, 0x44, 0, 0];
        let long = Way::FillsHistory { rounds: 12, of: 7 };
        let short = Way::FillsHistory { rounds: 5, of: 5 };
        for way in [Way::Plain, long, short, Way::KeepsApart, Way::Unforeseen] {
            let (there, bytes) = instructions(way);
            assert_eq!((there, bytes.len()), (at, written.len()));
            let guard = match way {
                Way::Plain | Way::Unforeseen => None,
                Way::FillsHistory { rounds, of } => {
                    let said = [
                        (&raw const dsx_door_rounds, rounds),
                        (&raw const dsx_door_of, of),
                        (&raw const dsx_door_rounds_again, rounds),
                        (&raw const dsx_door_of_again, of),
                    ];
                    for (name, count) in said {
                        assert_eq!(bytes[place(name) + 1..][..4], count.to_le_bytes());
                    }
                    Some(fills)
                }
                Way::KeepsApart => Some(on),
            };
            for site in &sites[..2] {
                match guard {
                    Some(guard) => assert_eq!(leads(&bytes, *site), (0xE8, guard), "{way:?}"),
                    None => assert_eq!(bytes[*site..][..5], NOTHING, "{way:?}"),
                }
            }
            // A thread that waited in the kernel's code has the same before it goes on there.
            match way {
                Way::FillsHistory { .. } => {
                    assert_eq!(leads(&bytes, resumes), (0xE8, fills_again))
                }
                Way::KeepsApart => assert_eq!(leads(&bytes, resumes), (0xE8, on_again)),
                _ => assert_eq!(bytes[resumes..][..5], NOTHING, "{way:?}"),
            }
            match way {
                Way::KeepsApart => assert_eq!(leads(&bytes, sites[2]), (0xE8, off)),
                _ => assert_eq!(bytes[sites[2]..][..5], NOTHING, "{way:?}"),
            }
            for (site, whole) in sites[3..].iter().zip(whole) {
                match way {
                    Way::Unforeseen => assert_eq!(leads(&bytes, *site), (0xE9, whole)),
                    _ => assert_eq!(bytes[*site], 0xE8, "{way:?}"),
                }
            }
        }
    }

    /// Every return on the way is in the upper half of a cache line, and every way out of the kernel's code has
    /// the processor's buffers emptied behind the kernel's last use of them.
    #[test]
    fn x_nfr5_the_ways_returns_and_the_emptied_buffers_are_where_they_have_to_be() {
        let (at, bytes) = written();
        assert_eq!(at % 64, 0);
        let first = &raw const dsx_door_out as usize;
        let place = |name: *const u8| name as usize - first;
        // `ret; int3`, but for the three of the control, which only processors without the fault run.
        let own = place(&raw const dsx_door_on)..place(&raw const dsx_door_leave);
        let again = place(&raw const dsx_door_on_again)..place(&raw const dsx_door_resumes_end);
        let returns: Vec<_> = (bytes.windows(2).enumerate())
            .filter(|(at, two)| **two == [0xC3, 0xCC] && !own.contains(at) && !again.contains(at))
            .map(|(at, _)| at)
            .collect();
        assert_eq!(returns.len(), 9, "{returns:x?}");
        assert!(returns.iter().all(|at| at % 64 >= 32), "{returns:x?}");
        // verw word ptr gs:[none], and what may be between it and the end.
        let none = std::mem::offset_of!(Slot, none) as u8;
        let empties = [0x65, 0x0F, 0x00, 0x2C, 0x25, none, 0, 0, 0];
        let way = Doorway::get();
        for (end, between) in [
            (way.last, 3),
            (way.last_whole, 3),
            (way.parting, 3),
            (way.gone - 1, 0),
        ] {
            let from = (end - BASE) as usize - between - empties.len();
            assert_eq!(bytes[from..][..empties.len()], empties, "{end:#x}");
        }
    }

    #[test]
    fn x_fr2_only_the_last_instruction_of_either_way_back_cannot_begin_again() {
        let way = Doorway::get();
        assert!(way.is_leaving(way.leave) && way.is_leaving(way.last - 1));
        assert!(way.is_leaving(way.last_whole - 1) && way.is_leaving(way.parting - 3));
        for at in [
            way.begin,
            way.last,
            way.last_whole,
            way.parting,
            way.left,
            way.out,
            way.interrupt,
            way.fault,
        ] {
            assert!(!way.is_leaving(at), "{at:#x}");
        }
        assert!(way.is_faulting(way.fault) && !way.is_faulting(way.fault - 1));
        // From behind the one `hlt` up to the other, which is a way of the kernel's code.
        assert!(way.is_told(way.told) && way.is_told(way.failed - 2));
        assert!(!way.is_told(way.told - 1) && !way.is_told(way.failed - 1));
    }

    /// The one handler is entered by the processor alone, in ring 0, on a stack inside the thread's slot.
    #[test]
    fn x_fr33_a_page_fault_is_the_only_exception_with_a_handler_and_no_instruction_calls_it() {
        let (at, gate) = gate();
        assert_eq!(at as u64 + GATE, GATES_AT + u64::from(GATES_REGISTER.1) + 1);
        let word = |from: usize| u16::from_le_bytes([gate[from], gate[from + 1]]);
        let to = [0, 6, 8, 10]
            .iter()
            .rev()
            .fold(0, |to, &from| to << 16 | u64::from(word(from)));
        assert_eq!(to, Doorway::get().fault);
        // The first interrupt stack; present, ring 0's to call, interrupts off.
        assert_eq!((gate[4], gate[5]), (1, 0x8E));
        let code = SEGMENTS[usize::from(word(2)) / 8];
        // Of 64 bits, present, ring 0's, code.
        assert_eq!(code >> 40 & 0x20FF, 0x209B);
        // Its state segment has the stack's address at the end of the slot, and nothing behind it.
        let segment = state_segment(SLOTS_BASE + SLOT);
        assert_eq!(
            segment + u64::from(STATE_SEGMENT_LIMIT) + 1,
            SLOTS_BASE + 2 * SLOT
        );
        assert_eq!((SLOTS_BASE + FRAME_END) % 16, 0);
    }
}
