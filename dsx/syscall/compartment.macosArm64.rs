//! A compartment's partition on macOS on Apple silicon: Hypervisor.framework.
//!
//! The framework gives a process one virtual machine, whose memory is the process's own: what
//! [`Vm::map`] attaches is the host process's memory at an address of the compartment, with no
//! copy and nothing reserved beside it. A virtual processor answers only the host thread that
//! made it, except to be taken out of its run ([`Hypervisor::BOUND`]). The framework needs the
//! `com.apple.security.hypervisor` entitlement in the program's signature.
//!
//! Everything a processor raises at EL0 goes to the compartment's own vectors at EL1, so the
//! framework sees only what those vectors leave it for (`hvc`), aborts of the second stage of
//! translation (where nothing is attached yet), and what it takes itself.

use crate::aarch64::{self, Arm64, Left, Reg};
use crate::defences_arm64::{Defences, History};
use crate::door;
use crate::packed::{bytes_of, bytes_of_mut, Packed};
use crate::partition::{self, Error, Ran};
use crate::SyscallTrap;
use std::ffi::{c_char, c_void, CStr};
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicPtr, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

type Vcpu = u64;

/// What the framework says of a processor's last run: `hv_vcpu_exit_t`.
#[repr(C)]
struct ExitInfo {
    reason: u32,
    syndrome: u64,
    virtual_address: u64,
    physical_address: u64,
}

const HV_SUCCESS: i32 = 0;
const HV_BAD_ARGUMENT: i32 = 0xFAE9_4003_u32 as i32;
const HV_UNSUPPORTED: i32 = 0xFAE9_400F_u32 as i32;

const EXIT_CANCELED: u32 = 0;
const EXIT_EXCEPTION: u32 = 1;
const EXIT_VTIMER_ACTIVATED: u32 = 2;

const MEMORY_READ: u64 = 1 << 0;
const MEMORY_WRITE: u64 = 1 << 1;
const MEMORY_EXEC: u64 = 1 << 2;

/// The framework's numbers of the registers it moves with `hv_vcpu_get_reg`.
const REG_PC: u32 = 31;
const REG_FPCR: u32 = 32;
const REG_FPSR: u32 = 33;
const REG_CPSR: u32 = 34;

/// The system registers, by their encoding: op0, op1, CRn, CRm and op2 from the top bit down.
const SCTLR_EL1: u16 = 0xC080;
const CPACR_EL1: u16 = 0xC082;
const TTBR0_EL1: u16 = 0xC100;
const TTBR1_EL1: u16 = 0xC101;
const TCR_EL1: u16 = 0xC102;
const APIAKEYLO_EL1: u16 = 0xC108;
const SPSR_EL1: u16 = 0xC200;
const ELR_EL1: u16 = 0xC201;
const SP_EL0: u16 = 0xC208;
const SP_EL1: u16 = 0xE208;
const TPIDR_EL1: u16 = 0xC684;
const ESR_EL1: u16 = 0xC290;
const FAR_EL1: u16 = 0xC300;
const MAIR_EL1: u16 = 0xC510;
const VBAR_EL1: u16 = 0xC600;
const CNTKCTL_EL1: u16 = 0xC708;
const TPIDR_EL0: u16 = 0xDE82;
const TPIDRRO_EL0: u16 = 0xDE83;
const MDSCR_EL1: u16 = 0x8012;
const MIDR_EL1: u16 = 0xC000;
const ID_AA64PFR0_EL1: u16 = 0xC020;
const ID_AA64PFR1_EL1: u16 = 0xC021;
const ID_AA64DFR0_EL1: u16 = 0xC028;
const ID_AA64DFR1_EL1: u16 = 0xC029;
const ID_AA64ISAR0_EL1: u16 = 0xC030;
const ID_AA64ISAR1_EL1: u16 = 0xC031;
const ID_AA64ISAR2_EL1: u16 = 0xC032;
const ID_AA64MMFR0_EL1: u16 = 0xC038;
const ID_AA64MMFR1_EL1: u16 = 0xC039;
const ID_AA64MMFR2_EL1: u16 = 0xC03A;

/// A breakpoint's or a watchpoint's register by its number.
const fn debug(first: u16, number: u8) -> u16 {
    first | ((number as u16) << 3)
}
const DBGBVR: u16 = 0x8004;
const DBGBCR: u16 = 0x8005;
const DBGWVR: u16 = 0x8006;
const DBGWCR: u16 = 0x8007;

