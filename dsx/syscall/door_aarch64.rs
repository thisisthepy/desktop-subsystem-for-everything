//! The way into the kernel's code and back on an ARM64 processor.
//!
//! While a thread runs its own code, the processor's stack pointer for EL1 is the address of the thread's
//! [`Slot`]. An exception of that code comes to the vector for EL0, which has a branch to these
//! instructions in place of its `hvc`. They look what it was. A system call goes in, and so does a write to
//! a page that is not there while the thread is to hear of them ([`Slot::hears`]). Everything else leaves
//! the compartment at once, with every register as the code had it ([`Doorway::tell`]). The kernel's own
//! code is at EL1, whose vectors stay as they are and leave the compartment.
//!
//! The instructions and the slots are in the upper half of the addresses, which has them at the same place
//! for the program and for the kernel ([`crate::inside::aarch64`]). Both halves are changed together: the
//! lower one has the program's memory or the kernel's, with a number for each, so the processor
//! forgets nothing.
//!
//! A thread that the host stopped in its own code for an interrupt of the kernel's processor comes in by
//! [`Doorway::interrupt`]. The host puts where it was into ELR_EL1 and SPSR_EL1, as the processor does.
//!
//! What they hold while they run is what the way of an x86-64 processor holds:
//!
//! - The thread's slot and its own kernel stack are all they write to, and the word that says where the
//!   thread is.
//! - That word says [`INSIDE`] from when the registers are in the kernel's memory, and the note on the
//!   kernel stack is empty, until the kernel's function has returned. It is stored so that whoever sees
//!   it sees what was stored before.
//! - The kernel's code leaves from the middle of its work by [`Doorway::out`] alone, which writes every
//!   register before the word says [`OUTSIDE`].
//! - The way back only reads from the kernel stack, so it can begin again from any of its instructions.
//!   The address of the slot is in TPIDR_EL1 all the time.

use super::*;
use crate::aarch64::{self, EC_DATA_ABORT, EC_SVC, ENTRY, FROM_EL0, PAGE, PSTATE_USER, VECTORS};
use crate::defences_arm64::History;
use crate::inside::aarch64::{KERNEL_SPACE, SLOTS_BASE};
use crate::inside::{SLOTS, TOP};
use std::mem::offset_of;
use std::sync::OnceLock;

/// The words [`Doorway::out`] writes, in this order: x0 to x30, the stack pointer, where the code goes
/// on, its flags and masks as SPSR has them, the syndrome and the address of the last exception.
pub const OUTSIDE_WORDS: usize = 36;

/// The length of the kernel's `struct pt_regs`: x0 to x30, sp, pc, pstate, the call's first argument and
/// its number.
pub const REGISTERS_LEN: u64 = 36 * 8;
const SP: u64 = 31 * 8;
const PC: u64 = 32 * 8;
const FIRST: u64 = 34 * 8;
/// Where the call's number is in it, which is -1 for what is no call.
pub const NUMBER_AT: u64 = 35 * 8;
/// The kernel has what the host writes of a thread, from [`Door::state`] on, in as many bytes at a multiple
/// of that, so that it is in one piece of its memory.
pub const TOGETHER: u64 = 512;
const _: () = assert!(REGISTERS_LEN % 16 == 0);

/// Where the kernel's code notes how far it is with its work, from [`Door::stack`].
pub(crate) const NOTE: u64 = note(said(KERNELS_DOOR, "HOSTED_DOOR_STACK_ARM64"));

/// What the instructions need of one thread, in a page that EL1 alone reaches, under the process's
/// tables too.
#[repr(C, align(16))]
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct Slot {
    /// The first registers of the thread's own code, while the instructions use them.
    pub first: [u64; 4],
    /// What TTBR0_EL1 and TTBR1_EL1 have for the kernel's code, and for the thread's own.
    pub kernel_tables: [u64; 2],
    pub user_tables: [u64; 2],
    pub stack: u64,
    pub state: u64,
    pub enter: u64,
    /// Not 0 when the kernel's code in the compartment is to hear of the thread's writes to pages that
    /// are not there.
    pub hears: u64,
    /// Not 0 when the thread is to leave its compartment before its own code goes on. The host and the
    /// kernel's code write the first, and the way in for a touch the second.
    pub asked: u64,
    pub touched: u64,
    /// Where [`Doorway::ring`] is, for the kernel's code, which has it from here (`direct_arm64.S`).
    pub ring: u64,
    /// What it was called with ([`crate::Exit::Rings`]).
    pub rings: u64,
}
// The kernel has the processors forget by this number what they looked up for its code.
const _: () = assert!(KERNEL_SPACE == said(KERNELS_DOOR, "HOSTED_KERNEL_SPACE"));
const _: () = assert!(offset_of!(Slot, ring) as u64 == said(KERNELS_DOOR, "HOSTED_SLOT_RING"));
const _: () = assert!(offset_of!(Slot, asked) as u64 == said(KERNELS_DOOR, "HOSTED_SLOT_ASKED"));

/// The length of a slot, and how many there is room for before the kernel's page tables.
pub(crate) const SLOT: u64 = size_of::<Slot>() as u64;
pub(crate) const SLOT_COUNT: usize = ((TOP - SLOTS) / SLOT) as usize;
const _: () = assert!(PAGE % SLOT == 0);
#[cfg(any(windows, target_os = "macos"))]
const _: () = assert!(crate::stop::PLACES <= SLOT_COUNT);

/// The address of a slot for EL1.
pub(crate) fn slot_address(place: usize) -> u64 {
    SLOTS_BASE + place as u64 * SLOT
}

