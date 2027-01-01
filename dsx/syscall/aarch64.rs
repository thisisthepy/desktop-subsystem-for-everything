//! What an ARM64 processor needs before it runs a process's code at EL0 with no kernel beside it.
//!
//! A compartment holds one guest process and nothing of a kernel. The processor still takes each
//! exception of the code to EL1, through a table of vectors that EL1's page tables lead to, so
//! the compartment gets the smallest ones that work, and they are the same under every
//! hypervisor:
//!
//! - Page tables for the process's addresses (TTBR0), which the host writes an entry of for each
//!   page the guest's kernel gives the process ([`crate::tables`]). A process has the whole lower
//!   range of 48 bits. No user address leads to the tables or to the fixed pages.
//! - Page tables for EL1 (TTBR1): one block of 1 GiB at the top of the addresses, onto the fixed
//!   pages, which EL1 may read and run and EL0 may not touch.
//! - A table of vectors: every entry is `hvc` and `eret`. The exception the code raised (its
//!   system call, `svc`, among them) reaches EL1, whose `hvc` leaves the compartment at once, and
//!   `eret` goes back to the code when the host runs the thread again. The syndrome register
//!   (ESR_EL1) says what the code did, as it tells a real kernel.
//! - A few instructions beside them that have the processor forget where the page tables led.

use dsx_memory::Access;

/// A register of an ARM64 processor that a thread has, by the name every hypervisor's interface
/// maps. The registers of EL1 are those its kernel would read for the thread's exception.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reg {
    X0,
    X1,
    X2,
    X3,
    X4,
    X5,
    X6,
    X7,
    X8,
    X9,
    X10,
    X11,
    X12,
    X13,
    X14,
    X15,
    X16,
    X17,
    X18,
    X19,
    X20,
    X21,
    X22,
    X23,
    X24,
    X25,
    X26,
    X27,
    X28,
    X29,
    X30,
    /// The stack pointer of the code: SP_EL0.
    Sp,
    Pc,
    /// The processor's state as SPSR holds it: NZCV, the mode, the masks.
    Pstate,
    Fpcr,
    Fpsr,
    /// The thread's own pointer, which the code may write.
    TpidrEl0,
    /// The thread's pointer that only its kernel writes.
    TpidrroEl0,
    /// The stack pointer of EL1, and EL1's own thread pointer.
    SpEl1,
    TpidrEl1,
    /// Where the page tables are, of the lower half of the addresses and of the upper one.
    Ttbr0,
    Ttbr1,
    /// Where the thread goes back to from its exception, and its state there.
    ElrEl1,
    SpsrEl1,
    /// What the exception was (its syndrome), and the address it was about.
    EsrEl1,
    FarEl1,
    /// How EL0 and EL1 run: here, which pointer authentication keys are on.
    SctlrEl1,
    /// Whether the breakpoints and the single step are on.
    MdscrEl1,
    /// The keys of pointer authentication, which the thread's kernel chooses.
    ApiaKeyLo,
    ApiaKeyHi,
    ApibKeyLo,
    ApibKeyHi,
    ApdaKeyLo,
    ApdaKeyHi,
    ApdbKeyLo,
    ApdbKeyHi,
    ApgaKeyLo,
    ApgaKeyHi,
    /// A breakpoint's address and control, by its number.
    Bvr(u8),
    Bcr(u8),
    /// A watchpoint's address and control, by its number.
    Wvr(u8),
    Wcr(u8),
    /// What the processor says of itself, as code at EL1 reads it. They are the host
    /// processor's: the guest's kernel gives its programs what it finds here.
    Midr,
    IdAa64Pfr0,
    IdAa64Pfr1,
    IdAa64Dfr0,
    IdAa64Dfr1,
    IdAa64Isar0,
    IdAa64Isar1,
    IdAa64Isar2,
    IdAa64Mmfr0,
    IdAa64Mmfr1,
    IdAa64Mmfr2,
}

/// The general registers, in their order.
pub const GENERAL: [Reg; 31] = [
    Reg::X0,
    Reg::X1,
    Reg::X2,
    Reg::X3,
    Reg::X4,
    Reg::X5,
    Reg::X6,
    Reg::X7,
    Reg::X8,
    Reg::X9,
    Reg::X10,
    Reg::X11,
    Reg::X12,
    Reg::X13,
    Reg::X14,
    Reg::X15,
    Reg::X16,
    Reg::X17,
    Reg::X18,
    Reg::X19,
    Reg::X20,
    Reg::X21,
    Reg::X22,
    Reg::X23,
    Reg::X24,
    Reg::X25,
    Reg::X26,
    Reg::X27,
    Reg::X28,
    Reg::X29,
    Reg::X30,
];

/// The registers a thread's code can see and change, and its thread pointers: what the kernel
/// saves and restores when it delivers a signal or switches what a thread runs, in the order of
/// `struct user_pt_regs` (x0 to x30, sp, pc, pstate) and then the two pointers. A frame holds
/// their values in this order.
pub const FRAME: [Reg; 36] = {
    let mut frame = [Reg::X0; 36];
    let mut at = 0;
    while at < 31 {
        frame[at] = GENERAL[at];
        at += 1;
    }
    frame[FRAME_SP] = Reg::Sp;
    frame[FRAME_PC] = Reg::Pc;
    frame[FRAME_PSTATE] = Reg::Pstate;
    frame[FRAME_TPIDR] = Reg::TpidrEl0;
    frame[FRAME_TPIDRRO] = Reg::TpidrroEl0;
    frame
};
/// Where the stack pointer, the program counter, the state and the thread pointers are in a frame.
pub const FRAME_SP: usize = 31;
pub const FRAME_PC: usize = 32;
pub const FRAME_PSTATE: usize = 33;
pub const FRAME_TPIDR: usize = 34;
pub const FRAME_TPIDRRO: usize = 35;