#[link(name = "Hypervisor", kind = "framework")]
extern "C" {
    fn hv_vm_create(config: *mut c_void) -> i32;
    fn hv_vm_destroy() -> i32;
    fn hv_vm_map(addr: *mut c_void, ipa: u64, size: usize, flags: u64) -> i32;
    fn hv_vm_unmap(ipa: u64, size: usize) -> i32;
    fn hv_vm_config_create() -> *mut c_void;
    fn hv_vm_config_get_max_ipa_size(size: *mut u32) -> i32;
    fn hv_vm_config_set_ipa_size(config: *mut c_void, size: u32) -> i32;
    fn hv_vm_get_max_vcpu_count(count: *mut u32) -> i32;
    fn hv_vcpu_create(vcpu: *mut Vcpu, exit: *mut *const ExitInfo, config: *mut c_void) -> i32;
    fn hv_vcpu_destroy(vcpu: Vcpu) -> i32;
    fn hv_vcpu_run(vcpu: Vcpu) -> i32;
    fn hv_vcpus_exit(vcpus: *const Vcpu, count: u32) -> i32;
    fn hv_vcpu_get_reg(vcpu: Vcpu, reg: u32, value: *mut u64) -> i32;
    fn hv_vcpu_set_reg(vcpu: Vcpu, reg: u32, value: u64) -> i32;
    fn hv_vcpu_get_sys_reg(vcpu: Vcpu, reg: u16, value: *mut u64) -> i32;
    fn hv_vcpu_set_sys_reg(vcpu: Vcpu, reg: u16, value: u64) -> i32;
    fn hv_vcpu_get_simd_fp_reg(vcpu: Vcpu, reg: u32, value: *mut Vector) -> i32;
    /// Takes the vcpu in x0, the register in w1 and its 16 bytes in v0, and returns in w0: Rust
    /// passes no vector to C by value, so [`set_simd_fp_reg`] calls it.
    fn hv_vcpu_set_simd_fp_reg();
    fn hv_vcpu_set_vtimer_mask(vcpu: Vcpu, masked: bool) -> i32;
    fn hv_vcpu_set_vtimer_offset(vcpu: Vcpu, offset: u64) -> i32;
    fn hv_vcpu_set_trap_debug_exceptions(vcpu: Vcpu, value: bool) -> i32;
}

extern "C" {
    fn os_release(object: *mut c_void);
}

/// `hv_vcpu_set_simd_fp_reg(vcpu, reg, value)`, with the value in v0 as the C calling
/// convention passes a vector of 16 bytes.
///
/// # Safety
/// As the framework's function: the processor is the calling thread's.
unsafe fn set_simd_fp_reg(vcpu: Vcpu, reg: u32, value: Vector) -> i32 {
    let value = u128::from_le_bytes(value.0);
    let code: u64;
    // SAFETY: a call by the C convention, whose registers the clobbers name.
    unsafe {
        std::arch::asm!(
            "fmov d0, {low}",
            "fmov v0.d[1], {high}",
            "bl {set}",
            set = sym hv_vcpu_set_simd_fp_reg,
            low = in(reg) value as u64,
            high = in(reg) (value >> 64) as u64,
            inlateout("x0") vcpu => code,
            in("x1") u64::from(reg),
            clobber_abi("C"),
        );
    }
    code as i32
}

fn check(call: &'static str, code: i32) -> Result<(), Error> {
    match code {
        HV_SUCCESS => Ok(()),
        code => Err(Error { call, code }),
    }
}

/// No processor at an index.
const NONE: u64 = u64::MAX;

/// A compartment's virtual machine, and its processors by index.
pub struct Vm {
    /// Each processor's number for the framework, or [`NONE`].
    processors: Box<[AtomicU64]>,
    /// What the framework says of each processor's last run.
    exits: Box<[AtomicPtr<ExitInfo>]>,
}

/// What every processor of this computer has, the same for each compartment: as the framework
/// gives it to the code in a compartment.
struct Shape {
    /// The registers of [`aarch64::IDENTITY`], in its order.
    identity: [u64; aarch64::IDENTITY.len()],
    /// The system registers that are each thread's own.
    own: Vec<u16>,
    /// How wide an address of a compartment is.
    bits: u32,
}

static SHAPE: OnceLock<Shape> = OnceLock::new();

/// What every processor of this computer has. The first time, before the process has a
/// machine, a machine is made to ask one of its processors, and goes after it.
fn shape() -> Result<&'static Shape, Error> {
    if let Some(shape) = SHAPE.get() {
        return Ok(shape);
    }
    static ASKING: Mutex<()> = Mutex::new(());
    let _asking = ASKING.lock().unwrap_or_else(|held| held.into_inner());
    if let Some(shape) = SHAPE.get() {
        return Ok(shape);
    }
    create(None)?;
    let found = Shape::find();
    // SAFETY: the machine made above, which nothing else uses.
    unsafe { hv_vm_destroy() };
    let found = found?;
    Ok(SHAPE.get_or_init(|| found))
}

impl Shape {
    /// Asks a processor of the machine that exists, made for this and gone after it.
    fn find() -> Result<Shape, Error> {
        let mut bits = 0;
        // SAFETY: an out pointer to a local.
        check("hv_vm_config_get_max_ipa_size", unsafe {
            hv_vm_config_get_max_ipa_size(&mut bits)
        })?;
        let probe = Probe::new()?;
        let mut identity = [0; aarch64::IDENTITY.len()];
        for (value, register) in identity.iter_mut().zip(aarch64::IDENTITY) {
            *value = match register {
                // The framework does not move it, so the processor says it, at EL1.
                Reg::IdAa64Isar2 => probe.isar2()?,
                register => probe.sys(identity_register(register))?,
            };
        }
        let (breakpoints, watchpoints) = aarch64::debug_counts(identity[3]);
        let mut own = vec![
            SP_EL0,
            ELR_EL1,
            SPSR_EL1,
            ESR_EL1,
            FAR_EL1,
            TPIDR_EL0,
            TPIDRRO_EL0,
            SCTLR_EL1,
            MDSCR_EL1,
            // It may stand in the kernel's code.
            SP_EL1,
            TPIDR_EL1,
            TTBR0_EL1,
            TTBR1_EL1,
        ];
        // The keys are there when the framework lets the code authenticate pointers.
        if probe.sys(APIAKEYLO_EL1).is_ok() {
            own.extend(aarch64::KEYS.iter().map(|&key| key_register(key)));
        }
        for number in 0..breakpoints {
            own.extend([debug(DBGBVR, number), debug(DBGBCR, number)]);
        }
        for number in 0..watchpoints {
            own.extend([debug(DBGWVR, number), debug(DBGWCR, number)]);
        }
        Ok(Shape {
            identity,
            own,
            bits: bits.clamp(32, 42),
        })
    }
}

