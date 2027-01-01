//! What an x86-64 processor needs before it runs 64-bit user code with no kernel beside it.
//!
//! A compartment holds one guest process and nothing of a kernel. The processor still wants
//! page tables and a system call target before it runs 64-bit code in ring 3, so the
//! compartment gets the smallest ones that work, and they are the same under every hypervisor:
//!
//! - Page tables for the process's addresses. The guest's kernel decides which pages a process
//!   has, and the host writes an entry for each ([`crate::tables`]). A process has the whole
//!   range of addresses a host program has, which is wider than the compartment's own (a
//!   processor may have no more than 39 bits of those), and the entries lead from any of them
//!   to where the page is in the compartment. No user address leads to the tables themselves
//!   or to the fixed pages.
//! - A system call target: two instructions in ring 0, `hlt` and `sysretq`. `hlt` leaves the
//!   compartment, which is how the call reaches the host, and `sysretq` goes back to the
//!   caller when the host resumes the thread.

use dsx_memory::Access;

/// A register of an x86-64 processor, by the name every hypervisor's interface maps.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reg {
    Rax,
    Rcx,
    Rdx,
    Rbx,
    Rsp,
    Rbp,
    Rsi,
    Rdi,
    R8,
    R9,
    R10,
    R11,
    R12,
    R13,
    R14,
    R15,
    Rip,
    Rflags,
    Cr0,
    Cr3,
    Cr4,
    Efer,
    Star,
    Lstar,
    Sfmask,
    Cs,
    Ss,
    /// The base address of FS: where a thread's own data is (its thread pointer).
    FsBase,
    /// The base address of GS.
    GsBase,
    /// The base address `swapgs` puts in GS, and takes the other for: the process's own while a
    /// thread is in the kernel's code of its compartment.
    KernelGsBase,
    /// The address of the state segment (TR), whose length is always the same here ([`crate::door`]).
    Tr,
    /// Which parts of the extended state the processor keeps: XCR0.
    Xcr0,
    /// The addresses of the four breakpoints the processor watches for.
    Dr0,
    Dr1,
    Dr2,
    Dr3,
    /// What the processor says of the last debug exception.
    Dr6,
    /// Which of the four breakpoints are on, and what each watches.
    Dr7,
}

/// The debug registers a thread's debugger sets, in the order the kernel gives them: the four
/// breakpoints' addresses, and which are on. A thread starts with them at 0, and has them
/// wherever it runs.
pub const DEBUG: [Reg; 5] = [Reg::Dr0, Reg::Dr1, Reg::Dr2, Reg::Dr3, Reg::Dr7];

/// What DR7 holds when no breakpoint is on: its bit 10 always reads as 1.
pub const DR7_FIXED: u64 = 1 << 10;
/// What DR6 holds before a debug exception says anything: the bits that read as 1.
pub const DR6_FIXED: u64 = 0xFFFF_0FF0;
/// The bits of DR6 that say why a debug exception came: B0 to B3, BD, BS and BT.
pub const DR6_CAUSES: u64 = 0xE00F;

/// The registers a thread's code can see and change: what the kernel saves and restores when
/// it delivers a signal or switches what a thread runs. A frame holds their values in this
/// order.
pub const FRAME: [Reg; 20] = [
    Reg::Rax,
    Reg::Rcx,
    Reg::Rdx,
    Reg::Rbx,
    Reg::Rsp,
    Reg::Rbp,
    Reg::Rsi,
    Reg::Rdi,
    Reg::R8,
    Reg::R9,
    Reg::R10,
    Reg::R11,
    Reg::R12,
    Reg::R13,
    Reg::R14,
    Reg::R15,
    Reg::Rip,
    Reg::Rflags,
    Reg::FsBase,
    Reg::GsBase,
];
/// Where the instruction pointer and the flags are in a frame.
pub const FRAME_RIP: usize = 16;
pub const FRAME_RFLAGS: usize = 17;
/// Where the bases of FS and GS are in a frame. Each thread has its own: the kernel sets them
/// when the thread asks (`arch_prctl`) or is made with its thread pointer given (`clone`).
pub const FRAME_FS_BASE: usize = 18;
pub const FRAME_GS_BASE: usize = 19;

/// The registers a system call's number and six arguments are in, in that order, and behind
/// them the one where the processor put the address of the next instruction.
pub const SYSCALL: [Reg; 8] = [
    Reg::Rax,
    Reg::Rdi,
    Reg::Rsi,
    Reg::Rdx,
    Reg::R10,
    Reg::R8,
    Reg::R9,
    Reg::Rcx,
];