/// The registers a system call's number and six arguments are in, in that order, and behind
/// them the one that holds the address of the instruction after the call.
pub const SYSCALL: [Reg; 8] = [
    Reg::X8,
    Reg::X0,
    Reg::X1,
    Reg::X2,
    Reg::X3,
    Reg::X4,
    Reg::X5,
    Reg::ElrEl1,
];

/// The keys of pointer authentication, in the order of the kernel's `struct user_pac_address_keys`
/// and then the generic key.
pub const KEYS: [Reg; 10] = [
    Reg::ApiaKeyLo,
    Reg::ApiaKeyHi,
    Reg::ApibKeyLo,
    Reg::ApibKeyHi,
    Reg::ApdaKeyLo,
    Reg::ApdaKeyHi,
    Reg::ApdbKeyLo,
    Reg::ApdbKeyHi,
    Reg::ApgaKeyLo,
    Reg::ApgaKeyHi,
];

/// The registers that say what the processor has.
pub const IDENTITY: [Reg; 11] = [
    Reg::Midr,
    Reg::IdAa64Pfr0,
    Reg::IdAa64Pfr1,
    Reg::IdAa64Dfr0,
    Reg::IdAa64Dfr1,
    Reg::IdAa64Isar0,
    Reg::IdAa64Isar1,
    Reg::IdAa64Isar2,
    Reg::IdAa64Mmfr0,
    Reg::IdAa64Mmfr1,
    Reg::IdAa64Mmfr2,
];

/// The size of a page.
pub const PAGE: u64 = 0x1000;

/// Where the fixed pages sit: the top table for the process's addresses (TTBR0), the top table
/// and the table of 1 GiB blocks for EL1 (TTBR1), and the page of vectors. Each group is a whole
/// page of the host's (16 KiB on Apple silicon), since the hypervisor attaches no less, and the
/// first of them is never attached.
pub const TOP_TABLE: u64 = 0x4000;
pub const EL1_TOP_TABLE: u64 = 0x5000;
pub const EL1_BLOCKS: u64 = 0x6000;
pub const ENTRY_PAGE: u64 = 0x8000;
/// The length of the fixed pages together, from address 0.
pub const FIXED_LEN: u64 = 0xC000;
/// The page tables among the fixed pages: where they start and how long they are.
pub const TABLES: (u64, u64) = (TOP_TABLE, ENTRY_PAGE - TOP_TABLE);
/// How long the vectors' part of the fixed pages is.
pub const ENTRY_LEN: u64 = FIXED_LEN - ENTRY_PAGE;

/// Where the page tables for the process's addresses sit, and where the room for them ends.
pub const TABLES_AT: u64 = 1 << 30;
pub const TABLES_END: u64 = 2 << 30;
const _: () = assert!(FIXED_LEN <= TABLES_AT);

/// The lowest address user code can use. Which of the first ones a process may have is the
/// guest kernel's rule (its `mmap_min_addr`), and a null pointer faults as long as it has none.
pub const USER_START: u64 = 0;
/// The highest address user code can use, exclusive: the whole range of 48 bits that TTBR0
/// covers, whichever part of it the guest's kernel gives its processes.
pub const USER_END: u64 = 1 << 48;

/// The address EL1 reaches the fixed pages at: the last 1 GiB of the addresses, one block onto
/// address 0.
pub const EL1_BASE: u64 = 0xFFFF_FFFF_C000_0000;
/// The table of vectors (VBAR_EL1), and the instructions that have the processor forget where
/// the page tables led.
pub const VECTORS: u64 = EL1_BASE + ENTRY_PAGE;
pub const FORGET: u64 = VECTORS + 0x800;
/// How far apart the vectors' entries are, and how many there are.
pub const ENTRY: u64 = 0x80;
pub const ENTRIES: u64 = 16;

/// The entry of the vectors an exception of the code at EL0 comes to: a synchronous one, an
/// interrupt, a fast interrupt and a system error.
pub const FROM_EL0: u8 = 8;
/// The one a synchronous exception of EL1's own code comes to.
pub const FROM_EL1: u8 = 4;
pub const FROM_EL0_IRQ: u8 = 9;
pub const FROM_EL0_FIQ: u8 = 10;
pub const FROM_EL0_SERROR: u8 = 11;
/// What the `hvc` of [`FORGET`] says.
pub const FORGOTTEN: u16 = 0x10;

/// The exception classes of the syndrome register (its bits 26 to 31) that the host tells apart.
pub const EC_UNKNOWN: u64 = 0x00;
pub const EC_WFX: u64 = 0x01;
pub const EC_SVC: u64 = 0x15;
pub const EC_HVC: u64 = 0x16;
pub const EC_SYSREG: u64 = 0x18;
pub const EC_INSTRUCTION_ABORT: u64 = 0x20;
pub const EC_PC_ALIGNMENT: u64 = 0x22;
pub const EC_DATA_ABORT: u64 = 0x24;
pub const EC_BREAKPOINT: u64 = 0x30;
pub const EC_STEP: u64 = 0x32;
pub const EC_WATCHPOINT: u64 = 0x34;
pub const EC_BRK: u64 = 0x3C;

/// The exception class of a syndrome.
pub fn class(syndrome: u64) -> u64 {
    (syndrome >> 26) & 0x3F
}

/// What an abort of the code (an instruction or data abort, from EL0) says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Abort {
    /// The code wrote, rather than read. A cache maintenance instruction reads.
    pub write: bool,
    pub execute: bool,
    /// No entry of the page tables led there, or one that is there did not allow it.
    pub translation: bool,
    pub permission: bool,
    /// The fault came while the processor read the page tables themselves.
    pub walk: bool,
}