/// A processor that runs four instructions at EL1 with the MMU off, in a page at address 0 of
/// the virtual machine, before the compartment has anything there.
struct Probe {
    vcpu: Vcpu,
    exit: *const ExitInfo,
    page: crate::compartment::Pages,
}

impl Probe {
    fn new() -> Result<Self, Error> {
        let mut page = crate::compartment::Pages::new(Vm::GRAIN_BYTES);
        let code = [
            aarch64::mrs(ID_AA64ISAR2_EL1, 0),
            0xD400_0002, // hvc #0
        ];
        for (at, word) in code.iter().enumerate() {
            page.bytes_mut()[at * 4..at * 4 + 4].copy_from_slice(&word.to_le_bytes());
        }
        let len = page.len();
        let flags = MEMORY_READ | MEMORY_EXEC;
        // SAFETY: the page lives as long as the probe, which unmaps it.
        check("hv_vm_map", unsafe {
            hv_vm_map(page.bytes_mut().as_mut_ptr().cast(), 0, len, flags)
        })?;
        let mut vcpu = 0;
        let mut exit = null();
        // SAFETY: out pointers to locals; the processor goes with the probe, on this thread.
        let made = check("hv_vcpu_create", unsafe {
            hv_vcpu_create(&mut vcpu, &mut exit, null_mut())
        });
        if let Err(error) = made {
            // SAFETY: mapped above.
            unsafe { hv_vm_unmap(0, len) };
            return Err(error);
        }
        Ok(Probe { vcpu, exit, page })
    }

    fn sys(&self, register: u16) -> Result<u64, Error> {
        let mut value = 0;
        // SAFETY: the processor is this thread's.
        check("hv_vcpu_get_sys_reg", unsafe {
            hv_vcpu_get_sys_reg(self.vcpu, register, &mut value)
        })?;
        Ok(value)
    }

    /// ID_AA64ISAR2_EL1, as the processor reads it at EL1. Where the framework has it answered
    /// by its caller, the caller here answers zero, as a compartment's processor does.
    fn isar2(&self) -> Result<u64, Error> {
        // SAFETY: the processor is this thread's.
        unsafe {
            check("hv_vcpu_set_reg", hv_vcpu_set_reg(self.vcpu, REG_PC, 0))?;
            let state = aarch64::EL1_MASKED;
            check(
                "hv_vcpu_set_reg",
                hv_vcpu_set_reg(self.vcpu, REG_CPSR, state),
            )?;
            check("hv_vcpu_run", hv_vcpu_run(self.vcpu))?;
            let exit = &*self.exit;
            let class = aarch64::class(exit.syndrome);
            if exit.reason == EXIT_EXCEPTION && class == aarch64::EC_HVC {
                let mut value = 0;
                check("hv_vcpu_get_reg", hv_vcpu_get_reg(self.vcpu, 0, &mut value))?;
                return Ok(value);
            }
            if exit.reason == EXIT_EXCEPTION && class == aarch64::EC_SYSREG {
                return Ok(0);
            }
            Err(Error {
                call: "reading what the processor has",
                code: exit.reason as i32,
            })
        }
    }
}

impl Drop for Probe {
    fn drop(&mut self) {
        // SAFETY: made on this thread, and the page mapped at 0.
        unsafe {
            hv_vcpu_destroy(self.vcpu);
            hv_vm_unmap(0, self.page.len());
        }
    }
}

fn identity_register(register: Reg) -> u16 {
    match register {
        Reg::Midr => MIDR_EL1,
        Reg::IdAa64Pfr0 => ID_AA64PFR0_EL1,
        Reg::IdAa64Pfr1 => ID_AA64PFR1_EL1,
        Reg::IdAa64Dfr0 => ID_AA64DFR0_EL1,
        Reg::IdAa64Dfr1 => ID_AA64DFR1_EL1,
        Reg::IdAa64Isar0 => ID_AA64ISAR0_EL1,
        Reg::IdAa64Isar1 => ID_AA64ISAR1_EL1,
        Reg::IdAa64Isar2 => ID_AA64ISAR2_EL1,
        Reg::IdAa64Mmfr0 => ID_AA64MMFR0_EL1,
        Reg::IdAa64Mmfr1 => ID_AA64MMFR1_EL1,
        Reg::IdAa64Mmfr2 => ID_AA64MMFR2_EL1,
        _ => unreachable!("not a register of the processor's identity"),
    }
}

