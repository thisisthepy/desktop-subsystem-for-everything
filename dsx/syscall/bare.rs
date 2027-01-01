//! The compartment of a kernel that brings its own page tables, before it has any process: the guest
//! kernel's process runs the kernel's start and its own threads here.
//!
//! The kernels that are built for a host process need none: their code is the host's own
//! (`dsx/kernel`). One that is run as its maker built it, DSW's, does what only the most privileged
//! code may, so all of it runs in compartments: a program's calls in the program's
//! ([`crate::compartment`]), and what is no program's in this one. It is one processor whose memory is
//! the pool, and nothing is in the way of the kernel's own tables, segments and gates. What leaves
//! it is what no memory answers: a port, a register of the processor's that the hypervisor does not
//! know, an address where nothing is. There is no device among them.
//!
//! The processor is described as the host's own, with two differences that are true of it: it is alone, and
//! it can do only what the host's hypervisor lets it. It says nothing of that hypervisor: a kernel that
//! hears of one asks it for services, and there are none here to give.

use crate::x86_64::{Reg, Value};

#[cfg(all(
    target_arch = "x86_64",
    any(windows, all(target_os = "linux", feature = "compartment-on-linux"))
))]
#[path = "bare_machine.rs"]
mod machine;
#[cfg(all(
    target_arch = "x86_64",
    any(windows, all(target_os = "linux", feature = "compartment-on-linux"))
))]
pub use machine::{ticks, Bare, Raiser, Registers, Stopper};

/// Where a table of the processor's is, and its last byte.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Table {
    pub base: u64,
    pub limit: u16,
}

/// What the processor begins with.
#[derive(Debug, Clone)]
pub struct Start {
    pub registers: Vec<(Reg, Value)>,
    /// The table of segments, and that of gates.
    pub segments: Table,
    pub gates: Table,
    /// The state segment: its selector, where it is, and its last byte.
    pub task: (u16, Table),
}

/// Why the code left the compartment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Left {
    /// The processor said `hlt`, on a host that tells of it. Where the hypervisor keeps the processor's
    /// interrupt controller, a processor with nothing to do sleeps in the host until something comes
    /// for it, and the run goes on.
    Halted,
    /// It read a port, `len` bytes of it. [`Bare::give`] is the answer.
    PortRead { port: u16, len: u8 },
    /// It wrote to a port.
    PortWrite { port: u16, len: u8, value: u32 },
    /// It read a register that the hypervisor does not know. [`Bare::give`] is the answer, or
    /// [`Bare::refuse`].
    RegisterRead { number: u32 },
    /// It wrote one. [`Bare::refuse`] says that there is none.
    RegisterWrite { number: u32, value: u64 },
    /// It made a fault, where they are watched for ([`Bare::watching`]). It stands there still, and the next
    /// run goes on to its own handler.
    Fault(Fault),
    /// It went on to the instruction at `at`, where each is told of ([`Bare::watching`]).
    Step { at: u64 },
    /// It is about to touch the byte `at` of the memory that is looked at ([`Bare::look_at`]), with the
    /// instruction at `from`. The next run has it do so.
    Touch {
        at: u64,
        write: bool,
        from: u64,
        /// It reads the instruction itself there.
        runs: bool,
        /// The address that the code has for what it wants, where the host tells it: no hypervisor on AMD's
        /// processors does. The processor also touches the tables that lead there, for the same address.
        address: Option<u64>,
    },
    /// It reached for memory where the compartment has none.
    Missing { at: u64, write: bool },
    /// Whoever runs it was interrupted ([`Error`]'s kind of the same name).
    Interrupted,
    /// The processor cannot go on, in the words of the host.
    Broken(String),
}

/// A fault that the code made, which went on to the code's own handler.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Fault {
    /// Its number, and the code that some have.
    pub vector: u8,
    pub code: u32,
    /// What a page fault was at.
    pub address: u64,
    /// The instruction that made it.
    pub at: u64,
}

/// How often the code left the compartment so far, by why.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Counts {
    /// It asked what the processor is.
    pub cpuid: u64,
    /// It reached for memory that it did not have yet, or that is not there.
    pub memory: u64,
    pub ports: u64,
    /// It used a register that the hypervisor does not know.
    pub registers: u64,
    /// It made a fault, where they are watched for.
    pub faults: u64,
    /// It went on without telling of its instructions, and was found to and told to go on telling.
    pub lost: u64,
}

/// The processor's own interrupt controller, as a report has it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Controller {
    /// Its register of whether it is on (bit 8).
    pub on: u32,
    /// What its timer does when it ends, what it began with, and what is left.
    pub timer: u32,
    pub begun: u32,
    pub left: u32,
}

/// The registers of the processor, as a report has them.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Standing {
    pub at: u64,
    pub stack: u64,
    pub flags: u64,
    /// The first argument and the result of a function.
    pub result: u64,
    /// The first four of a function on Windows: rcx, rdx, r8 and r9.
    pub given: [u64; 4],
    /// Those that a function there leaves as they were: rbx, rbp, rsi, rdi and r12 to r15.
    pub kept: [u64; 8],
    pub tables: u64,
    /// The register that turns on 64-bit code, pages without code, and programs' calls (EFER).
    pub modes: u64,
    /// The last address that a page fault was at.
    pub fault: u64,
    /// The code runs with a program's rights.
    pub program: bool,
}