/// What an instruction or data abort's syndrome says, or `None` for another exception.
pub fn abort(syndrome: u64) -> Option<Abort> {
    let class = class(syndrome);
    if class != EC_INSTRUCTION_ABORT && class != EC_DATA_ABORT {
        return None;
    }
    let status = syndrome & 0x3F;
    let data = class == EC_DATA_ABORT;
    Some(Abort {
        write: data && syndrome & (1 << 6) != 0 && syndrome & (1 << 8) == 0,
        execute: !data,
        // An address beyond the tables' range (0b0000xx), no entry (0b0001xx) or an entry not
        // used yet (0b0010xx) are all a page the process does not have there.
        translation: status < 0b00_1100,
        permission: status & 0b11_1100 == 0b00_1100,
        walk: syndrome & (1 << 7) != 0,
    })
}

pub(crate) const VALID: u64 = 0b11;
pub(crate) const BLOCK: u64 = 0b01;
/// AP[2:1] in bits 6 and 7: EL0 may read and write, EL0 may read, EL1 alone may read.
pub(crate) const AP_EL0_WRITE: u64 = 0b01 << 6;
const AP_EL0_READ: u64 = 0b11 << 6;
pub(crate) const AP_EL1_READ: u64 = 0b10 << 6;
const AP: u64 = 0b11 << 6;
/// Inner shareable, the access flag set, and not global (each process's own).
pub(crate) const SHAREABLE: u64 = 0b11 << 8;
pub(crate) const ACCESSED: u64 = 1 << 10;
pub(crate) const NOT_GLOBAL: u64 = 1 << 11;
/// Never run at EL1, never run at EL0.
pub(crate) const PXN: u64 = 1 << 53;
pub(crate) const UXN: u64 = 1 << 54;
const ADDRESS: u64 = 0x0000_FFFF_FFFF_F000;

/// `hvc #imm`, `eret`, and the instructions of [`FORGET`].
const fn hvc(imm: u16) -> u32 {
    0xD400_0002 | ((imm as u32) << 5)
}
const ERET: u32 = 0xD69F_03E0;
const TLBI_VMALLE1IS: u32 = 0xD508_831F;
const DSB_ISH: u32 = 0xD503_3B9F;
const ISB: u32 = 0xD503_3FDF;

/// The entry of the block that leads to the fixed pages.
pub(crate) const FIXED_BLOCK: u64 = BLOCK | AP_EL1_READ | SHAREABLE | ACCESSED | UXN;

/// The bytes of the fixed pages, from address 0: `FIXED_LEN` of them.
pub fn fixed_pages() -> Vec<u8> {
    let mut pages = vec![0u8; FIXED_LEN as usize];
    let mut put = |at: u64, value: u64| {
        let at = at as usize;
        pages[at..at + 8].copy_from_slice(&value.to_le_bytes());
    };
    put(EL1_TOP_TABLE + 511 * 8, EL1_BLOCKS | VALID);
    // EL1 reads and runs the fixed pages; EL0 has nothing of them.
    put(EL1_BLOCKS + 511 * 8, FIXED_BLOCK);
    let mut code = |at: u64, words: &[u32]| {
        for (index, word) in words.iter().enumerate() {
            let at = (ENTRY_PAGE + at) as usize + index * 4;
            pages[at..at + 4].copy_from_slice(&word.to_le_bytes());
        }
    };
    for entry in 0..ENTRIES {
        code(entry * ENTRY, &[hvc(entry as u16), ERET]);
    }
    // Every processor forgets the ways of this compartment's tables.
    code(
        FORGET - VECTORS,
        &[TLBI_VMALLE1IS, DSB_ISH, ISB, hvc(FORGOTTEN)],
    );
    pages
}

/// Whether `at` is an `hvc` of the fixed pages, at EL1's address: the first instruction of a
/// vector, or the last of [`FORGET`]. A hypervisor that leaves the compartment at such an `hvc`
/// may leave the processor at the instruction rather than behind it; it goes on behind it.
pub fn is_hvc(at: u64) -> bool {
    let vector = (VECTORS..VECTORS + ENTRIES * ENTRY).contains(&at) && (at - VECTORS) % ENTRY == 0;
    vector || at == FORGET + 12
}

/// `mrs x<rt>, <register>`, for a register by its encoding as the hypervisor's interface names
/// it: op0, op1, CRn, CRm and op2 from the top bit down.
pub const fn mrs(register: u16, rt: u32) -> u32 {
    0xD520_0000 | ((register as u32) << 5) | rt
}

/// The page tables of an ARM64 processor with pages of 4 KiB, as [`crate::tables`] writes them.
pub struct Arm64;

#[cfg(any(
    all(windows, any(target_arch = "x86_64", target_arch = "aarch64")),
    all(target_os = "macos", target_arch = "aarch64")
))]
impl crate::tables::Format for Arm64 {
    const TOP_TABLE: u64 = TOP_TABLE;
    const TABLES_AT: u64 = TABLES_AT;
    const TABLES_END: u64 = TABLES_END;
    const USER_END: u64 = USER_END;
    const FIXED_LEN: u64 = FIXED_LEN;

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

    const ROOM: u64 = ROOM;

    fn takes_away(before: u64, now: u64) -> bool {
        takes_away(before, now)
    }
}

/// The entry of a table above the last one that leads to the table at `table`. What the code may
/// do is in the last one's entries.
pub fn table_entry(table: u64) -> u64 {
    table | VALID
}

/// The entry of a last table for the page at `page` of the compartment, which the code may use as
/// `access` says. A page EL0 may write it may read; EL1 never runs it.
pub fn page_entry(page: u64, access: Access) -> u64 {
    let ap = if access.write {
        AP_EL0_WRITE
    } else {
        AP_EL0_READ
    };
    let mut entry = page | VALID | ap | SHAREABLE | ACCESSED | NOT_GLOBAL | PXN;
    if !access.execute {
        entry |= UXN;
    }
    entry
}