/// A key of pointer authentication, low then high, in the order of [`aarch64::KEYS`].
fn key_register(register: Reg) -> u16 {
    let index = aarch64::KEYS
        .iter()
        .position(|&key| key == register)
        .expect("a key") as u16;
    // Each key's two halves are op2 0 and 1 of its CRm (A, B: CRm 1; DA, DB: CRm 2; GA: 3).
    let (crm, op2) = match index / 2 {
        0 => (1, 0),
        1 => (1, 2),
        2 => (2, 0),
        3 => (2, 2),
        _ => (3, 0),
    };
    APIAKEYLO_EL1 - (1 << 3) + (crm << 3) + op2 + index % 2
}

/// Where the framework keeps a register.
enum Place {
    General(u32),
    System(u16),
    /// The processor's identity, the same for each one.
    Identity(usize),
}

fn place(register: Reg) -> Place {
    use Reg::*;
    match register {
        Pc => Place::General(REG_PC),
        Pstate => Place::General(REG_CPSR),
        Fpcr => Place::General(REG_FPCR),
        Fpsr => Place::General(REG_FPSR),
        Sp => Place::System(SP_EL0),
        TpidrEl0 => Place::System(TPIDR_EL0),
        TpidrroEl0 => Place::System(TPIDRRO_EL0),
        SpEl1 => Place::System(SP_EL1),
        TpidrEl1 => Place::System(TPIDR_EL1),
        Ttbr0 => Place::System(TTBR0_EL1),
        Ttbr1 => Place::System(TTBR1_EL1),
        ElrEl1 => Place::System(ELR_EL1),
        SpsrEl1 => Place::System(SPSR_EL1),
        EsrEl1 => Place::System(ESR_EL1),
        FarEl1 => Place::System(FAR_EL1),
        SctlrEl1 => Place::System(SCTLR_EL1),
        MdscrEl1 => Place::System(MDSCR_EL1),
        ApiaKeyLo | ApiaKeyHi | ApibKeyLo | ApibKeyHi | ApdaKeyLo | ApdaKeyHi | ApdbKeyLo
        | ApdbKeyHi | ApgaKeyLo | ApgaKeyHi => Place::System(key_register(register)),
        Bvr(number) => Place::System(debug(DBGBVR, number)),
        Bcr(number) => Place::System(debug(DBGBCR, number)),
        Wvr(number) => Place::System(debug(DBGWVR, number)),
        Wcr(number) => Place::System(debug(DBGWCR, number)),
        Midr | IdAa64Pfr0 | IdAa64Pfr1 | IdAa64Dfr0 | IdAa64Dfr1 | IdAa64Isar0 | IdAa64Isar1
        | IdAa64Isar2 | IdAa64Mmfr0 | IdAa64Mmfr1 | IdAa64Mmfr2 => Place::Identity(
            aarch64::IDENTITY
                .iter()
                .position(|&one| one == register)
                .expect("an identity register"),
        ),
        general => Place::General(
            aarch64::GENERAL
                .iter()
                .position(|&one| one == general)
                .expect("a general register") as u32,
        ),
    }
}

/// A vector register's 16 bytes, aligned as the framework moves them.
#[repr(C, align(16))]
#[derive(Clone, Copy, Default)]
struct Vector([u8; 16]);

/// A thread's registers while another thread has its processor: X0 to X30, PC, CPSR, FPCR and FPSR,
/// the vector registers, and those of [`Shape::own`], in its order.
pub struct Registers(Packed);

impl Registers {
    fn parts(&self) -> ([u64; 35], [Vector; 32], Vec<u64>) {
        let (mut general, mut vectors) = ([0u64; 35], [Vector::default(); 32]);
        let first = size_of_val(&general) + size_of_val(&vectors);
        let mut own = vec![0u64; (self.0.len() - first) / size_of::<u64>()];
        // SAFETY: words, and vectors of 16 bytes each, for which any bytes are a value.
        self.0.put_into(unsafe {
            &mut [
                bytes_of_mut(&mut general),
                bytes_of_mut(&mut vectors),
                bytes_of_mut(&mut own),
            ]
        });
        (general, vectors, own)
    }
}

/// The general registers a thread keeps, by the framework's numbers.
const KEPT: [u32; 35] = {
    let mut kept = [0; 35];
    let mut at = 0;
    while at < 31 {
        kept[at] = at as u32;
        at += 1;
    }
    kept[31] = REG_PC;
    kept[32] = REG_CPSR;
    kept[33] = REG_FPCR;
    kept[34] = REG_FPSR;
    kept
};

impl Vm {
    /// The size of the host's pages, as a `usize`.
    const GRAIN_BYTES: usize = 0x4000;

    /// The length of a thread's SVE registers, which it has none of: the framework gives a
    /// compartment's code no SVE, and SME's streaming mode stays off (CPACR_EL1.SMEN), so a thread
    /// has its vector registers alone.
    pub fn sve_length() -> Result<Option<u16>, Error> {
        Ok(None)
    }

    /// Where the room for the process's memory ends: what the framework lets a virtual machine
    /// address on this computer, and no more than 4 TiB.
    pub fn end() -> Result<u64, Error> {
        Ok(1 << shape()?.bits)
    }

    fn vcpu(&self, index: u32) -> Vcpu {
        self.processors[index as usize].load(Ordering::SeqCst)
    }