/// A segment register as the processor holds it once loaded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Segment {
    pub selector: u16,
    /// Type, S, DPL, P in the low byte; AVL, L, D/B, G in bits 12 to 15.
    pub attributes: u16,
}

/// The value of a register.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Value {
    Word(u64),
    Segment(Segment),
}

/// The size of a page.
pub const PAGE: u64 = 0x1000;

/// Where the fixed pages sit: the top level page table, the table of 1 GiB pages for ring 0,
/// and the system call target. Page 0 is never attached.
pub const TOP_TABLE: u64 = 0x1000;
pub const RING0_TABLE: u64 = 0x2000;
pub const ENTRY_PAGE: u64 = 0x3000;
/// The length of the fixed pages together, from address 0.
pub const FIXED_LEN: u64 = 0x4000;
/// The page tables among the fixed pages: where they start and how long they are. The
/// processor writes to them (it treats every use of a page table as a write under second level
/// translation), so they are attached for reading and writing.
pub const TABLES: (u64, u64) = (TOP_TABLE, ENTRY_PAGE - TOP_TABLE);

/// Where the page tables for the process's addresses sit, and where the room for them ends.
pub const TABLES_AT: u64 = 1 << 30;
pub const TABLES_END: u64 = 2 << 30;
// They are behind the fixed pages, where no entry of ring 0's leads either.
const _: () = assert!(FIXED_LEN <= TABLES_AT);

/// The lowest address user code can use. Which of the first ones a process may have is the
/// guest kernel's rule (its `mmap_min_addr`), and a null pointer faults as long as it has none.
pub const USER_START: u64 = 0;

/// The address ring 0 reaches the fixed pages at: the last 512 GiB of the address space, one
/// 1 GiB page onto address 0.
pub const RING0_BASE: u64 = 0xFFFF_FF80_0000_0000;

/// The address of the system call target.
pub const SYSCALL_ENTRY: u64 = RING0_BASE + ENTRY_PAGE;
/// Where a thread stands after the target's `hlt`: the address of its `sysretq`.
pub const SYSCALL_RETURN: u64 = SYSCALL_ENTRY + 1;

/// The highest address user code can use, exclusive: 47 bits without the last page, as a
/// process on this processor has.
pub const USER_END: u64 = 0x7FFF_FFFF_F000;

const PRESENT: u64 = 1;
const WRITABLE: u64 = 1 << 1;
const USER: u64 = 1 << 2;
const ACCESSED: u64 = 1 << 5;
const DIRTY: u64 = 1 << 6;
const LARGE: u64 = 1 << 7;
const NO_EXECUTE: u64 = 1 << 63;
const ADDRESS: u64 = 0x000F_FFFF_FFFF_F000;

pub(crate) const SELECTOR_RING0_CODE: u16 = 0x08;
/// What `syscall` gives ring 0: its code of 64 bits, and the data segment behind it.
#[cfg(all(windows, target_arch = "x86_64"))]
pub(crate) const RING0_CODE: Segment = Segment {
    selector: SELECTOR_RING0_CODE,
    attributes: 0xA09B,
};
#[cfg(all(windows, target_arch = "x86_64"))]
pub(crate) const RING0_DATA: Segment = Segment {
    selector: SELECTOR_RING0_CODE + 8,
    attributes: 0xC093,
};
pub(crate) const SELECTOR_USER_DATA: u16 = 0x1B;
pub(crate) const SELECTOR_USER_CODE: u16 = 0x23;
/// Ring 3's code of 64 bits, and its data.
pub(crate) const RING3: [Segment; 2] = [
    Segment {
        selector: SELECTOR_USER_CODE,
        attributes: 0xA0FB,
    },
    Segment {
        selector: SELECTOR_USER_DATA,
        attributes: 0xC0F3,
    },
];

const EFER_SCE: u64 = 1;
const EFER_LME: u64 = 1 << 8;
const EFER_LMA: u64 = 1 << 10;
const EFER_NXE: u64 = 1 << 11;