/// The first of the bits that are left to whoever writes the tables.
pub const ROOM: u64 = 1 << 55;

/// The page or the table `entry` leads to.
pub fn leads_to(entry: u64) -> u64 {
    entry & ADDRESS
}

fn writable(entry: u64) -> bool {
    entry & AP == AP_EL0_WRITE
}

/// Whether code that still goes by `before` reaches what it may not by `now`.
pub fn takes_away(before: u64, now: u64) -> bool {
    let moved = now & VALID == 0 || leads_to(before) != leads_to(now);
    moved || writable(before) && !writable(now) || now & !before & UXN != 0
}

/// The state of the code at EL0 (EL0t), and of EL1 with every exception masked (EL1h, DAIF).
pub const EL0: u64 = 0;
pub const EL1_MASKED: u64 = 0x3C5;
/// The bits of the state that a thread's kernel may give its code: N, Z, C and V, the single
/// step, DIT, TCO, SSBS and BTYPE. The mode is always EL0 and no exception is masked.
pub const PSTATE_USER: u64 =
    0xF000_0000 | (1 << 21) | (1 << 24) | (1 << 25) | (1 << 12) | (3 << 10);

/// How the processor runs EL0 and EL1, as a Linux kernel sets it for its processes: the MMU and
/// the caches on, the stack aligned, EL0 allowed the cache type, `dc zva`, cache maintenance,
/// `wfi` and `wfe` (which the hypervisor answers), and the bits that read as one. Pointer
/// authentication is off until the thread's kernel turns its keys on ([`SCTLR_KEYS`]).
pub const SCTLR: u64 = 0x34D5_D81D;
/// The four keys of pointer authentication on (EnIA, EnIB, EnDA, EnDB).
pub const SCTLR_KEYS: u64 = (1 << 31) | (1 << 30) | (1 << 27) | (1 << 13);

/// [`SCTLR`] with the keys of pointer authentication on that `enabled` names, a bit each in the
/// order APIA, APIB, APDA and APDB, as a Linux kernel's PR_PAC_APIAKEY to PR_PAC_APDBKEY: EnIA,
/// EnIB, EnDA and EnDB. Other bits of `enabled` are ignored.
///
/// `keeps_off` as [`sctlr`] has it.
pub fn sctlr_keys(enabled: u64, keeps_off: bool) -> u64 {
    const ENABLES: [u64; 4] = [1 << 31, 1 << 30, 1 << 27, 1 << 13];
    ENABLES
        .iter()
        .enumerate()
        .filter(|&(key, _)| enabled & (1 << key) != 0)
        .fold(sctlr(keeps_off), |sctlr, (_, &enable)| sctlr | enable)
}

/// The bit of SCTLR_EL1 without which each exception that comes to EL1 turns [`PSTATE_PAN`] on (SPAN).
const SPAN: u64 = 1 << 23;
/// The bit of the state that keeps EL1 off the memory that EL0 may use, but for the instructions that have
/// EL0's rights there (PAN).
const PSTATE_PAN: u64 = 1 << 22;

/// [`SCTLR`], with EL1 kept off a program's memory from its first instruction on where the processor can do
/// that (`keeps_off`).
pub const fn sctlr(keeps_off: bool) -> u64 {
    if keeps_off {
        SCTLR & !SPAN
    } else {
        SCTLR
    }
}

/// The state in which an exception begins at EL1 on a processor whose SCTLR_EL1 is `sctlr`.
pub fn el1_state(sctlr: u64) -> u64 {
    EL1_MASKED | if sctlr & SPAN == 0 { PSTATE_PAN } else { 0 }
}
/// The single step's bit of the state: one instruction runs, then a step exception.
pub const PSTATE_SS: u64 = 1 << 21;
/// The single step, and the breakpoints and watchpoints, in MDSCR_EL1.
pub const MDSCR_STEP: u64 = 1;
pub const MDSCR_BREAKPOINTS: u64 = 1 << 15;

/// How the processor walks the tables: 48 bits on either side, pages of 4 KiB, write-back caches,
/// inner shareable, the top byte of the code's addresses ignored (as Android's tagged pointers
/// need), and output addresses of `bits` bits.
pub fn tcr(bits: u32) -> u64 {
    let range = match bits {
        ..=32 => 0,
        33..=36 => 1,
        37..=40 => 2,
        41..=42 => 3,
        43..=44 => 4,
        _ => 5,
    };
    let t0 = 16 | (1 << 8) | (1 << 10) | (3 << 12);
    let t1 = (16 << 16) | (1 << 24) | (1 << 26) | (3 << 28) | (2 << 30);
    t0 | t1 | ((range & 0b111) << 32) | (1 << 37)
}

/// Normal memory, write-back, as attribute 0.
pub const MAIR: u64 = 0xFF;
/// The floating point and vector registers do not trap at EL0 or EL1.
pub const CPACR: u64 = 3 << 20;
/// EL0 reads the virtual counter, as Linux has it for the vDSO's clocks.
pub const CNTKCTL: u64 = 1 << 1;

/// The parts of a breakpoint's control a thread's debugger may set: on, at EL0 only, and which
/// bytes. Linked and context breakpoints are its kernel's own.
const BCR_USER: u64 = 1 | (0b1111 << 5);
const BCR_EL0: u64 = 0b10 << 1;
/// The parts of a watchpoint's control: on, at EL0 only, loads or stores, which bytes, a mask.
const WCR_USER: u64 = 1 | (0b11 << 3) | (0xFF << 5) | (0x1F << 24);
const WCR_EL0: u64 = 0b10 << 1;