    fn get_general(&self, index: u32, register: u32) -> Result<u64, Error> {
        let mut value = 0;
        // SAFETY: the processor is the calling thread's, as every caller here is its holder.
        check("hv_vcpu_get_reg", unsafe {
            hv_vcpu_get_reg(self.vcpu(index), register, &mut value)
        })?;
        Ok(value)
    }

    fn set_general(&self, index: u32, register: u32, value: u64) -> Result<(), Error> {
        // SAFETY: as above.
        check("hv_vcpu_set_reg", unsafe {
            hv_vcpu_set_reg(self.vcpu(index), register, value)
        })
    }

    fn get_system(&self, index: u32, register: u16) -> Result<u64, Error> {
        let mut value = 0;
        // SAFETY: as above.
        check("hv_vcpu_get_sys_reg", unsafe {
            hv_vcpu_get_sys_reg(self.vcpu(index), register, &mut value)
        })?;
        Ok(value)
    }

    fn set_system(&self, index: u32, register: u16, value: u64) -> Result<(), Error> {
        // SAFETY: as above.
        check("hv_vcpu_set_sys_reg", unsafe {
            hv_vcpu_set_sys_reg(self.vcpu(index), register, value)
        })
    }

    fn get_vector(&self, index: u32, number: u32) -> Result<Vector, Error> {
        let mut value = Vector::default();
        // SAFETY: as above; the vector is 16 bytes, aligned as the framework's.
        check("hv_vcpu_get_simd_fp_reg", unsafe {
            hv_vcpu_get_simd_fp_reg(self.vcpu(index), number, &mut value)
        })?;
        Ok(value)
    }

    fn set_vector(&self, index: u32, number: u32, value: Vector) -> Result<(), Error> {
        // SAFETY: as above.
        check("hv_vcpu_set_simd_fp_reg", unsafe {
            set_simd_fp_reg(self.vcpu(index), number, value)
        })
    }

    /// The registers a processor has for the compartment, whatever thread runs on it: its
    /// tables, its vectors, its access to the vector registers and the counter.
    fn ready(&self, index: u32, shape: &Shape) -> Result<(), Error> {
        let vcpu = self.vcpu(index);
        let system = [
            (TCR_EL1, aarch64::tcr(shape.bits)),
            (MAIR_EL1, aarch64::MAIR),
            (TTBR0_EL1, aarch64::TOP_TABLE),
            (TTBR1_EL1, aarch64::EL1_TOP_TABLE),
            (VBAR_EL1, aarch64::VECTORS),
            (CPACR_EL1, aarch64::CPACR),
            (CNTKCTL_EL1, aarch64::CNTKCTL),
            (SCTLR_EL1, aarch64::sctlr(defences().keeps_off)),
        ];
        for (register, value) in system {
            self.set_system(index, register, value)?;
        }
        // SAFETY: the processor was made on this thread.
        unsafe {
            // The code reads the host's own counter, as the host's programs do.
            check(
                "hv_vcpu_set_vtimer_offset",
                hv_vcpu_set_vtimer_offset(vcpu, 0),
            )?;
            // Breakpoints, watchpoints and steps go to the compartment's vectors, so the guest's
            // kernel is told of them as of any exception.
            check(
                "hv_vcpu_set_trap_debug_exceptions",
                hv_vcpu_set_trap_debug_exceptions(vcpu, false),
            )?;
        }
        Ok(())
    }

    /// Runs the instructions at `at` at EL1 until their `hvc #done`, with the thread's place in
    /// its code kept. `Some` with the address of the compartment where they found no memory.
    fn call(&self, index: u32, at: u64, done: u16) -> Result<Option<u64>, Error> {
        let pc = self.get_general(index, REG_PC)?;
        let state = self.get_general(index, REG_CPSR)?;
        self.set_general(index, REG_PC, at)?;
        self.set_general(index, REG_CPSR, aarch64::EL1_MASKED)?;
        let found = loop {
            match self.run_once(index)? {
                // A stop is kept by its mark, and asked again where the thread's code runs.
                Run::Canceled | Run::Again => continue,
                Run::Hvc(imm) if imm == done => break Ok(None),
                Run::Abort { ipa, .. } => break Ok(Some(ipa)),
                Run::Hvc(_) | Run::Trapped(_) | Run::Broken(_) => {
                    break Err(Error {
                        call: "running the compartment's own instructions",
                        code: 0,
                    });
                }
            }
        };
        self.set_general(index, REG_PC, pc)?;
        self.set_general(index, REG_CPSR, state)?;
        found
    }