/// The bytes of the fixed pages, from address 0: `FIXED_LEN` of them.
pub fn fixed_pages() -> Vec<u8> {
    let mut pages = vec![0u8; FIXED_LEN as usize];
    let mut put = |at: u64, value: u64| {
        let at = at as usize;
        pages[at..at + 8].copy_from_slice(&value.to_le_bytes());
    };
    put(
        TOP_TABLE + 511 * 8,
        RING0_TABLE | PRESENT | WRITABLE | ACCESSED,
    );
    put(RING0_TABLE, PRESENT | ACCESSED | DIRTY | LARGE);
    // hlt; sysretq
    pages[ENTRY_PAGE as usize..ENTRY_PAGE as usize + 4].copy_from_slice(&[0xF4, 0x48, 0x0F, 0x07]);
    pages
}

/// The entry of a table above the last one that leads to the table at `table`. What the code may
/// do is in the last one's entries.
pub fn table_entry(table: u64) -> u64 {
    table | PRESENT | WRITABLE | USER | ACCESSED
}

/// The entry of a last table for the page at `page` of the compartment, which the code may use as
/// `access` says. A processor has no pages that can be written or run and not read.
pub fn page_entry(page: u64, access: Access) -> u64 {
    let mut entry = page | PRESENT | USER | ACCESSED | DIRTY;
    if access.write {
        entry |= WRITABLE;
    }
    if !access.execute {
        entry |= NO_EXECUTE;
    }
    entry
}

/// The first of the bits that are left to whoever writes the tables. The kernel's code has it too
/// (`mm/direct_x86_64.S`).
pub const ROOM: u64 = 1 << 9;

/// The page or the table `entry` leads to.
pub fn leads_to(entry: u64) -> u64 {
    entry & ADDRESS
}

/// Whether code that still goes by `before` reaches what it may not by `now`.
pub fn takes_away(before: u64, now: u64) -> bool {
    let moved = now & PRESENT == 0 || leads_to(before) != leads_to(now);
    moved || before & !now & WRITABLE != 0 || now & !before & NO_EXECUTE != 0
}

/// What a thread's CR4 is, where no kernel is in its compartment: PAE, OSFXSR, OSXMMEXCPT, OSXSAVE.
pub(crate) const CR4: u64 = 0x4_0620;

/// The registers a thread starts with so that it runs 64-bit code in ring 3 at `entry` with its
/// stack at `stack`. With `syscall_enabled`, `syscall` goes to the system call target; without
/// it the instruction is undefined and raises the invalid opcode exception. `features` names
/// the parts of the extended state the code may use (XCR0), as a kernel turns them on for its
/// processes.
pub fn user_start(
    entry: u64,
    stack: u64,
    syscall_enabled: bool,
    features: u64,
) -> Vec<(Reg, Value)> {
    let mut efer = EFER_LME | EFER_LMA | EFER_NXE;
    if syscall_enabled {
        efer |= EFER_SCE;
    }
    vec![
        // PE, MP, ET, NE, WP, PG
        (Reg::Cr0, Value::Word(0x8001_0033)),
        (Reg::Cr3, Value::Word(TOP_TABLE)),
        (Reg::Cr4, Value::Word(CR4)),
        (Reg::Xcr0, Value::Word(features)),
        (Reg::Efer, Value::Word(efer)),
        // `syscall` loads ring 0's code selector from bits 32 to 47; `sysretq` loads user
        // selectors from bits 48 to 63 (data at +8, code at +16). Ring 3 is requested here: Intel's
        // processors ask for it whatever these bits say, and AMD's do so for the code alone. The
        // data's would be ring 0's then, and `iretq` refuses what a page fault saves of it.
        (
            Reg::Star,
            Value::Word(
                ((SELECTOR_RING0_CODE as u64) << 32) | (((SELECTOR_USER_DATA - 8) as u64) << 48),
            ),
        ),
        (Reg::Lstar, Value::Word(SYSCALL_ENTRY)),
        // Interrupts, direction, trap and alignment check are off inside the target.
        (Reg::Sfmask, Value::Word(0x4_0700)),
        (Reg::Cs, Value::Segment(RING3[0])),
        (Reg::Ss, Value::Segment(RING3[1])),
        (Reg::Rflags, Value::Word(0x2)),
        (Reg::Rip, Value::Word(entry)),
        (Reg::Rsp, Value::Word(stack)),
    ]
}

/// The page tables of an x86-64 processor, as [`crate::tables`] writes them.
pub struct X64;