/// Whether a breakpoint with this address and control is one a thread's debugger may set.
pub fn breakpoint_allowed(address: u64, control: u64) -> bool {
    let off = control & 1 == 0;
    let user = control & !(BCR_USER | BCR_EL0) == 0 && control & BCR_EL0 == BCR_EL0;
    off && control == 0 || user && address < USER_END && address % 4 == 0
}

/// Whether a watchpoint with this address and control is one a thread's debugger may set.
pub fn watchpoint_allowed(address: u64, control: u64) -> bool {
    let off = control & 1 == 0;
    let user = control & !(WCR_USER | WCR_EL0) == 0 && control & WCR_EL0 == WCR_EL0;
    off && control == 0 || user && address < USER_END && address % 8 == 0
}

/// How many breakpoints and watchpoints a processor has, from ID_AA64DFR0_EL1.
pub fn debug_counts(dfr0: u64) -> (u8, u8) {
    let breakpoints = ((dfr0 >> 12) & 0xF) as u8 + 1;
    let watchpoints = ((dfr0 >> 20) & 0xF) as u8 + 1;
    (breakpoints, watchpoints)
}

/// Whether a processor has pointer authentication, from ID_AA64ISAR1_EL1 and ID_AA64ISAR2_EL1:
/// its address keys by QARMA (APA), by another algorithm (API), or by QARMA3 (APA3).
pub fn authenticates(isar1: u64, isar2: u64) -> bool {
    (isar1 >> 4) & 0xF != 0 || (isar1 >> 8) & 0xF != 0 || (isar2 >> 12) & 0xF != 0
}

/// The magic numbers of the records of a signal's frame that hold a thread's vector registers,
/// as ARM64's Linux writes them: `fpsimd_context` and `sve_context`.
pub const FPSIMD_MAGIC: u32 = 0x4650_8001;
pub const SVE_MAGIC: u32 = 0x5356_4501;
/// The size of a `fpsimd_context` record: its head, FPSR and FPCR, and 32 registers of 16 bytes.
pub const FPSIMD_RECORD: usize = 8 + 4 + 4 + 32 * 16;
/// The size of a `sve_context` record before its registers: its head, the vector length, its
/// flags and four bytes of nothing.
pub const SVE_HEAD: usize = 16;
/// The longest vectors the architecture allows, in bytes.
pub const SVE_LENGTH_MOST: u16 = 256;
/// The most bytes the records of a thread's vector registers take ([`Vectors::records`]).
pub const RECORDS_MOST: usize = FPSIMD_RECORD + sve_record_len(SVE_LENGTH_MOST);

/// How many bytes the SVE registers of a thread whose vectors are `length` bytes long take, in
/// the order a signal's frame holds them: Z0 to Z31, then P0 to P15 and FFR, an eighth as long.
pub const fn sve_registers_len(length: u16) -> usize {
    let length = length as usize;
    32 * length + 17 * (length / 8)
}

/// The size of a `sve_context` record that holds the registers of vectors `length` bytes long.
pub const fn sve_record_len(length: u16) -> usize {
    (SVE_HEAD + sve_registers_len(length)).next_multiple_of(16)
}

/// The head of a `sve_context` record with the registers of vectors `length` bytes long, and no
/// flags: the thread is not in SME's streaming mode.
pub fn sve_head(length: u16) -> [u8; SVE_HEAD] {
    let mut head = [0; SVE_HEAD];
    head[..4].copy_from_slice(&SVE_MAGIC.to_le_bytes());
    head[4..8].copy_from_slice(&(sve_record_len(length) as u32).to_le_bytes());
    head[8..10].copy_from_slice(&length.to_le_bytes());
    head
}

/// The parts of an area of records ([`Vectors::records`]), where the area has them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Records<'a> {
    /// The whole `fpsimd_context` record, [`FPSIMD_RECORD`] bytes.
    pub fpsimd: &'a [u8],
    /// The registers of the `sve_context` record, when it has any.
    pub sve: Option<&'a [u8]>,
}

/// Finds the records in `area`, for a thread whose processor has SVE registers `sve_length` bytes
/// long, or none. `None` when the area is not one such a thread can have: no `fpsimd_context`
/// first, a record of another kind, SVE registers of another length, or SVE on a processor
/// without it.
pub fn split_records(area: &[u8], sve_length: Option<u16>) -> Option<Records<'_>> {
    let word = |at: usize| Some(u32::from_le_bytes(area.get(at..at + 4)?.try_into().ok()?));
    if word(0)? != FPSIMD_MAGIC || word(4)? as usize != FPSIMD_RECORD {
        return None;
    }
    let mut records = Records {
        fpsimd: area.get(..FPSIMD_RECORD)?,
        sve: None,
    };
    let mut at = FPSIMD_RECORD;
    let mut sve_seen = false;
    while at < area.len() {
        let (magic, size) = (word(at)?, word(at + 4)? as usize);
        // An end record, which a kernel may leave behind the others.
        if magic == 0 && size == 0 {
            break;
        }
        if size < 8 || size % 16 != 0 || area.len() - at < size {
            return None;
        }
        if magic != SVE_MAGIC || sve_seen {
            return None;
        }
        sve_seen = true;
        let length = sve_length?;
        let record = &area[at..at + size];
        let flags = u16::from_le_bytes([*record.get(10)?, *record.get(11)?]);
        if u16::from_le_bytes([*record.get(8)?, *record.get(9)?]) != length || flags != 0 {
            return None;
        }
        let wanted = sve_registers_len(length);
        if size >= SVE_HEAD + wanted {
            records.sve = Some(&record[SVE_HEAD..SVE_HEAD + wanted]);
        } else if size != SVE_HEAD {
            return None;
        }
        at += size;
    }
    Some(records)
}