/// What the `hvc` says with which a thread leaves for the host to do something before its own code goes on,
/// and the one of [`Doorway::out`]. The vectors' are below them, and [`aarch64::FORGOTTEN`].
pub(crate) const PARTING: u16 = 0x11;
pub(crate) const GONE: u16 = 0x12;
/// The one of [`Doorway::ring`].
pub(crate) const RING: u16 = 0x13;
const _: () = assert!(PARTING > aarch64::FORGOTTEN);

/// Whether an `hvc` that says `number` is one of the way's own.
#[cfg_attr(not(any(windows, target_os = "macos")), allow(dead_code))]
pub(crate) fn is_call(number: u16) -> bool {
    (PARTING..=RING).contains(&number)
}

/// Where the instructions are in the page of the vectors, behind those that have the processor forget.
const AT: u64 = 0x900;
const BASE: u64 = VECTORS + AT;
const _: () = assert!(BASE >= aarch64::FORGET + 0x20);

/// The way back up to the last of the thread's registers, x3 being the slot's address and the stack
/// pointer at the registers.
macro_rules! back {
    () => {
        "
        ldr x4, [sp, {sp_at}]
        msr sp_el0, x4
        ldp x5, x6, [sp, {pc_at}]
        movz x7, {user_low}
        movk x7, {user_high}, lsl 16
        and x6, x6, x7
        msr elr_el1, x5
        msr spsr_el1, x6
        ldr x4, [x3, {state}]
        stlr wzr, [x4]
        ldp x4, x5, [sp]
        ldp x6, x7, [sp, 16]
        stp x4, x5, [x3]
        stp x6, x7, [x3, 16]
        ldp x4, x5, [sp, 32]
        ldp x6, x7, [sp, 48]
        ldp x8, x9, [sp, 64]
        ldp x10, x11, [sp, 80]
        ldp x12, x13, [sp, 96]
        ldp x14, x15, [sp, 112]
        ldp x16, x17, [sp, 128]
        ldp x18, x19, [sp, 144]
        ldp x20, x21, [sp, 160]
        ldp x22, x23, [sp, 176]
        ldp x24, x25, [sp, 192]
        ldp x26, x27, [sp, 208]
        ldp x28, x29, [sp, 224]
        ldr x30, [sp, 240]
        mov sp, x3
        ldp x0, x1, [sp, {user_tables}]
        msr ttbr1_el1, x1
        msr ttbr0_el1, x0
        isb
        ldp x2, x3, [sp, 16]
        ldp x0, x1, [sp]
        "
    };
}