    /// Runs processor `index` once, and answers what the framework leaves to its caller and the
    /// code needs no kernel for.
    fn run_once(&self, index: u32) -> Result<Run, Error> {
        let vcpu = self.vcpu(index);
        // SAFETY: the processor is this thread's, and its exit information lives as long.
        let exit = unsafe {
            check("hv_vcpu_run", hv_vcpu_run(vcpu))?;
            &*self.exits[index as usize].load(Ordering::SeqCst)
        };
        let syndrome = exit.syndrome;
        Ok(match exit.reason {
            EXIT_CANCELED => Run::Canceled,
            // The compartment never asks for the timer's interrupt; one that comes stays held.
            EXIT_VTIMER_ACTIVATED => {
                // SAFETY: as above.
                check("hv_vcpu_set_vtimer_mask", unsafe {
                    hv_vcpu_set_vtimer_mask(vcpu, true)
                })?;
                Run::Again
            }
            EXIT_EXCEPTION => match aarch64::class(syndrome) {
                aarch64::EC_HVC => Run::Hvc((syndrome & 0xFFFF) as u16),
                aarch64::EC_DATA_ABORT | aarch64::EC_INSTRUCTION_ABORT => Run::Abort {
                    ipa: exit.physical_address,
                    address: exit.virtual_address,
                    syndrome,
                },
                // `wfi` or `wfe`: the code waits for an event no device sends here, so it goes
                // on, as a processor that was woken does.
                aarch64::EC_WFX => {
                    let pc = self.get_general(index, REG_PC)?;
                    self.set_general(index, REG_PC, pc + 4)?;
                    Run::Again
                }
                // A system register the framework has its caller answer. At EL1 it is one of
                // the compartment's own instructions, which reads zero and writes nothing.
                aarch64::EC_SYSREG if self.get_general(index, REG_CPSR)? & 0xF != 0 => {
                    let rt = ((syndrome >> 5) & 0x1F) as u32;
                    if syndrome & 1 != 0 && rt != 31 {
                        self.set_general(index, rt, 0)?;
                    }
                    let pc = self.get_general(index, REG_PC)?;
                    self.set_general(index, REG_PC, pc + 4)?;
                    Run::Again
                }
                _ => Run::Trapped(syndrome),
            },
            reason => Run::Broken(reason as i32),
        })
    }
}

/// What one run of a processor came to, before the compartment's rules.
enum Run {
    Again,
    Canceled,
    Hvc(u16),
    Abort {
        ipa: u64,
        address: u64,
        syndrome: u64,
    },
    Trapped(u64),
    Broken(i32),
}

impl Drop for Vm {
    fn drop(&mut self) {
        // The processors went with their host threads; the machine goes with the last of them.
        // SAFETY: nothing of the machine is used after this.
        unsafe { hv_vm_destroy() };
    }
}

// SAFETY: the framework's machine is the process's, and each processor is used only from the
// host thread that made it, which the partition sees to ([`partition::Hypervisor::BOUND`]).
unsafe impl partition::Hypervisor for Vm {
    type Saved = Registers;
    type Reg = Reg;
    type Value = u64;
    type Left = Left;
    type Format = Arm64;
    type Affinity = *const ();

    const BOUND: bool = true;
    const FORGETS_FIRST: bool = true;
    /// The guest's kernel has all of them forget its own mappings at once (`tlbi`).
    const FORGETS_FOR_ANOTHER: bool = false;
    const GRAIN: u64 = Vm::GRAIN_BYTES as u64;

    fn available() -> bool {
        supported() && entitled()
    }

    fn most() -> u32 {
        let mut most = 0;
        // SAFETY: an out pointer to a local.
        match unsafe { hv_vm_get_max_vcpu_count(&mut most) } {
            HV_SUCCESS => most,
            // The framework answers this always; one that does not gives a machine one.
            _ => 1,
        }
    }

    fn new(_trap: SyscallTrap) -> Result<Self, Error> {
        // The machine's addresses are set before it is made.
        create(Some(shape()?.bits))?;
        let most = Self::most() as usize;
        Ok(Vm {
            processors: (0..most).map(|_| AtomicU64::new(NONE)).collect(),
            exits: (0..most).map(|_| AtomicPtr::new(null_mut())).collect(),
        })
    }

    unsafe fn map(&self, at: u64, memory: *mut u8, len: u64, write: bool) -> Result<(), Error> {
        let mut flags = MEMORY_READ | MEMORY_EXEC;
        if write {
            flags |= MEMORY_WRITE;
        }
        // SAFETY: the caller keeps the memory valid until it is unmapped.
        check("hv_vm_map", unsafe {
            hv_vm_map(memory.cast(), at, len as usize, flags)
        })
    }

    fn unmap(&self, at: u64, len: u64) -> Result<(), Error> {
        // SAFETY: a range that map attached.
        check("hv_vm_unmap", unsafe { hv_vm_unmap(at, len as usize) })
    }

    fn make(&self, index: u32) -> Result<(), Error> {
        let shape = shape()?;
        let mut vcpu = 0;
        let mut exit = null();
        // SAFETY: out pointers to locals.
        check("hv_vcpu_create", unsafe {
            hv_vcpu_create(&mut vcpu, &mut exit, null_mut())
        })?;
        self.exits[index as usize].store(exit.cast_mut(), Ordering::SeqCst);
        self.processors[index as usize].store(vcpu, Ordering::SeqCst);
        self.ready(index, shape).inspect_err(|_| {
            // The processor that could not be made ready goes; its own error is the one told.
            let _ = partition::Hypervisor::unmake(self, index);
        })
    }

    fn unmake(&self, index: u32) -> Result<(), Error> {
        let vcpu = self.processors[index as usize].swap(NONE, Ordering::SeqCst);
        if vcpu == NONE {
            return Ok(());
        }
        // SAFETY: made on this thread, as the partition sees to.
        check("hv_vcpu_destroy", unsafe { hv_vcpu_destroy(vcpu) })
    }