/// Writes the records of a thread's vector registers at the start of `into`, as
/// [`Vectors::records`] lays them out, and returns their length: `fpsimd` is the thread's
/// `fpsimd_context` record, `sve_length` the length of its Z registers where its processor has
/// them, and `sve` its SVE registers where it has more of them than its V registers, whose bytes
/// are then the start of each Z register and all the rest of them zero.
pub fn write_records(
    fpsimd: &[u8],
    sve_length: Option<u16>,
    sve: Option<&[u8]>,
    into: &mut [u8; RECORDS_MOST],
) -> Option<usize> {
    into[..FPSIMD_RECORD].copy_from_slice(fpsimd.get(..FPSIMD_RECORD)?);
    let Some(length) = sve_length else {
        return Some(FPSIMD_RECORD);
    };
    if length > SVE_LENGTH_MOST {
        return None;
    }
    let len = FPSIMD_RECORD + sve_record_len(length);
    let record = &mut into[FPSIMD_RECORD..len];
    record.fill(0);
    record[..SVE_HEAD].copy_from_slice(&sve_head(length));
    let registers = &mut record[SVE_HEAD..SVE_HEAD + sve_registers_len(length)];
    match sve {
        Some(sve) => registers.copy_from_slice(sve.get(..registers.len())?),
        None => {
            for (number, v) in fpsimd[16..FPSIMD_RECORD].chunks_exact(16).enumerate() {
                let at = number * usize::from(length);
                registers[at..at + 16].copy_from_slice(v);
            }
        }
    }
    Some(len)
}

/// A thread's floating point and vector registers, and its SVE registers where its processor
/// has them: what the kernel puts in a signal's frame and shows a debugger.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Vectors {
    /// V0 to V31, each as its 16 bytes in memory.
    pub v: [[u8; 16]; 32],
    pub fpsr: u32,
    pub fpcr: u32,
    /// The SVE registers, where the processor has them.
    pub sve: Option<Sve>,
}

/// A thread's SVE registers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sve {
    /// The length of each Z register in bytes.
    pub length: u16,
    /// Z0 to Z31, P0 to P15 and FFR, each as its bytes in memory ([`sve_registers_len`]).
    pub registers: Vec<u8>,
}

impl Vectors {
    /// The registers of a thread that starts: all zero. `sve_length` is the length of the Z
    /// registers where the processor has them.
    pub fn zero(sve_length: Option<u16>) -> Self {
        Vectors {
            v: [[0; 16]; 32],
            fpsr: 0,
            fpcr: 0,
            sve: sve_length.map(|length| Sve {
                length,
                registers: vec![0; sve_registers_len(length)],
            }),
        }
    }

    /// The records of a signal's frame that hold these registers, one after the other:
    /// `fpsimd_context`, then `sve_context` where the processor has SVE. Each record's size is a
    /// multiple of 16, and no end record follows them.
    pub fn records(&self) -> Vec<u8> {
        let mut area = Vec::with_capacity(FPSIMD_RECORD);
        area.extend(FPSIMD_MAGIC.to_le_bytes());
        area.extend((FPSIMD_RECORD as u32).to_le_bytes());
        area.extend(self.fpsr.to_le_bytes());
        area.extend(self.fpcr.to_le_bytes());
        for register in &self.v {
            area.extend(register);
        }
        if let Some(sve) = &self.sve {
            let size = sve_record_len(sve.length);
            area.extend(sve_head(sve.length));
            area.extend(&sve.registers);
            area.resize(FPSIMD_RECORD + size, 0);
        }
        area
    }

    /// The registers in `area`, records as [`Vectors::records`] writes them, for a thread whose
    /// processor has SVE registers `sve_length` bytes long, or none. `None` when the area is not
    /// one such a thread can have: no `fpsimd_context` first, a record of another kind, SVE
    /// registers of another length, or SVE on a processor without it.
    ///
    /// Where the processor has SVE and the area gives no SVE registers, each Z register is its V
    /// register with zeros above it, and P0 to P15 and FFR are zero, as a kernel takes a frame
    /// with no SVE registers in it.
    pub fn from_records(area: &[u8], sve_length: Option<u16>) -> Option<Self> {
        let records = split_records(area, sve_length)?;
        let word = |at: usize| {
            Some(u32::from_le_bytes(
                records.fpsimd[at..at + 4].try_into().ok()?,
            ))
        };
        let mut vectors = Vectors {
            v: [[0; 16]; 32],
            fpsr: word(8)?,
            fpcr: word(12)?,
            sve: None,
        };
        for (number, register) in vectors.v.iter_mut().enumerate() {
            let at = 16 + number * 16;
            register.copy_from_slice(&records.fpsimd[at..at + 16]);
        }
        if let (Some(length), Some(registers)) = (sve_length, records.sve) {
            vectors.sve = Some(Sve {
                length,
                registers: registers.to_vec(),
            });
        }
        if let (Some(length), None) = (sve_length, &vectors.sve) {
            let mut registers = vec![0; sve_registers_len(length)];
            for (number, register) in vectors.v.iter().enumerate() {
                let at = number * usize::from(length);
                registers[at..at + 16].copy_from_slice(register);
            }
            vectors.sve = Some(Sve { length, registers });
        }
        Some(vectors)
    }
}