macro_rules! way {
    ($section:literal, $name:literal) => {
        core::arch::global_asm!(
            $section,
            ".p2align 4",
            concat!(".globl ", $name),
            concat!($name, ":"),
            // Where each part begins, from the first instruction on: the fields of `Doorway`.
            ".4byte Ldsx_door_tell - Ldsx_door_begin",
            ".4byte Ldsx_door_told - Ldsx_door_begin",
            ".4byte Ldsx_door_interrupt - Ldsx_door_begin",
            ".4byte Ldsx_door_leave - Ldsx_door_begin",
            ".4byte Ldsx_door_last - Ldsx_door_begin",
            ".4byte Ldsx_door_parting - Ldsx_door_begin",
            ".4byte Ldsx_door_left - Ldsx_door_begin",
            ".4byte Ldsx_door_out - Ldsx_door_begin",
            ".4byte Ldsx_door_gone - Ldsx_door_begin",
            ".4byte Ldsx_door_ring - Ldsx_door_begin",
            ".4byte Ldsx_door_end - Ldsx_door_begin",
            ".4byte Ldsx_door_fills - Ldsx_door_begin",
            "Ldsx_door_begin:",
            "stp x0, x1, [sp]",
            "mrs x0, esr_el1",
            "ubfx x1, x0, 26, 6",
            "cmp x1, {call}",
            "b.eq 1f",
            "cmp x1, {data}",
            "b.ne 9f",
            // It wrote, the cache's maintenance did not, and no table of the tables was missing.
            "tbz x0, 6, 9f",
            "tbnz x0, 8, 9f",
            "tbnz x0, 7, 9f",
            // Nothing leads there, as `aarch64::abort` tells it.
            "ubfx x1, x0, 0, 6",
            "cmp x1, 12",
            "b.hs 9f",
            "ldr x1, [sp, {hears}]",
            "cbz x1, 9f",
            "movz x1, {touch}",
            "str x1, [sp, {touched}]",
            "b 2f",
            "9:",
            "ldp x0, x1, [sp]",
            "Ldsx_door_tell:",
            "hvc {from_el0}",
            "Ldsx_door_told:",
            "eret",
            "dsb nsh",
            "isb",
            "Ldsx_door_interrupt:",
            "stp x0, x1, [sp]",
            "movz x0, 0x8000, lsl 48",
            "b 2f",
            "1:",
            // It is for the kernel's process as long as the thread has no way in.
            "ldr x1, [sp, {enter}]",
            "cbz x1, 9b",
            "movz x0, 0",
            // x0 is what the kernel's function is told of why.
            "2:",
            "stp x2, x3, [sp, 16]",
            "mrs x2, far_el1",
            "mov x3, sp",
            "ldr x1, [x3, {kernel_tables}]",
            "msr ttbr0_el1, x1",
            "ldr x1, [x3, {kernel_tables} + 8]",
            "msr ttbr1_el1, x1",
            "isb",
            "ldr x1, [x3, {stack}]",
            "sub x1, x1, {len}",
            "mov sp, x1",
            "str xzr, [sp, {len} + {note}]",
            "stp x4, x5, [sp, 32]",
            "stp x6, x7, [sp, 48]",
            "stp x8, x9, [sp, 64]",
            "stp x10, x11, [sp, 80]",
            "stp x12, x13, [sp, 96]",
            "stp x14, x15, [sp, 112]",
            "stp x16, x17, [sp, 128]",
            "stp x18, x19, [sp, 144]",
            "stp x20, x21, [sp, 160]",
            "stp x22, x23, [sp, 176]",
            "stp x24, x25, [sp, 192]",
            "stp x26, x27, [sp, 208]",
            "stp x28, x29, [sp, 224]",
            "ldp x4, x5, [x3]",
            "ldp x6, x7, [x3, 16]",
            "stp x4, x5, [sp]",
            "stp x6, x7, [sp, 16]",
            // A call's number, and -1 for what is none.
            "cmp x0, 0",
            "csinv x8, x8, xzr, eq",
            "stp x4, x8, [sp, {first}]",
            "mrs x4, sp_el0",
            "mrs x5, elr_el1",
            "mrs x6, spsr_el1",
            "stp x30, x4, [sp, 240]",
            "stp x5, x6, [sp, {pc_at}]",
            "ldr x4, [x3, {state}]",
            "movz w5, {inside}",
            "stlr w5, [x4]",
            "ldr x16, [x3, {enter}]",
            "adr x30, Ldsx_door_leave",
            "mov x1, x0",
            "mov x0, sp",
            // Nothing the thread chose is left in a register for the kernel's code to go wrong with.
            "movz x3, 0",
            "movz x4, 0",
            "movz x5, 0",
            "movz x6, 0",
            "movz x7, 0",
            "movz x8, 0",
            "movz x9, 0",
            "movz x10, 0",
            "movz x11, 0",
            "movz x12, 0",
            "movz x13, 0",
            "movz x14, 0",
            "movz x15, 0",
            "movz x17, 0",
            "movz x18, 0",
            "movz x19, 0",
            "movz x20, 0",
            "movz x21, 0",
            "movz x22, 0",
            "movz x23, 0",
            "movz x24, 0",
            "movz x25, 0",
            "movz x26, 0",
            "movz x27, 0",
            "movz x28, 0",
            "movz x29, 0",
            // Before any branch whose target is not in the instruction: the branches that the processor remembers
            // are these, and none of the thread's ([`History::Fills`], the kernel's own loop for it).
            "Ldsx_door_fills:",
            "movz x17, 132",
            "8:",
            "b 7f",
            "7:",
            "subs x17, x17, 1",
            "b.ne 8b",
            "dsb nsh",
            "isb",
            "br x16",
            "dsb nsh",
            "isb",
            "Ldsx_door_leave:",
            "mrs x3, tpidr_el1",
            "ldp x4, x5, [x3, {asked}]",
            "orr x4, x4, x5",
            "cbnz x4, 5f",
            back!(),
            "Ldsx_door_last:",
            "eret",
            // What is behind it is not run ahead of it.
            "dsb nsh",
            "isb",
            "5:",
            back!(),
            // The host does what there is to do, and then the thread goes on behind this.
            "Ldsx_door_parting:",
            "hvc {parting}",
            "Ldsx_door_left:",
            "eret",
            "dsb nsh",
            "isb",
            "Ldsx_door_out:",
            "stp x0, x1, [x0]",
            "stp x2, x3, [x0, 16]",
            "stp x4, x5, [x0, 32]",
            "stp x6, x7, [x0, 48]",
            "stp x8, x9, [x0, 64]",
            "stp x10, x11, [x0, 80]",
            "stp x12, x13, [x0, 96]",
            "stp x14, x15, [x0, 112]",
            "stp x16, x17, [x0, 128]",
            "stp x18, x19, [x0, 144]",
            "stp x20, x21, [x0, 160]",
            "stp x22, x23, [x0, 176]",
            "stp x24, x25, [x0, 192]",
            "stp x26, x27, [x0, 208]",
            "stp x28, x29, [x0, 224]",
            "mov x1, sp",
            "stp x30, x1, [x0, 240]",
            // Whoever goes on does so behind the call that got here.
            "mrs x1, nzcv",
            "mrs x2, daif",
            "orr x1, x1, x2",
            "stp x30, x1, [x0, {pc_at}]",
            "mrs x1, esr_el1",
            "mrs x2, far_el1",
            "stp x1, x2, [x0, {first}]",
            "mrs x3, tpidr_el1",
            "ldr x3, [x3, {state}]",
            "movz w4, {outside}",
            "stlr w4, [x3]",
            "hvc {gone}",
            "Ldsx_door_gone:",
            "udf 0",
            // The host reads the number in the slot: to ask for a register is a call of the hypervisor's.
            "Ldsx_door_ring:",
            "mrs x1, tpidr_el1",
            "str x0, [x1, {rings}]",
            "hvc {ring}",
            "ret",
            "Ldsx_door_end:",
            ".text",
            call = const EC_SVC,
            data = const EC_DATA_ABORT,
            hears = const offset_of!(Slot, hears),
            rings = const offset_of!(Slot, rings),
            touch = const ASKED_TOUCH,
            touched = const offset_of!(Slot, touched),
            from_el0 = const FROM_EL0,
            kernel_tables = const offset_of!(Slot, kernel_tables),
            user_tables = const offset_of!(Slot, user_tables),
            stack = const offset_of!(Slot, stack),
            state = const offset_of!(Slot, state),
            enter = const offset_of!(Slot, enter),
            asked = const offset_of!(Slot, asked),
            len = const REGISTERS_LEN,
            note = const NOTE,
            sp_at = const SP,
            pc_at = const PC,
            first = const FIRST,
            user_low = const PSTATE_USER & 0xFFFF,
            user_high = const PSTATE_USER >> 16,
            inside = const INSIDE,
            outside = const OUTSIDE,
            parting = const PARTING,
            gone = const GONE,
            ring = const RING,
        );
    };
}
const _: () = assert!(PSTATE_USER >> 32 == 0 && USER == 0);