    fn cancel(&self, index: u32) -> Result<(), Error> {
        let vcpu = self.processors[index as usize].load(Ordering::SeqCst);
        if vcpu == NONE {
            return Ok(());
        }
        // SAFETY: any thread may take processors out of their run. One that went since is not
        // there to take out; its number given to another one costs that one a run that goes on.
        match unsafe { hv_vcpus_exit(&vcpu, 1) } {
            HV_SUCCESS | HV_BAD_ARGUMENT => Ok(()),
            code => check("hv_vcpus_exit", code),
        }
    }

    fn save(&self, index: u32) -> Result<Registers, Error> {
        let shape = shape()?;
        let mut general = [0; 35];
        for (value, register) in general.iter_mut().zip(KEPT) {
            *value = self.get_general(index, register)?;
        }
        let mut vectors = [Vector::default(); 32];
        for (number, vector) in (0..).zip(&mut vectors) {
            *vector = self.get_vector(index, number)?;
        }
        let own = (shape.own.iter())
            .map(|&register| self.get_system(index, register))
            .collect::<Result<Vec<u64>, _>>()?;
        // SAFETY: words, and vectors of 16 bytes each.
        Ok(Registers(Packed::of(unsafe {
            &[bytes_of(&general), bytes_of(&vectors), bytes_of(&own)]
        })))
    }

    fn put(&self, index: u32, saved: &Registers) -> Result<(), Error> {
        let shape = shape()?;
        let (general, vectors, own) = saved.parts();
        for (value, register) in general.into_iter().zip(KEPT) {
            self.set_general(index, register, value)?;
        }
        for (number, vector) in (0..).zip(vectors) {
            self.set_vector(index, number, vector)?;
        }
        for (value, &register) in own.into_iter().zip(&shape.own) {
            self.set_system(index, register, value)?;
        }
        Ok(())
    }

    fn kept(saved: &Registers) -> usize {
        saved.0.bytes()
    }

    fn run(&self, index: u32) -> Result<Ran<Left>, Error> {
        Ok(match self.run_once(index)? {
            Run::Again => Ran::Again,
            Run::Canceled => Ran::Canceled {
                stopped: partition::Hypervisor::stopped(self, index)?,
            },
            Run::Hvc(entry) if u64::from(entry) < aarch64::ENTRIES => Ran::Left(Left::Vector {
                entry: entry as u8,
                syndrome: self.get_system(index, ESR_EL1)?,
                address: self.get_system(index, FAR_EL1)?,
            }),
            Run::Hvc(number) if door::is_call(number) => Ran::Left(Left::Called { number }),
            Run::Hvc(imm) => Ran::Left(Left::Broken {
                reason: i32::from(imm),
            }),
            Run::Abort {
                ipa,
                address,
                syndrome,
            } => Ran::Memory {
                at: ipa,
                unless: Left::Memory {
                    at: ipa,
                    address,
                    syndrome,
                },
            },
            Run::Trapped(syndrome) => Ran::Left(Left::Trapped { syndrome }),
            Run::Broken(reason) => Ran::Left(Left::Broken { reason }),
        })
    }

    /// The two kinds of tables have numbers of their own, and to change between them forgets nothing.
    fn forgets_with_tables(&self, _index: u32) -> bool {
        false
    }

    /// The broadcast `tlbi` of the fixed pages has every processor of the machine forget.
    fn forget(&self, index: u32) -> Result<Option<u64>, Error> {
        self.call(index, aarch64::FORGET, aarch64::FORGOTTEN)
    }

    fn stopped(&self, index: u32) -> Result<Left, Error> {
        let at = self.get_general(index, REG_PC)?;
        Ok(Left::Stopped { at })
    }

    /// An ARM64 processor never keeps a translation that faulted, so one that is there now is
    /// found again at the next touch.
    fn outdated(_left: &Left) -> bool {
        false
    }

    fn get(&self, index: u32, registers: &[Reg]) -> Result<Vec<u64>, Error> {
        let shape = shape()?;
        registers
            .iter()
            .map(|&register| match place(register) {
                Place::General(number) => self.get_general(index, number),
                Place::System(number) => self.get_system(index, number),
                Place::Identity(at) => Ok(shape.identity[at]),
            })
            .collect()
    }

    fn set(&self, index: u32, registers: &[(Reg, u64)]) -> Result<(), Error> {
        for &(register, value) in registers {
            match place(register) {
                Place::General(number) => self.set_general(index, number, value)?,
                Place::System(number) => self.set_system(index, number, value)?,
                Place::Identity(_) => {
                    return Err(Error {
                        call: "changing what the processor says of itself",
                        code: HV_UNSUPPORTED,
                    })
                }
            }
        }
        Ok(())
    }

    fn area(&self, index: u32) -> Result<Vec<u8>, Error> {
        let mut vectors = aarch64::Vectors::zero(None);
        for (number, register) in (0..).zip(&mut vectors.v) {
            *register = self.get_vector(index, number)?.0;
        }
        vectors.fpsr = self.get_general(index, REG_FPSR)? as u32;
        vectors.fpcr = self.get_general(index, REG_FPCR)? as u32;
        Ok(vectors.records())
    }