/// Why a thread's code left its compartment, as a hypervisor of ARM64 processors says it.
#[cfg(all(target_arch = "aarch64", any(windows, target_os = "macos")))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Left {
    /// The code raised an exception that the processor took to EL1, and the vectors' entry
    /// `entry` left the compartment: `syndrome` and `address` are ESR_EL1 and FAR_EL1, and the
    /// thread stands at the entry's `eret`.
    Vector {
        entry: u8,
        syndrome: u64,
        address: u64,
    },
    /// The hypervisor took an exception of the code itself (ESR_EL2's `syndrome`) and has no
    /// answer to it. The thread stands at the instruction, at EL0. The Windows Hypervisor
    /// Platform answers every such exception itself, and never says this.
    #[cfg_attr(windows, allow(dead_code))]
    Trapped {
        syndrome: u64,
    },
    /// The way into the kernel's code or back left the compartment, or that code did by a function of
    /// that way ([`crate::door::Doorway`]). `number` is what its `hvc` says.
    Called {
        number: u16,
    },
    /// The code reached `address`, whose way leads to the address `at` of the compartment, where the
    /// host has no memory. `syndrome` is the hypervisor's abort.
    Memory {
        at: u64,
        address: u64,
        syndrome: u64,
    },
    Stopped {
        at: u64,
    },
    Broken {
        reason: i32,
    },
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fr48_the_keys_a_kernel_enables_turn_on_their_own_sctlr_bits() {
        assert_eq!(sctlr_keys(0, false), SCTLR);
        assert_eq!(sctlr_keys(0b0001, true), SCTLR & !SPAN | (1 << 31));
        assert_eq!(sctlr_keys(0b1111, false), SCTLR | SCTLR_KEYS);
        assert_eq!(sctlr_keys(0b0001, false), SCTLR | (1 << 31));
        assert_eq!(sctlr_keys(0b0010, false), SCTLR | (1 << 30));
        assert_eq!(sctlr_keys(0b0100, false), SCTLR | (1 << 27));
        assert_eq!(sctlr_keys(0b1000, false), SCTLR | (1 << 13));
        // The generic key has no bit of its own: it is always on where the processor has it.
        assert_eq!(sctlr_keys(0b1_0000, false), SCTLR);
    }

    #[test]
    fn fr49_records_written_from_a_signals_frame_are_the_ones_the_kernel_reads() {
        for sve_length in [None, Some(16), Some(32), Some(SVE_LENGTH_MOST)] {
            let mut vectors = Vectors::zero(sve_length);
            for (number, v) in vectors.v.iter_mut().enumerate() {
                *v = [number as u8 + 1; 16];
            }
            vectors.fpcr = 0x0100_0000;
            let mut fpsimd = vectors.records();
            fpsimd.truncate(FPSIMD_RECORD);
            // With no SVE registers in the frame, each Z register is its V register.
            let mut into = [0xFF; RECORDS_MOST];
            let len = write_records(&fpsimd, sve_length, None, &mut into).unwrap();
            let read = Vectors::from_records(&into[..len], sve_length).unwrap();
            assert_eq!(read, Vectors::from_records(&fpsimd, sve_length).unwrap());
            assert_eq!(read.records(), &into[..len]);
            // With them, they are as the frame has them.
            if let Some(length) = sve_length {
                let registers: Vec<u8> =
                    (0..sve_registers_len(length)).map(|at| at as u8).collect();
                let len = write_records(&fpsimd, sve_length, Some(&registers), &mut into).unwrap();
                let records = split_records(&into[..len], sve_length).unwrap();
                assert_eq!(records.sve, Some(&registers[..]));
                assert_eq!(records.fpsimd, &fpsimd[..]);
            }
        }
    }

    fn word(pages: &[u8], at: u64) -> u32 {
        u32::from_le_bytes(pages[at as usize..at as usize + 4].try_into().unwrap())
    }

    fn entry(pages: &[u8], at: u64) -> u64 {
        u64::from_le_bytes(pages[at as usize..at as usize + 8].try_into().unwrap())
    }

    #[test]
    fn fr52_an_entry_allows_what_the_kernel_allows_and_no_more() {
        let page = 0x12_3456_7000;
        let read = page_entry(page, Access::READ);
        let write = page_entry(page, Access::READ_WRITE);
        let execute = page_entry(page, Access::READ_EXECUTE);
        for entry in [read, write, execute] {
            assert_eq!(leads_to(entry), page);
            // A page, and never one EL1 runs.
            assert_eq!(entry & (VALID | PXN), VALID | PXN);
        }
        assert_eq!((read & AP, read & UXN), (AP_EL0_READ, UXN));
        assert_eq!((write & AP, write & UXN), (AP_EL0_WRITE, UXN));
        assert_eq!((execute & AP, execute & UXN), (AP_EL0_READ, 0));
        assert!(!takes_away(read, write) && !takes_away(read, execute));
        assert!(takes_away(write, read) && takes_away(execute, read));
        assert!(takes_away(read, page_entry(page + PAGE, Access::READ)));
        assert!(takes_away(read, 0));
    }

    #[test]
    fn fr52_no_user_address_leads_anywhere_before_the_process_has_memory() {
        let pages = fixed_pages();
        let user = &pages[TOP_TABLE as usize..(TOP_TABLE + PAGE) as usize];
        assert!(user.iter().all(|&byte| byte == 0));
    }

    #[test]
    fn fr48_user_code_cannot_reach_the_el1_mapping() {
        let pages = fixed_pages();
        let block = entry(&pages, EL1_BLOCKS + 511 * 8);
        assert_eq!(block & AP, AP_EL1_READ, "EL0 has no access");
        assert_ne!(block & UXN, 0, "EL0 never runs it");
        assert_eq!(leads_to(block), 0);
        // The block covers the fixed pages at the address VBAR_EL1 names.
        assert_eq!(VECTORS - EL1_BASE, ENTRY_PAGE);
        assert_eq!((VECTORS >> 39) & 511, 511);
        assert_eq!((VECTORS >> 30) & 511, 511);
    }

    #[test]
    fn fr48_every_vector_leaves_the_compartment_and_returns_to_the_code() {
        let pages = fixed_pages();
        for index in 0..ENTRIES {
            let at = ENTRY_PAGE + index * ENTRY;
            assert_eq!(word(&pages, at), hvc(index as u16));
            assert_eq!(word(&pages, at + 4), ERET);
        }
        // `svc` from EL0 comes to the entry for a synchronous exception from a lower level.
        assert_eq!(u64::from(FROM_EL0) * ENTRY, 0x400);
        assert_eq!(hvc(0), 0xD400_0002);
        assert_eq!(hvc(8), 0xD400_0102);
        // mrs x0, id_aa64isar2_el1
        assert_eq!(mrs(0xC032, 0), 0xD538_0640);
        let forget = FORGET - EL1_BASE;
        assert_eq!(word(&pages, forget + 12), hvc(FORGOTTEN));
    }

    #[test]
    fn fr48_a_system_call_and_the_aborts_are_told_apart_by_their_syndrome() {
        // svc #0
        assert_eq!(class(0x5600_0000), EC_SVC);
        assert_eq!(abort(0x5600_0000), None);
        // A write that found no entry, at level 3.
        let write = abort((EC_DATA_ABORT << 26) | (1 << 6) | 0b000111).unwrap();
        assert!(write.write && write.translation && !write.permission && !write.execute);
        // A read refused by an entry that is there.
        let refused = abort((EC_DATA_ABORT << 26) | 0b001111).unwrap();
        assert!(!refused.write && refused.permission && !refused.translation);
        // A fetch from a page that may not be run.
        let fetch = abort((EC_INSTRUCTION_ABORT << 26) | 0b001111).unwrap();
        assert!(fetch.execute && !fetch.write && fetch.permission);
        // Cache maintenance reads, whatever WnR says.
        let maintenance = abort((EC_DATA_ABORT << 26) | (1 << 8) | (1 << 6) | 0b000111);
        assert!(!maintenance.unwrap().write);
    }

    #[test]
    fn fr48_a_debugger_sets_only_breakpoints_of_the_code_at_el0() {
        let on = 1 | BCR_EL0 | (0b1111 << 5);
        assert!(breakpoint_allowed(0x40_0000, on));
        assert!(breakpoint_allowed(0, 0));
        assert!(!breakpoint_allowed(0x40_0002, on), "not an instruction");
        assert!(!breakpoint_allowed(USER_END, on), "not the process's");
        assert!(!breakpoint_allowed(0x40_0000, on & !BCR_EL0), "EL1's too");
        assert!(!breakpoint_allowed(0x40_0000, on | (1 << 20)), "linked");
        let watch = 1 | WCR_EL0 | (0b11 << 3) | (0xFF << 5);
        assert!(watchpoint_allowed(0x60_0000, watch));
        assert!(!watchpoint_allowed(0x60_0004, watch));
        assert!(
            !watchpoint_allowed(0x60_0000, watch | (1 << 13)),
            "high bits"
        );
        assert_eq!(debug_counts(0x0000_0000_0010_5000), (6, 2));
    }

    #[test]
    fn fr48_the_vector_registers_are_the_records_of_a_signals_frame() {
        let mut vectors = Vectors::zero(None);
        vectors.v[1][..8].copy_from_slice(&0x42_u64.to_le_bytes());
        (vectors.fpsr, vectors.fpcr) = (0x1F, 0x0300_0000);
        let area = vectors.records();
        assert_eq!(area.len(), FPSIMD_RECORD);
        assert_eq!(area[..4], FPSIMD_MAGIC.to_le_bytes());
        assert_eq!(area[4..8], 528_u32.to_le_bytes());
        assert_eq!(area[8..12], 0x1F_u32.to_le_bytes());
        assert_eq!(area[32..40], 0x42_u64.to_le_bytes());
        assert_eq!(Vectors::from_records(&area, None), Some(vectors.clone()));
        assert_eq!(Vectors::from_records(&area[..100], None), None);
        // A processor without SVE takes no SVE record.
        let with_sve = Vectors::zero(Some(16)).records();
        assert_eq!(Vectors::from_records(&with_sve, None), None);
        // One with SVE makes its Z registers of the V registers when the area has none.
        let taken = Vectors::from_records(&area, Some(32)).unwrap();
        let sve = taken.sve.unwrap();
        assert_eq!(sve.registers.len(), sve_registers_len(32));
        assert_eq!(sve.registers[32..40], 0x42_u64.to_le_bytes());
        assert!(sve.registers[40..64].iter().all(|&byte| byte == 0));
    }

    #[test]
    fn fr48_the_sve_record_is_as_arm64s_linux_writes_it() {
        let mut vectors = Vectors::zero(Some(16));
        vectors.sve.as_mut().unwrap().registers[0] = 7;
        let area = vectors.records();
        let sve = &area[FPSIMD_RECORD..];
        assert_eq!(sve[..4], SVE_MAGIC.to_le_bytes());
        // 16 bytes of head, 32 Z of 16 bytes, 17 P and FFR of 2 bytes, up to a multiple of 16.
        assert_eq!(sve[4..8], 576_u32.to_le_bytes());
        assert_eq!(sve[8..10], 16_u16.to_le_bytes());
        assert_eq!(sve[16], 7);
        assert_eq!(Vectors::from_records(&area, Some(16)), Some(vectors));
        assert_eq!(
            Vectors::from_records(&area, Some(32)),
            None,
            "another length"
        );
    }

    #[test]
    fn fr48_the_tables_cover_48_bits_with_pages_of_4_kib_and_ignore_the_top_byte() {
        let tcr = tcr(40);
        assert_eq!(tcr & 0x3F, 16);
        assert_eq!((tcr >> 16) & 0x3F, 16);
        assert_eq!((tcr >> 14) & 3, 0, "TTBR0 granule 4 KiB");
        assert_eq!((tcr >> 30) & 3, 2, "TTBR1 granule 4 KiB");
        assert_eq!((tcr >> 32) & 7, 2);
        assert_ne!(tcr & (1 << 37), 0);
    }
}