#[cfg(windows)]
way!(".section .rdata,\"dr\"", "dsx_door_way");
#[cfg(target_vendor = "apple")]
way!(".section __TEXT,__const", "_dsx_door_way");
#[cfg(not(any(windows, target_vendor = "apple")))]
way!(".section .rodata,\"a\"", "dsx_door_way");

const PARTS: usize = 12;

extern "C" {
    /// Where the parts begin, and then the instructions.
    static dsx_door_way: [u32; PARTS];
}

/// The addresses of the instructions, for EL1.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Doorway {
    /// Where the vector for EL0 leads.
    pub(crate) begin: u64,
    /// The `hvc` for what the host is told of, and behind it, where the thread goes on where it was.
    pub(crate) tell: u64,
    pub(crate) told: u64,
    /// Where a thread begins at EL1 that the host stopped in its own code.
    pub(crate) interrupt: u64,
    /// Where the way back begins, with the stack pointer at the thread's registers.
    pub(crate) leave: u64,
    /// Its last instruction, `eret`, with everything as the thread has it.
    pub(crate) last: u64,
    /// The `hvc` of a thread that has something to do first, with everything as the thread has it, and
    /// behind it, where the thread goes on.
    pub(crate) parting: u64,
    pub(crate) left: u64,
    /// A function of the kernel's code in a compartment: it leaves the compartment, with every register
    /// written where its argument says, [`OUTSIDE_WORDS`] words of the kernel's memory.
    pub out: u64,
    /// Behind its `hvc`.
    pub(crate) gone: u64,
    /// A function of the kernel's code in a compartment: the host is to wake what has the number that is
    /// its argument, and it returns.
    pub ring: u64,
    pub(crate) end: u64,
}

impl Doorway {
    pub fn get() -> &'static Self {
        static FOUND: OnceLock<Doorway> = OnceLock::new();
        FOUND.get_or_init(|| {
            // SAFETY: the words are this program's, and never written.
            let [tell, told, interrupt, leave, last, parting, left, out, gone, ring, end, _] =
                unsafe { dsx_door_way }.map(|from| BASE + u64::from(from));
            Doorway {
                begin: BASE,
                tell,
                told,
                interrupt,
                leave,
                last,
                parting,
                left,
                out,
                gone,
                ring,
                end,
            }
        })
    }

    /// Whether `at` is an `hvc` of the way. As with [`aarch64::is_hvc`] the processor goes on behind it.
    pub(crate) fn is_hvc(&self, at: u64) -> bool {
        [self.tell, self.parting, self.gone - 4, self.ring + 8].contains(&at)
    }

    /// Whether `at` is in [`Doorway::ring`], which is the kernel's own work: its result is not used, and
    /// whoever goes on for a thread that is gone does so where it returns to.
    pub(crate) fn is_ringing(&self, at: u64) -> bool {
        (self.ring..self.end).contains(&at)
    }

    /// Whether `at` is an `eret` where everything is as the thread has it but for where it goes on, which
    /// ELR_EL1 and SPSR_EL1 say.
    pub(crate) fn is_return(&self, at: u64) -> bool {
        [self.told, self.last, self.left].contains(&at)
    }

    /// Whether `at` is on the way back, where it can begin again.
    pub(crate) fn is_leaving(&self, at: u64) -> bool {
        (self.leave..self.left).contains(&at) && at != self.last && at != self.parting
    }
}

/// The instructions for processors that need `history`, and where they go in the page of the vectors.
pub(crate) fn instructions(history: History) -> (usize, Vec<u8>) {
    let (at, bytes) = written();
    let mut bytes = bytes.to_vec();
    // SAFETY: the words are this program's, and never written.
    let fills = unsafe { dsx_door_way }[PARTS - 1] as usize;
    let mut puts = |word: usize, code: u32| {
        bytes[fills + 4 * word..][..4].copy_from_slice(&code.to_le_bytes());
    };
    const BRANCH: u32 = 0x1400_0000;
    match history {
        // movz x17
        History::Fills(count) => puts(0, 0xD280_0011 | u32::from(count) << 5),
        // clearbhb, and to the isb.
        History::Clears => {
            puts(0, 0xD503_22DF);
            puts(1, BRANCH | 4);
        }
        // To what is behind the isb.
        History::Apart => puts(0, BRANCH | 6),
    }
    (at, bytes)
}

/// The bytes of the instructions as they were written.
fn written() -> (usize, &'static [u8]) {
    let way = Doorway::get();
    let len = (way.end - way.begin) as usize;
    assert!(AT as usize + len <= PAGE as usize);
    // SAFETY: the instructions follow the words, are this program's and are never written.
    let bytes = unsafe {
        let words = &raw const dsx_door_way;
        std::slice::from_raw_parts(words.add(1).cast::<u8>(), len)
    };
    (AT as usize, bytes)
}