/// A page fault, and the fault that a processor makes of two.
#[cfg_attr(not(all(target_arch = "x86_64", windows)), allow(dead_code))]
const PAGE_FAULT: u8 = 14;
#[cfg_attr(not(all(target_arch = "x86_64", windows)), allow(dead_code))]
const DOUBLE_FAULT: u8 = 8;

/// What a processor does with a fault.
#[cfg_attr(not(all(target_arch = "x86_64", windows)), allow(dead_code))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Then {
    /// It goes to the fault's handler.
    Goes,
    /// It goes to that of [`DOUBLE_FAULT`] instead, with a code of 0.
    Doubles,
    /// It stops for good.
    Stops,
}

/// What a processor does with the fault `next` that it made on its way to the handler of `first`, as its
/// maker's manual has it in a table.
#[cfg_attr(not(all(target_arch = "x86_64", windows)), allow(dead_code))]
fn then(first: u8, next: u8) -> Then {
    // Divide error, those of a segment, protection, and control protection.
    let adds = |vector: u8| matches!(vector, 0 | 10..=13 | 21);
    // Virtualization's own counts as one too.
    let pages = |vector: u8| matches!(vector, PAGE_FAULT | 20);
    match first {
        DOUBLE_FAULT if adds(next) || pages(next) => Then::Stops,
        _ if adds(first) && adds(next) => Then::Doubles,
        _ if pages(first) && (adds(next) || pages(next)) => Then::Doubles,
        _ => Then::Goes,
    }
}

/// Where the processor reads and writes on its way to a handler: the gate, the segments, its state, and the
/// stack that it goes on to.
#[cfg_attr(not(all(target_arch = "x86_64", windows)), allow(dead_code))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Way {
    /// The number of the handler's fault.
    vector: u8,
    gate: u64,
    segments: Table,
    task: Table,
    /// Where the stack ends that the handler begins with.
    stack: u64,
}

/// Whether `fault`, made where the code still stands as it did when the processor was sent to a handler, was
/// made on that way. If not, the handler came back and the code made it again.
#[cfg_attr(not(all(target_arch = "x86_64", windows)), allow(dead_code))]
fn is_on_way(fault: &Fault, way: &Way) -> bool {
    let within = |base: u64, len: u64| fault.address.wrapping_sub(base) < len;
    match fault.vector {
        // Their code says that it was nothing that the instruction itself did. AMD's processors do not say that where the
        // hypervisor sent them to the handler, but which gate was wrong: that of the handler.
        10..=13 => {
            const NOT_ITS_OWN: u32 = 1;
            const A_GATE: u32 = 1 << 1;
            fault.code & NOT_ITS_OWN != 0
                || fault.code & A_GATE != 0 && fault.code >> 3 == u32::from(way.vector)
        }
        PAGE_FAULT => {
            // Five words and a code are put on the stack, which begins at a multiple of 16.
            const FRAME: u64 = 6 * 8;
            within(way.gate, 16)
                || within(way.segments.base, u64::from(way.segments.limit) + 1)
                || within(way.task.base, u64::from(way.task.limit) + 1)
                || within((way.stack & !15).wrapping_sub(FRAME), FRAME)
        }
        _ => false,
    }
}

/// Where a processor has its own interrupt controller as it starts. The hypervisor answers there.
pub const LOCAL_APIC: u64 = 0xFEE0_0000;

/// The leaves in which a hypervisor says what it is. No processor has any of them.
#[cfg_attr(
    not(all(
        target_arch = "x86_64",
        any(windows, all(target_os = "linux", feature = "compartment-on-linux"))
    )),
    allow(dead_code)
)]
const HYPERVISORS: std::ops::Range<u32> = 0x4000_0000..0x5000_0000;