#[cfg(any(
    all(windows, any(target_arch = "x86_64", target_arch = "aarch64")),
    all(target_os = "macos", target_arch = "aarch64")
))]
impl crate::tables::Format for X64 {
    const TOP_TABLE: u64 = TOP_TABLE;
    const TABLES_AT: u64 = TABLES_AT;
    const TABLES_END: u64 = TABLES_END;
    const USER_END: u64 = USER_END;
    const FIXED_LEN: u64 = FIXED_LEN;
    const ROOM: u64 = ROOM;

    fn fixed_pages() -> Vec<u8> {
        fixed_pages()
    }

    fn table_entry(table: u64) -> u64 {
        table_entry(table)
    }

    fn page_entry(page: u64, access: Access) -> u64 {
        page_entry(page, access)
    }

    fn leads_to(entry: u64) -> u64 {
        leads_to(entry)
    }

    fn takes_away(before: u64, now: u64) -> bool {
        takes_away(before, now)
    }
}

/// Why a thread's code left its compartment, as a hypervisor of x86-64 processors says it.
#[cfg(all(windows, target_arch = "x86_64"))]
pub(crate) enum Left {
    Halted {
        at: u64,
        /// Whether the code was in ring 0.
        ring0: bool,
    },
    Exception {
        vector: u8,
        at: u64,
        flags: u64,
        /// Whether the code was in ring 0.
        ring0: bool,
        instruction: [u8; 3],
        code: u32,
        address: u64,
    },
    /// The page tables led to `at`, where the host has no memory.
    Memory {
        at: u64,
        reason: i32,
        /// Whether the code was in ring 0.
        ring0: bool,
    },
    Stopped {
        at: u64,
        flags: u64,
    },
    Broken {
        reason: i32,
    },
}

/// The two bytes of the `syscall` instruction.
pub const SYSCALL_INSTRUCTION: [u8; 2] = [0x0F, 0x05];
/// The one byte of the breakpoint instruction. The other form, `int 3`, has two.
pub const BREAKPOINT: u8 = 0xCC;
/// The flag that keeps an instruction from raising a debug exception twice.
pub const RESUME_FLAG: u64 = 1 << 16;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fr52_an_entry_allows_what_the_kernel_allows_and_no_more() {
        let page = 0x12_3456_7000;
        let read = page_entry(page, Access::READ);
        let write = page_entry(page, Access::READ_WRITE);
        let execute = page_entry(page, Access::READ_EXECUTE);
        for entry in [read, write, execute] {
            assert_eq!(leads_to(entry), page);
            assert_eq!(entry & (PRESENT | USER), PRESENT | USER);
        }
        assert_eq!(read & (WRITABLE | NO_EXECUTE), NO_EXECUTE);
        assert_eq!(write & (WRITABLE | NO_EXECUTE), WRITABLE | NO_EXECUTE);
        assert_eq!(execute & (WRITABLE | NO_EXECUTE), 0);
        // More of the same page takes nothing away; less of it, another page or none does.
        assert!(!takes_away(read, write) && !takes_away(read, execute));
        assert!(takes_away(write, read) && takes_away(execute, read));
        assert!(takes_away(read, page_entry(page + PAGE, Access::READ)));
        assert!(takes_away(read, 0));
    }

    #[test]
    fn fr52_no_user_address_leads_anywhere_before_the_process_has_memory() {
        let pages = fixed_pages();
        let user = &pages[TOP_TABLE as usize..(TOP_TABLE + 256 * 8) as usize];
        assert!(user.iter().all(|&byte| byte == 0));
    }

    #[test]
    fn fr48_user_code_cannot_reach_the_ring_0_mapping() {
        let pages = fixed_pages();
        let entry =
            |at: u64| u64::from_le_bytes(pages[at as usize..at as usize + 8].try_into().unwrap());
        assert_eq!(entry(TOP_TABLE + 511 * 8) & USER, 0);
        assert_eq!(entry(RING0_TABLE) & USER, 0);
    }

    #[test]
    fn fr48_sysretq_returns_to_the_user_selectors() {
        let start = user_start(0x10_0000, 0x20_0000, true, 7);
        let star = start.iter().find(|(r, _)| *r == Reg::Star).unwrap().1;
        let Value::Word(star) = star else { panic!() };
        let base = (star >> 48) as u16;
        // As they are: not every processor adds the bits of ring 3 to both.
        assert_eq!(base + 16, SELECTOR_USER_CODE);
        assert_eq!(base + 8, SELECTOR_USER_DATA);
        assert_eq!((star >> 32) as u16, SELECTOR_RING0_CODE);
    }
}