/// The vector for an exception of the code at EL0 that leads here, and where it goes in the page of the
/// vectors: a branch in place of the `hvc`.
pub(crate) fn vector() -> (usize, u32) {
    let at = u64::from(FROM_EL0) * ENTRY;
    (at as usize, 0x1400_0000 | ((AT - at) as u32 / 4))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::collections::HashMap;

    pub(crate) const KERNEL: [u64; 2] = [0x1_0000_0010_0000, 0x10_4000];
    pub(crate) const PROGRAM: [u64; 2] = [aarch64::TOP_TABLE, aarch64::EL1_TOP_TABLE];
    pub(crate) const STACK: u64 = 0x1_2345_3800;
    pub(crate) const STATE: u64 = 0x1_2345_6000;
    pub(crate) const ENTER: u64 = 0x1_2340_0000;
    pub(crate) const REGISTERS: u64 = STACK - REGISTERS_LEN;

    /// The system registers by the bits that name them in an instruction (op0 to op2).
    pub(crate) const TTBR0: u32 = 0xC100;
    pub(crate) const TTBR1: u32 = 0xC101;
    pub(crate) const SPSR: u32 = 0xC200;
    pub(crate) const ELR: u32 = 0xC201;
    pub(crate) const SP_EL0: u32 = 0xC208;
    pub(crate) const ESR: u32 = 0xC290;
    pub(crate) const FAR: u32 = 0xC300;
    pub(crate) const TPIDR: u32 = 0xC684;
    const NZCV: u32 = 0xDA10;
    const DAIF: u32 = 0xDA11;

    /// A processor at EL1 that knows the instructions of the way, and of the memory only which tables lead
    /// to it.
    #[derive(Clone)]
    pub(crate) struct Cpu {
        pub(crate) x: [u64; 31],
        pub(crate) sp: u64,
        pub(crate) pc: u64,
        pub(crate) system: HashMap<u32, u64>,
        pub(crate) memory: HashMap<u64, u64>,
        /// Which way it is.
        pub(crate) history: History,
    }

    /// How the instructions are left.
    #[derive(Debug, PartialEq, Eq)]
    pub(crate) enum Left {
        /// To the kernel's function.
        Enters,
        /// By `eret`, or by the `hvc` with this number.
        Returns,
        Tells(u16),
    }

    impl Cpu {
        /// A thread's code, whose registers all have something else, just raised an exception.
        pub(crate) fn raised(syndrome: u64) -> Self {
            let slot = slot_address(3);
            let mut cpu = Cpu {
                x: std::array::from_fn(|n| 0x1111_0000 + n as u64),
                sp: slot,
                pc: BASE,
                system: HashMap::from([
                    (TTBR0, PROGRAM[0]),
                    (TTBR1, PROGRAM[1]),
                    (SPSR, 0x6000_0000),
                    (ELR, 0x40_1000),
                    (SP_EL0, 0x7F_0000),
                    (ESR, syndrome),
                    (FAR, 0x70_0008),
                    (TPIDR, slot),
                    (NZCV, 0),
                    (DAIF, 0x3C0),
                ]),
                memory: HashMap::new(),
                history: History::Apart,
            };
            for (at, word) in [
                (offset_of!(Slot, kernel_tables), KERNEL[0]),
                (offset_of!(Slot, kernel_tables) + 8, KERNEL[1]),
                (offset_of!(Slot, user_tables), PROGRAM[0]),
                (offset_of!(Slot, user_tables) + 8, PROGRAM[1]),
                (offset_of!(Slot, stack), STACK),
                (offset_of!(Slot, state), STATE),
                (offset_of!(Slot, enter), ENTER),
                (offset_of!(Slot, hears), 0),
                (offset_of!(Slot, asked), 0),
                (offset_of!(Slot, touched), 0),
            ] {
                cpu.memory.insert(slot + at as u64, word);
            }
            cpu.memory.insert(STACK + NOTE, 99);
            cpu
        }

        fn set(&mut self, field: usize, word: u64) {
            self.memory.insert(self.system[&TPIDR] + field as u64, word);
        }

        /// The slots are there under either tables, and the kernel's memory under its own alone.
        fn reaches(&self, at: u64) {
            assert_eq!(at % 8, 0, "{at:#x}");
            if !(SLOTS_BASE..SLOTS_BASE + (TOP - SLOTS)).contains(&at) {
                let tables = [self.system[&TTBR0], self.system[&TTBR1]];
                assert_eq!(tables, KERNEL, "{at:#x} is the kernel's");
            }
        }

        fn word(&self, at: u64) -> u64 {
            self.reaches(at);
            *self
                .memory
                .get(&at)
                .unwrap_or_else(|| panic!("nothing was put at {at:#x}"))
        }

        fn put(&mut self, at: u64, word: u64) {
            self.reaches(at);
            self.memory.insert(at, word);
        }

        /// A register by its number, of which the last is always 0.
        fn get(&self, n: u32) -> u64 {
            self.x.get(n as usize).copied().unwrap_or(0)
        }

        fn write(&mut self, n: u32, value: u64) {
            if let Some(x) = self.x.get_mut(n as usize) {
                *x = value;
            }
        }

        /// The same where the last is the stack pointer.
        fn or_sp(&self, n: u32) -> u64 {
            if n == 31 {
                self.sp
            } else {
                self.get(n)
            }
        }

        /// Runs one instruction. What it left by, if it did.
        pub(crate) fn step(&mut self) -> Option<Left> {
            let (_, bytes) = instructions(self.history);
            let at = (self.pc - BASE) as usize;
            let code = u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap());
            let (d, n, m) = (code & 31, code >> 5 & 31, code >> 16 & 31);
            let signed =
                |value: u32, bits: u32| i64::from((value << (32 - bits)) as i32 >> (32 - bits));
            let here = self.pc;
            let to = |words: i64| here.wrapping_add_signed(words * 4);
            let mut next = here + 4;
            // Immediates of an addition, and of a load or a store.
            let added = u64::from(code >> 10 & 0xFFF) << (12 * (code >> 22 & 1));
            let word_at = u64::from(code >> 10 & 0xFFF) * 8;
            let pair_at = signed(code >> 15 & 0x7F, 7) * 8;
            let second = code >> 10 & 31;
            match code {
                // isb, dsb and clearbhb
                0xD503_3FDF | 0xD503_379F | 0xD503_22DF => {}
                // subs of a number, whose result is kept
                _ if code & 0xFF80_0000 == 0xF100_0000 && d != 31 => {
                    let less = self.get(n).wrapping_sub(added);
                    self.system.insert(NZCV, u64::from(less == 0) << 30);
                    self.write(d, less);
                }
                0xD69F_03E0 => return Some(Left::Returns),
                _ if code & 0xFFE0_001F == 0xD400_0002 => {
                    return Some(Left::Tells((code >> 5) as u16));
                }
                // br to the kernel's function, and ret to its code
                _ if code & 0xFF9F_FC1F == 0xD61F_0000 => {
                    self.pc = self.get(n);
                    return Some(Left::Enters);
                }
                // stp and ldp of 64 bits
                _ if code & 0xFFC0_0000 == 0xA900_0000 => {
                    let at = self.or_sp(n).wrapping_add_signed(pair_at);
                    let words = [self.get(d), self.get(second)];
                    self.put(at, words[0]);
                    self.put(at + 8, words[1]);
                }
                _ if code & 0xFFC0_0000 == 0xA940_0000 => {
                    let at = self.or_sp(n).wrapping_add_signed(pair_at);
                    let words = [self.word(at), self.word(at + 8)];
                    self.write(d, words[0]);
                    self.write(second, words[1]);
                }
                // str and ldr
                _ if code & 0xFFC0_0000 == 0xF900_0000 => {
                    self.put(self.or_sp(n) + word_at, self.get(d));
                }
                _ if code & 0xFFC0_0000 == 0xF940_0000 => {
                    let word = self.word(self.or_sp(n) + word_at);
                    self.write(d, word);
                }
                // stlr of 32 bits
                _ if code & 0xFFFF_FC00 == 0x889F_FC00 => {
                    self.put(self.or_sp(n), self.get(d) & 0xFFFF_FFFF);
                }
                // mrs and msr
                _ if code & 0xFFF0_0000 == 0xD530_0000 => {
                    let value = self.system[&(code >> 5 & 0xFFFF)];
                    self.write(d, value);
                }
                _ if code & 0xFFF0_0000 == 0xD510_0000 => {
                    let value = self.get(d);
                    self.system.insert(code >> 5 & 0xFFFF, value);
                }
                // ubfx
                _ if code & 0xFFC0_0000 == 0xD340_0000 => {
                    let (from, last) = (code >> 16 & 63, code >> 10 & 63);
                    assert!(from <= last);
                    let mask = u64::MAX >> (63 - (last - from));
                    self.write(d, self.get(n) >> from & mask);
                }
                // cmp with a number
                _ if code & 0xFF80_001F == 0xF100_001F => {
                    let (a, b) = (self.or_sp(n), added);
                    let less = a.wrapping_sub(b);
                    let over = (a ^ b) & (a ^ less);
                    let flags = less >> 63 << 31
                        | u64::from(less == 0) << 30
                        | u64::from(a >= b) << 29
                        | over >> 63 << 28;
                    self.system.insert(NZCV, flags);
                }
                // add and sub of a number, also `mov` to and from the stack pointer
                _ if code & 0xBF80_0000 == 0x9100_0000 => {
                    let value = match code >> 30 & 1 {
                        0 => self.or_sp(n).wrapping_add(added),
                        _ => self.or_sp(n).wrapping_sub(added),
                    };
                    match d {
                        31 => self.sp = value,
                        d => self.write(d, value),
                    }
                }
                // and, and orr, which `mov` is
                _ if code & 0xFFE0_FC00 == 0x8A00_0000 => {
                    self.write(d, self.get(n) & self.get(m));
                }
                _ if code & 0xFFE0_FC00 == 0xAA00_0000 => {
                    self.write(d, self.get(n) | self.get(m));
                }
                // movz of either width, and movk
                _ if code & 0x7F80_0000 == 0x5280_0000 => {
                    let value = u64::from(code >> 5 & 0xFFFF) << (16 * (code >> 21 & 3));
                    self.write(d, value);
                }
                _ if code & 0xFF80_0000 == 0xF280_0000 => {
                    let by = 16 * (code >> 21 & 3);
                    let kept = self.get(d) & !(0xFFFF << by);
                    self.write(d, kept | u64::from(code >> 5 & 0xFFFF) << by);
                }
                _ if code & 0xFFE0_0C00 == 0xDA80_0000 => {
                    let holds = self.holds(code >> 12 & 15);
                    let value = if holds { self.get(n) } else { !self.get(m) };
                    self.write(d, value);
                }
                _ if code & 0x9F00_0000 == 0x1000_0000 => {
                    let bytes = signed((code >> 5 & 0x7_FFFF) << 2 | code >> 29 & 3, 21);
                    self.write(d, here.wrapping_add_signed(bytes));
                }
                // The branches: always, on a condition, on a register, on a bit.
                _ if code & 0xFC00_0000 == 0x1400_0000 => next = to(signed(code & 0x3FF_FFFF, 26)),
                _ if code & 0xFF00_0010 == 0x5400_0000 => {
                    if self.holds(code & 15) {
                        next = to(signed(code >> 5 & 0x7_FFFF, 19));
                    }
                }
                _ if code & 0xFE00_0000 == 0xB400_0000 => {
                    if (self.get(d) != 0) == (code >> 24 & 1 != 0) {
                        next = to(signed(code >> 5 & 0x7_FFFF, 19));
                    }
                }
                _ if code & 0x7E00_0000 == 0x3600_0000 => {
                    let bit = code >> 31 << 5 | code >> 19 & 31;
                    if (self.get(d) >> bit & 1 != 0) == (code >> 24 & 1 != 0) {
                        next = to(signed(code >> 5 & 0x3FFF, 14));
                    }
                }
                _ => panic!("{code:#010x} at {here:#x} is not one of them"),
            }
            self.pc = next;
            None
        }

        fn holds(&self, condition: u32) -> bool {
            let flags = self.system[&NZCV];
            match condition {
                0 => flags >> 30 & 1 != 0,
                1 => flags >> 30 & 1 == 0,
                2 => flags >> 29 & 1 != 0,
                3 => flags >> 29 & 1 == 0,
                other => panic!("condition {other} is not one of them"),
            }
        }

        fn run(&mut self) -> Left {
            (0..1000)
                .find_map(|_| self.step())
                .expect("the way has an end")
        }

        fn tables(&self) -> [u64; 2] {
            [self.system[&TTBR0], self.system[&TTBR1]]
        }

        /// A word of the kernel's memory, whichever tables there are.
        fn kernels(&self, at: u64) -> u64 {
            self.memory[&at]
        }
    }

    pub(crate) const CALL: u64 = EC_SVC << 26 | 1 << 25;
    /// A write to a page that nothing leads to.
    pub(crate) const WRITE: u64 = EC_DATA_ABORT << 26 | 1 << 25 | 1 << 6 | 0b00_0111;

    /// The thread's code as it raised a call, and the processor as the kernel's function begins.
    fn called() -> (Cpu, Cpu) {
        let before = Cpu::raised(CALL);
        let mut cpu = before.clone();
        assert_eq!(cpu.run(), Left::Enters);
        (before, cpu)
    }

    #[test]
    fn x_fr33_the_vector_leads_to_the_way_which_is_in_its_page_and_in_order() {
        let (at, bytes) = written();
        assert!(at + bytes.len() <= PAGE as usize);
        let (vector, branch) = vector();
        let from = VECTORS + vector as u64;
        assert_eq!(from + u64::from(branch & 0x3FF_FFFF) * 4, BASE);
        assert_eq!(branch >> 26, 0b00_0101);
        let way = Doorway::get();
        let order = [
            way.begin,
            way.tell,
            way.told,
            way.interrupt,
            way.leave,
            way.last,
            way.parting,
            way.left,
            way.out,
            way.gone,
            way.ring,
            way.end,
        ];
        assert!(order.is_sorted(), "{order:x?}");
        let code = |at: u64| {
            let at = (at - BASE) as usize;
            u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap())
        };
        let hvc = |number: u16| 0xD400_0002 | u32::from(number) << 5;
        assert_eq!(code(way.tell), hvc(FROM_EL0.into()));
        assert_eq!(code(way.parting), hvc(PARTING));
        assert_eq!(code(way.gone - 4), hvc(GONE));
        assert_eq!(
            [8, 12].map(|n| code(way.ring + n)),
            [hvc(RING), 0xD65F_03C0]
        );
        assert!(way.is_hvc(way.ring + 8) && !way.is_hvc(way.ring));
        for eret in [way.told, way.last, way.left] {
            assert_eq!(code(eret), 0xD69F_03E0);
        }
        assert!(way.is_leaving(way.leave) && way.is_leaving(way.parting - 4));
        for at in [way.interrupt, way.last, way.parting, way.left, way.out] {
            assert!(!way.is_leaving(at), "{at:#x}");
        }
    }

    #[test]
    fn x_fr1_a_call_comes_to_the_kernels_function_with_the_threads_registers_on_its_stack() {
        let (before, cpu) = called();
        assert_eq!((cpu.pc, cpu.sp), (ENTER, REGISTERS));
        assert_eq!(cpu.tables(), KERNEL);
        for (n, x) in (0..).zip(before.x) {
            assert_eq!(cpu.kernels(REGISTERS + n * 8), x, "x{n}");
        }
        let rest = [31, 32, 33, 34, 35].map(|word| cpu.kernels(REGISTERS + word * 8));
        let expected = [0x7F_0000, 0x40_1000, 0x6000_0000, before.x[0], before.x[8]];
        assert_eq!(rest, expected);
        assert_eq!(cpu.kernels(STACK + NOTE), 0);
        assert_eq!(cpu.kernels(STATE), u64::from(INSIDE));
        assert_eq!((cpu.x[0], cpu.x[1]), (REGISTERS, 0));
        assert_eq!(cpu.x[30], Doorway::get().leave);
        // Of the thread's nothing is left but where the function is, and what its last fault was about.
        for (n, x) in cpu.x.iter().enumerate().take(30).skip(3) {
            assert_eq!(*x, if n == 16 { ENTER } else { 0 }, "x{n}");
        }
    }

    /// Whichever way the processor needs, the kernel's function begins with the same registers, and right
    /// before it the branches that the processor remembers are as many as it is to forget.
    #[test]
    fn x_nfr5_the_threads_branches_are_forgotten_before_the_kernels_function_is_gone_to() {
        let (_, plain) = called();
        let fills = [8, 24, 38, 132].map(History::Fills);
        for history in fills.into_iter().chain([History::Apart, History::Clears]) {
            let mut cpu = Cpu::raised(CALL);
            cpu.history = history;
            let (mut taken, mut cleared) = (0, false);
            loop {
                let from = cpu.pc;
                let (_, bytes) = instructions(history);
                let at = (from - BASE) as usize;
                let code = u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap());
                cleared |= code == 0xD503_22DF;
                let left = cpu.step();
                let is_branch = code >> 26 == 0b00_0101 || code >> 24 == 0x54;
                taken += u32::from(is_branch && (cpu.pc != from + 4 || code & 0x3FF_FFFF == 1));
                match left {
                    None => {}
                    Some(left) => {
                        assert_eq!(left, Left::Enters);
                        break;
                    }
                }
            }
            assert_eq!(
                (cpu.x, cpu.sp, cpu.pc),
                (plain.x, plain.sp, plain.pc),
                "{history:?}"
            );
            assert_eq!(cleared, history == History::Clears);
            if let History::Fills(count) = history {
                assert!(taken >= 2 * u32::from(count) - 1, "{taken} for {count}");
            }
        }
    }

    #[test]
    fn x_fr1_the_thread_goes_on_with_what_the_kernel_left_on_its_stack() {
        let (before, mut cpu) = called();
        cpu.put(REGISTERS, 1234);
        cpu.put(REGISTERS + PC, 0x40_2000);
        cpu.put(REGISTERS + SP, 0x7E_0000);
        // EL1's mode and masks are not a program's to have.
        cpu.put(REGISTERS + PC + 8, 0x8000_0000 | aarch64::EL1_MASKED);
        cpu.x = [77; 31];
        cpu.pc = Doorway::get().leave;
        assert_eq!(cpu.run(), Left::Returns);
        assert_eq!(cpu.pc, Doorway::get().last);
        assert_eq!((cpu.x[0], &cpu.x[1..]), (1234, &before.x[1..]));
        assert_eq!(cpu.tables(), PROGRAM);
        assert_eq!(cpu.sp, before.sp, "the next exception finds the slot");
        let back = [ELR, SPSR, SP_EL0].map(|one| cpu.system[&one]);
        assert_eq!(back, [0x40_2000, 0x8000_0000, 0x7E_0000]);
        assert_eq!(cpu.kernels(STATE), u64::from(USER));
    }

    /// The host has a thread that it stopped on the way back begin it again, whichever instruction it was at.
    #[test]
    fn x_fr33_the_way_back_can_begin_again_at_any_of_its_instructions() {
        let way = Doorway::get();
        for asked in [0, ASKED_STOP] {
            let (_, mut start) = called();
            start.pc = way.leave;
            start.set(offset_of!(Slot, asked), asked);
            let mut whole = start.clone();
            let left = whole.run();
            assert_eq!(left == Left::Returns, asked == 0);
            let mut at = start;
            while way.is_leaving(at.pc) {
                let mut again = at.clone();
                again.pc = way.leave;
                again.sp = REGISTERS;
                again.system.insert(TTBR0, KERNEL[0]);
                again.system.insert(TTBR1, KERNEL[1]);
                assert_eq!(again.run(), left, "from {:#x}", at.pc);
                assert_eq!((again.x, again.sp), (whole.x, whole.sp));
                assert_eq!((again.pc, again.system), (whole.pc, whole.system.clone()));
                at.step();
            }
            assert_eq!(at.pc, whole.pc);
        }
    }

    #[test]
    fn x_fr33_a_write_to_a_page_that_is_not_there_goes_in_when_the_thread_hears_of_them() {
        let mut cpu = Cpu::raised(WRITE);
        cpu.set(offset_of!(Slot, hears), 1);
        assert_eq!(cpu.run(), Left::Enters);
        assert_eq!((cpu.x[1], cpu.x[2]), (WRITE, 0x70_0008));
        // It is no call.
        assert_eq!(cpu.kernels(REGISTERS + FIRST + 8), u64::MAX);
        // The host has something to do before the thread touches it again.
        cpu.pc = cpu.x[30];
        assert_eq!(cpu.run(), Left::Tells(PARTING));
        assert_eq!(cpu.pc, Doorway::get().parting);
        assert_eq!(cpu.x, Cpu::raised(WRITE).x);
        assert_eq!(cpu.tables(), PROGRAM);
    }

    #[test]
    fn x_nfr5_what_the_kernels_code_does_not_hear_of_leaves_with_the_registers_as_they_were() {
        let hearing = [
            // A read, a fetch, a page that may not be written, the cache's maintenance, a table that is
            // missing for the tables, and an instruction that is none.
            WRITE & !(1 << 6),
            aarch64::EC_INSTRUCTION_ABORT << 26 | 0b00_0111,
            WRITE & !0x3F | 0b00_1111,
            WRITE | 1 << 8,
            WRITE | 1 << 7,
            0,
        ];
        // The last is the call of a thread that has no way in.
        let all = (hearing.into_iter().map(|one| (one, 1))).chain([(WRITE, 0), (CALL, 0)]);
        for (syndrome, hears) in all {
            let before = Cpu::raised(syndrome);
            let mut cpu = before.clone();
            cpu.set(offset_of!(Slot, hears), hears);
            if syndrome == CALL {
                cpu.set(offset_of!(Slot, enter), 0);
            }
            assert_eq!(cpu.run(), Left::Tells(FROM_EL0.into()), "{syndrome:#x}");
            assert_eq!(cpu.pc, Doorway::get().tell);
            assert_eq!((cpu.x, cpu.sp), (before.x, before.sp));
            assert_eq!(cpu.tables(), PROGRAM);
        }
    }

    #[test]
    fn x_fr33_an_interrupt_comes_in_as_what_no_call_or_touch_is() {
        let mut cpu = Cpu::raised(CALL);
        cpu.pc = Doorway::get().interrupt;
        assert_eq!(cpu.run(), Left::Enters);
        assert_eq!(cpu.x[1], INTERRUPTED);
        assert_eq!(cpu.kernels(REGISTERS + FIRST + 8), u64::MAX);
        assert_eq!(cpu.kernels(REGISTERS), Cpu::raised(CALL).x[0]);
    }

    #[test]
    fn x_fr33_the_kernels_code_leaves_with_every_register_in_the_kernels_memory() {
        const WORDS: u64 = STATE + 8;
        let (_, mut cpu) = called();
        cpu.x = std::array::from_fn(|n| 0x2222_0000 + n as u64);
        cpu.x[0] = WORDS;
        cpu.system.insert(NZCV, 0x2000_0000);
        let before = cpu.clone();
        cpu.pc = Doorway::get().out;
        assert_eq!(cpu.run(), Left::Tells(GONE));
        for (n, x) in (0..).zip(before.x) {
            assert_eq!(cpu.kernels(WORDS + n * 8), x, "x{n}");
        }
        let rest = [31, 32, 33, 34, 35].map(|word| cpu.kernels(WORDS + word * 8));
        let expected = [REGISTERS, before.x[30], 0x2000_03C0, CALL, 0x70_0008];
        assert_eq!(rest, expected);
        assert_eq!(OUTSIDE_WORDS, 36);
        assert_eq!(cpu.kernels(STATE), u64::from(OUTSIDE));
    }
}