    fn set_area(&self, index: u32, area: &[u8]) -> Result<(), Error> {
        let vectors = aarch64::Vectors::from_records(area, None).ok_or(Error {
            call: "reading the vector registers of a signal's frame",
            code: HV_BAD_ARGUMENT,
        })?;
        for (number, &register) in (0..).zip(&vectors.v) {
            self.set_vector(index, number, Vector(register))?;
        }
        self.set_general(index, REG_FPSR, u64::from(vectors.fpsr))?;
        self.set_general(index, REG_FPCR, u64::from(vectors.fpcr))
    }
}

/// Makes the process's virtual machine, with addresses of `bits` bits, or the framework's own
/// width with `None`.
fn create(bits: Option<u32>) -> Result<(), Error> {
    // SAFETY: a configuration the framework made, released after use.
    unsafe {
        let config = match bits {
            Some(bits) => {
                let config = hv_vm_config_create();
                let set = hv_vm_config_set_ipa_size(config, bits);
                if set != HV_SUCCESS {
                    os_release(config);
                    return check("hv_vm_config_set_ipa_size", set);
                }
                config
            }
            None => null_mut(),
        };
        let made = hv_vm_create(config);
        if !config.is_null() {
            os_release(config);
        }
        check("hv_vm_create", made)
    }
}

/// Whether this computer's kernel gives programs the hypervisor: `kern.hv_support`.
fn supported() -> bool {
    says(c"kern.hv_support")
}

/// What Apple's processors need on the way into the kernel. All of them have PAN. The kernel's own list has
/// none of them among those whose branches are to be forgotten but by the instruction for it, where there is
/// one.
pub(super) fn defences() -> Defences {
    static NEEDED: OnceLock<Defences> = OnceLock::new();
    *NEEDED.get_or_init(|| Defences {
        history: match says(c"hw.optional.arm.FEAT_CLRBHB") {
            true => History::Clears,
            false => History::Apart,
        },
        keeps_off: true,
    })
}

/// Whether the number that the system has under `name` is 1.
fn says(name: &CStr) -> bool {
    let mut value: i32 = 0;
    let mut len = std::mem::size_of::<i32>();
    // SAFETY: an out pointer to a local of the length given.
    let found = unsafe {
        libc::sysctlbyname(
            name.as_ptr(),
            (&raw mut value).cast(),
            &mut len,
            null_mut(),
            0,
        )
    };
    found == 0 && value == 1
}

#[link(name = "Security", kind = "framework")]
extern "C" {
    fn SecTaskCreateFromSelf(allocator: *const c_void) -> *const c_void;
    fn SecTaskCopyValueForEntitlement(
        task: *const c_void,
        entitlement: *const c_void,
        error: *mut *const c_void,
    ) -> *const c_void;
}

#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    static kCFBooleanTrue: *const c_void;
    fn CFStringCreateWithCString(
        allocator: *const c_void,
        string: *const c_char,
        encoding: u32,
    ) -> *const c_void;
    fn CFRelease(object: *const c_void);
}

/// Whether this program's signature lets it use the hypervisor. Without it, the framework
/// refuses the machine.
fn entitled() -> bool {
    const UTF8: u32 = 0x0800_0100;
    // SAFETY: each object made here is released here.
    unsafe {
        let task = SecTaskCreateFromSelf(null());
        if task.is_null() {
            return false;
        }
        let name =
            CFStringCreateWithCString(null(), c"com.apple.security.hypervisor".as_ptr(), UTF8);
        let value = SecTaskCopyValueForEntitlement(task, name, null_mut());
        let entitled = !value.is_null() && value == kCFBooleanTrue;
        if !value.is_null() {
            CFRelease(value);
        }
        CFRelease(name);
        CFRelease(task);
        entitled
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::compartment::{Access, Compartment, Exit};

    /// `svc #0`, `b .`: a system call, then a loop.
    const SYSCALL_THEN_LOOP: [u32; 2] = [0xD400_0001, 0x1400_0000];

    fn code(words: &[u32]) -> crate::compartment::Pages {
        let mut pages = crate::compartment::Pages::new(Vm::GRAIN_BYTES);
        for (at, word) in words.iter().enumerate() {
            pages.bytes_mut()[at * 4..at * 4 + 4].copy_from_slice(&word.to_le_bytes());
        }
        pages
    }

    #[test]
    fn fr48_a_processor_keeps_its_registers_while_another_one_has_its_place() {
        if !Compartment::available() {
            eprintln!("skipped: the hypervisor is not available to this program");
            return;
        }
        let compartment = Compartment::new(SyscallTrap::Target).expect("a compartment");
        let mut text = code(&SYSCALL_THEN_LOOP);
        // SAFETY: the pages outlive the compartment's use of them.
        unsafe {
            let base = text.bytes_mut().as_mut_ptr();
            compartment.attach(0x40_0000, base, text.len(), Access::READ_EXECUTE)
        }
        .expect("attached");
        let mut thread = compartment.thread(0x40_0000, 0).expect("a thread");
        thread.set(&[(Reg::X19, 0x1234_5678)]).expect("set");
        let saved = thread.host().sit().map(|held| {
            let vm = &held.partition().hypervisor;
            partition::Hypervisor::save(vm, held.index)
        });
        let saved = saved.expect("sat").expect("saved");
        assert_eq!(saved.parts().0[19], 0x1234_5678);
        assert_eq!(thread.run().expect("ran"), Exit::Syscall);
    }
}