/// What `cpuid` says of the one processor of such a compartment, for the four `values` that the
/// host's hypervisor says for the leaf: eax, ebx, ecx and edx. `on` is what the code turned on (CR4), of which two bits
/// say.
// It is the same on every host, and used on those that make such a compartment.
#[cfg_attr(
    not(all(
        target_arch = "x86_64",
        any(windows, all(target_os = "linux", feature = "compartment-on-linux"))
    )),
    allow(dead_code)
)]
fn described(leaf: u32, subleaf: u32, values: [u32; 4], on: u64) -> [u32; 4] {
    let [eax, ebx, ecx, edx] = values;
    let follows =
        |word: u32, bit: u32, of: u32| word & !(1 << bit) | ((on >> of & 1) as u32) << bit;
    match (leaf, subleaf) {
        // One processor, the first. The highest bit of the third word is a hypervisor's to set. Whether the extended state is on is the
        // code's own to turn on, and so is the use of protection keys.
        (1, _) => [
            eax,
            (ebx & 0xFFFF) | 1 << 16,
            follows(ecx & !(1 << 31), 27, 18),
            edx,
        ],
        (7, 0) => [eax, ebx, follows(ecx, 4, 22), edx],
        // The timer of its interrupt controller goes on whatever the processor does: the hypervisor keeps it by
        // the host's clock, and a processor that waits is woken by it. Without this bit a kernel looks for
        // another clock, and there is none.
        (6, _) => [eax | 1 << 2, ebx, ecx, edx],
        // The caches are shared with no other processor.
        (4, _) => [eax & 0x3FFF, ebx, ecx, edx],
        // A core of one thread, and a package of one core.
        (0xB | 0x1F, 0) => [0, 1, 0x100, 0],
        (0xB | 0x1F, 1) => [0, 1, 0x201, 0],
        (0xB | 0x1F, _) => [0, 0, subleaf & 0xFF, 0],
        // The same in AMD's words.
        (0x8000_0008, _) => [eax, ebx, ecx & 0xFFFF_0000, edx],
        (0x8000_001E, _) => [0, ebx & 0xFFFF_0000, 0, 0],
        (0x8000_0026, _) => [0; 4],
        _ => values,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn x_nfr7_faults_on_the_way_to_a_handler_end_as_on_any_processor() {
        const UNKNOWN: u8 = 6;
        const PROTECTION: u8 = 13;
        // Without any gate: each is the reason of the next, and the last one stops it.
        assert_eq!(then(UNKNOWN, PROTECTION), Then::Goes);
        assert_eq!(then(PROTECTION, PROTECTION), Then::Doubles);
        assert_eq!(then(DOUBLE_FAULT, PROTECTION), Then::Stops);
        // A page may be missing on the way to another handler, but not to that of missing pages.
        assert_eq!(then(PROTECTION, PAGE_FAULT), Then::Goes);
        assert_eq!(then(PAGE_FAULT, PAGE_FAULT), Then::Doubles);
        assert_eq!(then(PAGE_FAULT, PROTECTION), Then::Doubles);
        assert_eq!(then(DOUBLE_FAULT, PAGE_FAULT), Then::Stops);
        assert_eq!(then(PAGE_FAULT, UNKNOWN), Then::Goes);
    }

    #[test]
    fn x_nfr7_a_fault_that_comes_again_is_not_one_on_the_way() {
        let table = |base, limit| Table { base, limit };
        let way = Way {
            vector: 14,
            gate: 0x1000 + 14 * 16,
            segments: table(0x3000, 87),
            task: table(0x4000, 103),
            stack: 0x9008,
        };
        let fault = |vector, code, address| Fault {
            vector,
            code,
            address,
            at: 0x100,
        };
        let is = |vector, code, address| is_on_way(&fault(vector, code, address), &way);
        // No gate for number 6, and a segment that the instruction itself named.
        assert!(is(13, 6 << 3 | 3, 0));
        // As AMD says it, and an interrupt of the code's own whose gate is not there.
        assert!(is(13, 14 << 3 | 2, 0) && !is(13, 6 << 3 | 2, 0));
        assert!(!is(13, 0x18, 0) && !is(13, 0, 0) && !is(6, 0, 0) && !is(0, 0, 0));
        for address in [0x10E0, 0x10EF, 0x3010, 0x4004, 0x8FD0, 0x8FFF] {
            assert!(is(14, 2, address), "{address:#x}");
        }
        for address in [0x10, 0x10D0, 0x10F0, 0x3058, 0x9000, 0x8FC8] {
            assert!(!is(14, 2, address), "{address:#x}");
        }
    }

    #[test]
    fn x_fr24_the_one_processor_is_the_hosts_and_says_nothing_of_a_hypervisor() {
        let all = [u32::MAX; 4];
        let [eax, ebx, ecx, edx] = described(1, 0, [7, 0x1234_5678, 1 << 31 | 1 << 5, 9], 0);
        assert_eq!((eax, edx), (7, 9));
        assert_eq!(ebx, 0x0001_5678);
        assert_eq!(ecx, 1 << 5);
        // Its timer never stops, also where a hypervisor does not say so.
        assert_eq!(described(6, 0, [1, 2, 3, 4], 0), [5, 2, 3, 4]);
        // A processor alone in its core, which is alone in its package.
        assert_eq!(described(0xB, 0, all, 0)[1], 1);
        assert_eq!(described(0xB, 1, all, 0)[2] >> 8, 2);
        assert_eq!(described(0xB, 2, all, 0), [0, 0, 2, 0]);
        // What it can do is the host's, and what is turned on is the code's.
        assert_eq!(described(7, 1, all, 0), all);
        let keys = 1 << 4;
        assert_eq!(described(7, 0, all, 0)[2], !keys);
        assert_eq!(described(7, 0, all, 1 << 22)[2], u32::MAX);
        let extended = 1 << 27;
        assert_eq!(described(1, 0, all, 0)[2] & extended, 0);
        assert_eq!(described(1, 0, [0; 4], 1 << 18)[2] & extended, extended);
    }
}
