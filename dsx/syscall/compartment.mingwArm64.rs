//! A compartment's partition on Windows on ARM64 processors: a partition of the Windows
//! Hypervisor Platform. What a partition and its processors are for, and when they come and go,
//! is the same on every host ([`crate::partition`]), and what an ARM64 processor needs to run a
//! process's code at EL0 is the same under every hypervisor ([`crate::aarch64`]); this file holds
//! the platform's calls.
//!
//! What [`Vm::map`] attaches is the host process's own memory, with no copy and nothing reserved
//! beside it. Any host thread may run any processor of the partition, as on x86-64, so a thread's
//! registers move between processors ([`partition::Hypervisor::BOUND`] is false).
//!
//! Everything the code raises at EL0 goes to the compartment's own vectors at EL1, whose `hvc`
//! leaves the partition: the platform is told to give its host each `hvc`
//! ([`whp::HYPERCALL_EXIT`]). The platform sees besides only the code's touches of addresses
//! where nothing is attached yet, and what it answers itself.

// The platform's constants keep the names its headers give them.
#![allow(non_upper_case_globals)]

#[path = "whp.mingwArm64.rs"]
mod whp;

use crate::aarch64::{self, Arm64, Left, Reg};
use crate::compartment::Compartment;
use crate::defences_arm64::{Defences, Processor};
use crate::door::{self, Doorway};
use crate::packed::{bytes_of, bytes_of_mut, Packed};
use crate::partition::{self, Error, Ran};
use crate::steps::Steps;
use crate::SyscallTrap;
use std::ffi::c_void;
use std::sync::{Mutex, OnceLock};
use whp::*;
use windows_sys::Win32::System::Hypervisor::{
    WHvCancelRunVirtualProcessor, WHvCreatePartition, WHvCreateVirtualProcessor,
    WHvDeletePartition, WHvGetCapability, WHvGetVirtualProcessorRegisters,
    WHvGetVirtualProcessorState, WHvMapGpaRange, WHvMapGpaRangeFlagExecute, WHvMapGpaRangeFlagRead,
    WHvMapGpaRangeFlagWrite, WHvResumePartitionTime, WHvRunVirtualProcessor,
    WHvSetPartitionProperty, WHvSetVirtualProcessorRegisters, WHvSetVirtualProcessorState,
    WHvSetupPartition, WHvUnmapGpaRange, WHV_PARTITION_HANDLE,
};
use windows_sys::Win32::System::Registry::{RegGetValueW, HKEY_LOCAL_MACHINE, RRF_RT_REG_QWORD};

fn check(call: &'static str, code: i32) -> Result<(), Error> {
    if code < 0 {
        Err(Error { call, code })
    } else {
        Ok(())
    }
}

/// What this computer's processors need on the way into the kernel, by the ID registers that Windows writes
/// for each of them, as `CP xxxx` with the register's encoding (dsx/kernel/ids.mingw.rs).
pub(super) fn defences() -> Defences {
    static NEEDED: OnceLock<Defences> = OnceLock::new();
    *NEEDED.get_or_init(|| {
        const MIDR: u32 = 0x4000;
        let read = |processor: usize, register: u32| {
            let wide = |text: String| text.encode_utf16().chain([0]).collect::<Vec<u16>>();
            let key = wide(format!(
                "HARDWARE\\DESCRIPTION\\System\\CentralProcessor\\{processor}"
            ));
            let name = wide(format!("CP {register:04X}"));
            let (mut value, mut len) = (0u64, size_of::<u64>() as u32);
            // SAFETY: the names end with a zero, and there is room for the bytes that `len` says.
            let code = unsafe {
                RegGetValueW(
                    HKEY_LOCAL_MACHINE,
                    key.as_ptr(),
                    name.as_ptr(),
                    RRF_RT_REG_QWORD,
                    std::ptr::null_mut(),
                    (&raw mut value).cast(),
                    &mut len,
                )
            };
            (code == 0).then_some(value)
        };
        let processors: Vec<_> = (0..)
            .map_while(|processor| {
                let or_none = |register| read(processor, register).unwrap_or(0);
                read(processor, MIDR).map(|midr| Processor {
                    midr,
                    pfr0: or_none(0x4020),
                    isar2: or_none(0x4032),
                    mmfr1: or_none(0x4039),
                })
            })
            .collect();
        match processors.is_empty() {
            // Nobody says what they are.
            true => Defences::of(&[Processor::default()]),
            false => Defences::of(&processors),
        }
    })
}

/// The most virtual processors a partition is given, as on x86-64. A partition's processor count
/// is fixed before it is set up, and each processor is made only when a thread needs one.
const MOST: u32 = 240;

/// `E_INVALIDARG`, for a value the platform's interface never takes.
const E_INVALIDARG: i32 = 0x8007_0057_u32 as i32;

/// The most bytes a processor's SVE state takes: vectors of 2048 bits, the longest the
/// architecture has, behind the state's head.
const SVE_STATE_MOST: usize = 0x4000;

/// CPACR_EL1.ZEN: SVE's instructions and registers do not trap at EL0 or EL1.
const CPACR_SVE: u64 = 3 << 16;
/// ZCR_EL1.LEN at its most: the processor gives the longest vectors it has.
const ZCR_LONGEST: u64 = 0xF;

/// A partition of the Windows Hypervisor Platform.
pub struct Vm {
    handle: WHV_PARTITION_HANDLE,
    /// What making it took, in a build that says where the time goes.
    steps: Steps,
}

// SAFETY: the handle is the platform's, which any thread may use.
unsafe impl Send for Vm {}
// SAFETY: as above; the platform orders the calls on one handle itself.
unsafe impl Sync for Vm {}

impl Drop for Vm {
    fn drop(&mut self) {
        // SAFETY: the handle is this partition's own and is not used again.
        unsafe {
            WHvDeletePartition(self.handle);
        }
    }
}

/// What every partition of this computer has, the same for each compartment: as the platform
/// gives it to the code in a compartment.
struct Shape {
    /// The registers of [`aarch64::IDENTITY`], in its order.
    identity: [u64; aarch64::IDENTITY.len()],
    /// The registers a thread keeps while another thread has its processor, in this order:
    /// the general ones ([`GENERAL_KEPT`]), the system registers that are each thread's own, and
    /// Q0 to Q31.
    kept: Vec<Name>,
    /// How wide an address of a compartment is.
    bits: u32,
    /// The SVE registers, where the code has them.
    sve: Option<SveShape>,
}

/// Where a processor's SVE state holds what.
#[derive(Clone, Copy)]
struct SveShape {
    /// The length of a Z register in bytes.
    length: u16,
    /// How long the state is, and where in it the registers start.
    state_len: usize,
    offset: usize,
}

/// X0 to X30, PC, PSTATE, FPCR and FPSR.
const GENERAL_KEPT: usize = 35;

static SHAPE: OnceLock<Shape> = OnceLock::new();

/// What every partition of this computer has. A guest process is told it
/// ([`Compartment::know`]); a process that was not makes a partition to ask, the first time, which
/// goes after it.
fn shape() -> Result<&'static Shape, Error> {
    if let Some(shape) = SHAPE.get() {
        return Ok(shape);
    }
    static ASKING: Mutex<()> = Mutex::new(());
    let _asking = ASKING.lock().unwrap_or_else(|held| held.into_inner());
    if let Some(shape) = SHAPE.get() {
        return Ok(shape);
    }
    let found = Shape::find()?;
    Ok(SHAPE.get_or_init(|| found))
}

impl Shape {
    fn find() -> Result<Shape, Error> {
        let vm = Vm::create()?;
        let mut identity = [0; aarch64::IDENTITY.len()];
        let names: Vec<Name> = (aarch64::IDENTITY.iter())
            .map(|&register| identity_register(register))
            .collect();
        for (value, got) in identity.iter_mut().zip(vm.get_names(WHV_ANY_VP, &names)?) {
            *value = got.0[0];
        }
        let mut bits = 0u32;
        let mut written = 0u32;
        // SAFETY: the buffer is the four bytes the capability takes.
        check("WHvGetCapability", unsafe {
            WHvGetCapability(
                WHvCapabilityCodePhysicalAddressWidth,
                (&raw mut bits).cast(),
                size_of::<u32>() as u32,
                &mut written,
            )
        })?;
        // ID_AA64PFR0_EL1.SVE: the partition gives its code SVE.
        let sve = match (identity[1] >> 32) & 0xF {
            0 => None,
            _ => vm.sve_shape()?,
        };
        Ok(Shape::of(identity, bits.clamp(32, 42), sve))
    }

    fn of(identity: [u64; aarch64::IDENTITY.len()], bits: u32, sve: Option<SveShape>) -> Shape {
        let mut kept: Vec<Name> = (0..29).map(|number| WHvArm64RegisterX0 + number).collect();
        kept.extend([
            WHvArm64RegisterFp,
            WHvArm64RegisterLr,
            WHvArm64RegisterPc,
            WHvArm64RegisterPstate,
            WHvArm64RegisterFpcr,
            WHvArm64RegisterFpsr,
        ]);
        debug_assert_eq!(kept.len(), GENERAL_KEPT);
        kept.extend([
            WHvArm64RegisterSpEl0,
            WHvArm64RegisterElrEl1,
            WHvArm64RegisterSpsrEl1,
            WHvArm64RegisterEsrEl1,
            WHvArm64RegisterFarEl1,
            WHvArm64RegisterTpidrEl0,
            WHvArm64RegisterTpidrroEl0,
            WHvArm64RegisterSctlrEl1,
            WHvArm64RegisterMdscrEl1,
            // It may stand in the kernel's code.
            WHvArm64RegisterSpEl1,
            WHvArm64RegisterTpidrEl1,
            WHvArm64RegisterTtbr0El1,
            WHvArm64RegisterTtbr1El1,
        ]);
        let [isar1, isar2] = [identity[6], identity[7]];
        if aarch64::authenticates(isar1, isar2) {
            kept.extend(aarch64::KEYS.iter().map(|&key| key_register(key)));
        }
        let (breakpoints, watchpoints) = aarch64::debug_counts(identity[3]);
        for number in 0..i32::from(breakpoints) {
            kept.extend([
                WHvArm64RegisterDbgbvr0El1 + number,
                WHvArm64RegisterDbgbcr0El1 + number,
            ]);
        }
        for number in 0..i32::from(watchpoints) {
            kept.extend([
                WHvArm64RegisterDbgwvr0El1 + number,
                WHvArm64RegisterDbgwcr0El1 + number,
            ]);
        }
        kept.extend((0..32).map(|number| WHvArm64RegisterQ0 + number));
        Shape {
            identity,
            kept,
            bits,
            sve,
        }
    }

    /// The numbers that carry this to another process of this computer.
    fn to_words(&self) -> Vec<u64> {
        let sve = self.sve.map_or([0; 3], |sve| {
            [sve.length.into(), sve.state_len as u64, sve.offset as u64]
        });
        let mut words = self.identity.to_vec();
        words.push(self.bits.into());
        words.extend(sve);
        words
    }

    /// Reads what [`Shape::to_words`] made. `None` when the numbers are anything else.
    fn from_words(words: &[u64]) -> Option<Shape> {
        let (identity, rest) = words.split_at_checked(aarch64::IDENTITY.len())?;
        let &[bits, length, state_len, offset] = rest else {
            return None;
        };
        let bits = u32::try_from(bits)
            .ok()
            .filter(|bits| (32..=42).contains(bits))?;
        let sve = match length {
            0 => None,
            _ => {
                let sve = SveShape {
                    length: u16::try_from(length).ok()?,
                    state_len: usize::try_from(state_len).ok()?,
                    offset: usize::try_from(offset).ok()?,
                };
                let registers = sve.state_len.checked_sub(sve.offset)?;
                let fits = sve.length % 16 == 0
                    && sve.length <= 256
                    && sve.state_len <= SVE_STATE_MOST
                    && aarch64::sve_registers_len(sve.length) == registers;
                fits.then_some(Some(sve))?
            }
        };
        Some(Shape::of(identity.try_into().ok()?, bits, sve))
    }
}

impl Compartment {
    /// What the platform gives every compartment of this computer, as numbers for a process that
    /// is to have one ([`Compartment::know`]).
    pub fn platform() -> Result<Vec<u64>, Error> {
        shape().map(Shape::to_words)
    }

    /// Tells this process what [`Compartment::platform`] said in another one of this computer.
    /// Its first compartment then asks nothing. `false` when the numbers are not that.
    pub fn know(platform: &[u64]) -> bool {
        match Shape::from_words(platform) {
            Some(shape) => {
                SHAPE.get_or_init(|| shape);
                true
            }
            None => false,
        }
    }
}

/// An ID register by the platform's name for it.
fn identity_register(register: Reg) -> Name {
    match register {
        Reg::Midr => WHvArm64RegisterIdMidrEl1,
        Reg::IdAa64Pfr0 => WHvArm64RegisterIdAa64Pfr0El1,
        Reg::IdAa64Pfr1 => WHvArm64RegisterIdAa64Pfr1El1,
        Reg::IdAa64Dfr0 => WHvArm64RegisterIdAa64Dfr0El1,
        Reg::IdAa64Dfr1 => WHvArm64RegisterIdAa64Dfr1El1,
        Reg::IdAa64Isar0 => WHvArm64RegisterIdAa64Isar0El1,
        Reg::IdAa64Isar1 => WHvArm64RegisterIdAa64Isar1El1,
        Reg::IdAa64Isar2 => WHvArm64RegisterIdAa64Isar2El1,
        Reg::IdAa64Mmfr0 => WHvArm64RegisterIdAa64Mmfr0El1,
        Reg::IdAa64Mmfr1 => WHvArm64RegisterIdAa64Mmfr1El1,
        Reg::IdAa64Mmfr2 => WHvArm64RegisterIdAa64Mmfr2El1,
        _ => unreachable!("not a register of the processor's identity"),
    }
}

/// A key of pointer authentication by the platform's name for it.
fn key_register(register: Reg) -> Name {
    match register {
        Reg::ApiaKeyLo => WHvArm64RegisterApiAKeyLoEl1,
        Reg::ApiaKeyHi => WHvArm64RegisterApiAKeyHiEl1,
        Reg::ApibKeyLo => WHvArm64RegisterApiBKeyLoEl1,
        Reg::ApibKeyHi => WHvArm64RegisterApiBKeyHiEl1,
        Reg::ApdaKeyLo => WHvArm64RegisterApdAKeyLoEl1,
        Reg::ApdaKeyHi => WHvArm64RegisterApdAKeyHiEl1,
        Reg::ApdbKeyLo => WHvArm64RegisterApdBKeyLoEl1,
        Reg::ApdbKeyHi => WHvArm64RegisterApdBKeyHiEl1,
        Reg::ApgaKeyLo => WHvArm64RegisterApgAKeyLoEl1,
        Reg::ApgaKeyHi => WHvArm64RegisterApgAKeyHiEl1,
        _ => unreachable!("not a key"),
    }
}

/// Where the platform keeps a register.
enum Place {
    Register(Name),
    /// The processor's identity, the same for each one.
    Identity(usize),
}

fn place(register: Reg) -> Place {
    use Reg::*;
    Place::Register(match register {
        X29 => WHvArm64RegisterFp,
        X30 => WHvArm64RegisterLr,
        Sp => WHvArm64RegisterSpEl0,
        Pc => WHvArm64RegisterPc,
        Pstate => WHvArm64RegisterPstate,
        Fpcr => WHvArm64RegisterFpcr,
        Fpsr => WHvArm64RegisterFpsr,
        TpidrEl0 => WHvArm64RegisterTpidrEl0,
        TpidrroEl0 => WHvArm64RegisterTpidrroEl0,
        SpEl1 => WHvArm64RegisterSpEl1,
        TpidrEl1 => WHvArm64RegisterTpidrEl1,
        Ttbr0 => WHvArm64RegisterTtbr0El1,
        Ttbr1 => WHvArm64RegisterTtbr1El1,
        ElrEl1 => WHvArm64RegisterElrEl1,
        SpsrEl1 => WHvArm64RegisterSpsrEl1,
        EsrEl1 => WHvArm64RegisterEsrEl1,
        FarEl1 => WHvArm64RegisterFarEl1,
        SctlrEl1 => WHvArm64RegisterSctlrEl1,
        MdscrEl1 => WHvArm64RegisterMdscrEl1,
        ApiaKeyLo | ApiaKeyHi | ApibKeyLo | ApibKeyHi | ApdaKeyLo | ApdaKeyHi | ApdbKeyLo
        | ApdbKeyHi | ApgaKeyLo | ApgaKeyHi => key_register(register),
        Bvr(number) => WHvArm64RegisterDbgbvr0El1 + i32::from(number),
        Bcr(number) => WHvArm64RegisterDbgbcr0El1 + i32::from(number),
        Wvr(number) => WHvArm64RegisterDbgwvr0El1 + i32::from(number),
        Wcr(number) => WHvArm64RegisterDbgwcr0El1 + i32::from(number),
        Midr | IdAa64Pfr0 | IdAa64Pfr1 | IdAa64Dfr0 | IdAa64Dfr1 | IdAa64Isar0 | IdAa64Isar1
        | IdAa64Isar2 | IdAa64Mmfr0 | IdAa64Mmfr1 | IdAa64Mmfr2 => {
            return Place::Identity(
                (aarch64::IDENTITY.iter())
                    .position(|&one| one == register)
                    .expect("an identity register"),
            )
        }
        general => {
            let number = (aarch64::GENERAL.iter())
                .position(|&one| one == general)
                .expect("a general register");
            WHvArm64RegisterX0 + number as i32
        }
    })
}

/// A thread's registers while another thread has its processor: the values of [`Shape::kept`], in
/// its order, and the processor's SVE state, where the code has SVE.
pub struct Registers(Packed);

impl Registers {
    fn parts(&self, shape: &Shape) -> (Vec<Value>, Vec<u8>) {
        let mut values = vec![Value::default(); shape.kept.len()];
        let mut sve = vec![0; self.0.len() - size_of_val(&values[..])];
        // SAFETY: a value is two words, and any bytes are one.
        (self.0).put_into(&mut [unsafe { bytes_of_mut(&mut values) }, &mut sve]);
        (values, sve)
    }
}

impl Vm {
    /// Where the room for the process's memory ends: what the platform lets a partition address
    /// on this computer, and no more than 4 TiB.
    pub fn end() -> Result<u64, Error> {
        Ok(1 << shape()?.bits)
    }

    /// The length of a thread's SVE registers in bytes, or `None` where the code has no SVE.
    pub fn sve_length() -> Result<Option<u16>, Error> {
        Ok(shape()?.sve.map(|sve| sve.length))
    }

    /// A partition with no memory and no processors, set up.
    fn create() -> Result<Vm, Error> {
        let mut handle: WHV_PARTITION_HANDLE = 0;
        // SAFETY: the calls take the handle and plain values that live across each call.
        unsafe {
            let steps = Steps::default();
            steps.time("WHvCreatePartition", || {
                check("WHvCreatePartition", WHvCreatePartition(&mut handle))
            })?;
            let made = Vm { handle, steps };
            made.steps.time("processor count", || {
                made.property(WHvPartitionPropertyCodeProcessorCount, &MOST)
            })?;
            // Each `hvc` of the vectors leaves the partition for the host.
            made.steps.time("exits", || {
                made.property(WHvPartitionPropertyCodeExtendedVmExits, &HYPERCALL_EXIT)
            })?;
            made.steps.time("WHvSetupPartition", || {
                check("WHvSetupPartition", WHvSetupPartition(handle))
            })?;
            Ok(made)
        }
    }

    /// # Safety
    /// `T` is the type the platform takes for `code`.
    unsafe fn property<T>(&self, code: i32, value: &T) -> Result<(), Error> {
        // SAFETY: the value lives across the call, which takes its size.
        check("WHvSetPartitionProperty", unsafe {
            WHvSetPartitionProperty(
                self.handle,
                code,
                (value as *const T).cast(),
                size_of::<T>() as u32,
            )
        })
    }

    /// Where a processor's SVE state holds what, asked of processor 0 of this partition, which
    /// is made for it. `None` when the platform does not give the state, and the code then has no
    /// SVE: its instructions trap ([`CPACR_SVE`] stays off).
    fn sve_shape(&self) -> Result<Option<SveShape>, Error> {
        // SAFETY: the call takes plain values.
        check("WHvCreateVirtualProcessor", unsafe {
            WHvCreateVirtualProcessor(self.handle, 0, 0)
        })?;
        let cpacr = aarch64::CPACR | CPACR_SVE;
        let on = [
            (WHvArm64RegisterCpacrEl1, cpacr),
            (WHvArm64RegisterZcrEl1, ZCR_LONGEST),
        ];
        if self.set_words(0, &on).is_err() {
            return Ok(None);
        }
        let Ok(state) = self.sve_state(0) else {
            return Ok(None);
        };
        // SAFETY: the state starts with its head, and is at least as long.
        let head: SveHead = unsafe { state.as_ptr().cast::<SveHead>().read_unaligned() };
        let offset = usize::from(head.register_data_offset);
        // Z0 to Z31, P0 to P15 and FFR take 273 eighths of a Z register: the length is what the
        // state holds, whatever unit its head gives it in.
        let Some(registers) = state.len().checked_sub(offset) else {
            return Ok(None);
        };
        let length = registers * 8 / 273;
        let fits = length % 16 == 0 && length > 0 && length <= 256;
        if !fits || aarch64::sve_registers_len(length as u16) != registers {
            return Ok(None);
        }
        Ok(Some(SveShape {
            length: length as u16,
            state_len: state.len(),
            offset,
        }))
    }

    /// Processor `index`'s SVE state, as long as the platform says it is.
    fn sve_state(&self, index: u32) -> Result<Vec<u8>, Error> {
        let mut state = vec![0u8; SVE_STATE_MOST];
        let mut written = 0u32;
        // SAFETY: the buffer is as long as the call is told.
        check("WHvGetVirtualProcessorState", unsafe {
            WHvGetVirtualProcessorState(
                self.handle,
                index,
                WHvVirtualProcessorStateTypeSveState,
                state.as_mut_ptr().cast(),
                state.len() as u32,
                &mut written,
            )
        })?;
        state.truncate(written as usize);
        Ok(state)
    }

    fn set_sve_state(&self, index: u32, state: &[u8]) -> Result<(), Error> {
        // SAFETY: the buffer is as long as the call is told.
        check("WHvSetVirtualProcessorState", unsafe {
            WHvSetVirtualProcessorState(
                self.handle,
                index,
                WHvVirtualProcessorStateTypeSveState,
                state.as_ptr().cast(),
                state.len() as u32,
            )
        })
    }

    fn get_names(&self, index: u32, names: &[Name]) -> Result<Vec<Value>, Error> {
        let mut values = vec![Value::default(); names.len()];
        // SAFETY: both arrays have as many entries as the call is told, and each value is 16
        // bytes, aligned to 16, as the platform's.
        check("WHvGetVirtualProcessorRegisters", unsafe {
            WHvGetVirtualProcessorRegisters(
                self.handle,
                index,
                names.as_ptr(),
                names.len() as u32,
                values.as_mut_ptr().cast(),
            )
        })?;
        Ok(values)
    }

    fn set_names(&self, index: u32, names: &[Name], values: &[Value]) -> Result<(), Error> {
        debug_assert_eq!(names.len(), values.len());
        // SAFETY: as above.
        check("WHvSetVirtualProcessorRegisters", unsafe {
            WHvSetVirtualProcessorRegisters(
                self.handle,
                index,
                names.as_ptr(),
                names.len() as u32,
                values.as_ptr().cast(),
            )
        })
    }

    fn set_words(&self, index: u32, registers: &[(Name, u64)]) -> Result<(), Error> {
        let names: Vec<Name> = registers.iter().map(|&(name, _)| name).collect();
        let values: Vec<Value> = (registers.iter())
            .map(|&(_, value)| Value([value, 0]))
            .collect();
        self.set_names(index, &names, &values)
    }

    fn word(&self, index: u32, name: Name) -> Result<u64, Error> {
        Ok(self.get_names(index, &[name])?[0].0[0])
    }

    /// The registers a processor has for the compartment, whatever thread runs on it: its
    /// tables, its vectors, its access to the vector registers and the counter.
    fn ready(&self, index: u32, shape: &Shape) -> Result<(), Error> {
        let mut system = vec![
            (WHvArm64RegisterTcrEl1, aarch64::tcr(shape.bits)),
            (WHvArm64RegisterMairEl1, aarch64::MAIR),
            (WHvArm64RegisterTtbr0El1, aarch64::TOP_TABLE),
            (WHvArm64RegisterTtbr1El1, aarch64::EL1_TOP_TABLE),
            (WHvArm64RegisterVbarEl1, aarch64::VECTORS),
            (WHvArm64RegisterCpacrEl1, aarch64::CPACR),
            (WHvArm64RegisterCntkctlEl1, aarch64::CNTKCTL),
            (
                WHvArm64RegisterSctlrEl1,
                aarch64::sctlr(defences().keeps_off),
            ),
        ];
        if shape.sve.is_some() {
            system[5].1 |= CPACR_SVE;
            system.push((WHvArm64RegisterZcrEl1, ZCR_LONGEST));
        }
        self.set_words(index, &system)
    }

    /// Has the virtual counter the code reads be the host's own, as its programs read it, and
    /// not count from zero: otherwise the times a guest's kernel gives its programs to read with
    /// it would be wrong, and a process whose partition was made again would see it go back.
    ///
    /// It is set on the first processor, and the partition's time starts before there is a
    /// second: the hypervisor has each one that is made from then on count with the first.
    fn set_counter(&self) -> Result<(), Error> {
        let now: u64;
        // SAFETY: the instruction reads a counter that Windows lets its programs read.
        unsafe { std::arch::asm!("isb", "mrs {now}, cntvct_el0", now = out(reg) now) };
        self.set_words(0, &[(WHvArm64RegisterCntvctEl0, now)])?;
        // SAFETY: the call takes the partition's handle.
        check("WHvResumePartitionTime", unsafe {
            WHvResumePartitionTime(self.handle)
        })
    }

    /// Runs the instructions at `at` at EL1 until their `hvc #done`, with the thread's place in
    /// its code kept. `Some` with the address of the compartment where they found no memory.
    fn call(&self, index: u32, at: u64, done: u16) -> Result<Option<u64>, Error> {
        let [pc, state] = self.get_names(index, &[WHvArm64RegisterPc, WHvArm64RegisterPstate])?[..]
        else {
            unreachable!("two registers")
        };
        self.set_words(
            index,
            &[
                (WHvArm64RegisterPc, at),
                (WHvArm64RegisterPstate, aarch64::EL1_MASKED),
            ],
        )?;
        let found = loop {
            match self.run_once(index)? {
                // A stop is kept by its mark, and asked again where the thread's code runs.
                Run::Canceled => continue,
                Run::Hvc(imm) if imm == done => break Ok(None),
                Run::Abort { ipa, .. } => break Ok(Some(ipa)),
                Run::Hvc(_) | Run::Broken(_) => {
                    break Err(Error {
                        call: "running the compartment's own instructions",
                        code: 0,
                    });
                }
            }
        };
        self.set_names(
            index,
            &[WHvArm64RegisterPc, WHvArm64RegisterPstate],
            &[pc, state],
        )?;
        found
    }

    /// Runs processor `index` once.
    fn run_once(&self, index: u32) -> Result<Run, Error> {
        let mut context = ExitContext::default();
        // SAFETY: the buffer is the exit context the call fills, of the size given.
        self.steps.time("the first run, until the code left", || {
            check("WHvRunVirtualProcessor", unsafe {
                WHvRunVirtualProcessor(
                    self.handle,
                    index,
                    (&raw mut context).cast::<c_void>(),
                    size_of::<ExitContext>() as u32,
                )
            })
        })?;
        self.steps.say();
        // SAFETY: each arm reads the member of the union its exit reason fills.
        Ok(unsafe {
            match context.exit_reason {
                WHvRunVpExitReasonCanceled => Run::Canceled,
                WHvRunVpExitReasonHypercall => {
                    let hypercall = context.detail.hypercall;
                    // The processor goes on behind the `hvc`, at the vector's `eret`.
                    let at = hypercall.header.pc;
                    if aarch64::is_hvc(at) || Doorway::get().is_hvc(at) {
                        self.set_words(index, &[(WHvArm64RegisterPc, at + 4)])?;
                    }
                    Run::Hvc(hypercall.immediate)
                }
                WHvRunVpExitReasonUnmappedGpa | WHvRunVpExitReasonGpaIntercept => {
                    let access = context.detail.memory_access;
                    Run::Abort {
                        ipa: access.gpa,
                        address: access.gva,
                        syndrome: access.syndrome,
                    }
                }
                reason => Run::Broken(reason as i32),
            }
        })
    }
}

/// What one run of a processor came to, before the compartment's rules.
enum Run {
    Canceled,
    Hvc(u16),
    Abort {
        ipa: u64,
        address: u64,
        syndrome: u64,
    },
    Broken(i32),
}

// SAFETY: the partition runs code only in the memory it was given.
unsafe impl partition::Hypervisor for Vm {
    type Saved = Registers;
    type Reg = Reg;
    type Value = u64;
    type Left = Left;
    type Format = Arm64;
    type Affinity = ();

    const BOUND: bool = false;
    const FORGETS_FIRST: bool = true;
    /// The guest's kernel has all of them forget its own mappings at once (`tlbi`).
    const FORGETS_FOR_ANOTHER: bool = false;
    /// Seen with this platform on x86-64 processors.
    const LATER_ONES_REMEMBER: bool = true;
    const GRAIN: u64 = 0x1000;

    fn available() -> bool {
        let mut present = 0i32;
        let mut written = 0u32;
        // SAFETY: the buffer is the four bytes the capability takes.
        let code = unsafe {
            WHvGetCapability(
                WHvCapabilityCodeHypervisorPresent,
                (&raw mut present).cast(),
                size_of::<i32>() as u32,
                &mut written,
            )
        };
        if code < 0 || present == 0 {
            return false;
        }
        // The platform gives each `hvc` to its host: the compartment leaves through nothing else.
        let mut exits = 0u64;
        // SAFETY: the buffer is the eight bytes the capability takes.
        let code = unsafe {
            WHvGetCapability(
                WHvCapabilityCodeExtendedVmExits,
                (&raw mut exits).cast(),
                size_of::<u64>() as u32,
                &mut written,
            )
        };
        code >= 0 && exits & HYPERCALL_EXIT != 0
    }

    fn most() -> u32 {
        MOST
    }

    fn new(_trap: SyscallTrap) -> Result<Self, Error> {
        Vm::create()
    }

    unsafe fn map(&self, at: u64, memory: *mut u8, len: u64, write: bool) -> Result<(), Error> {
        // What the code may do with each page is in the page tables.
        let mut flags = WHvMapGpaRangeFlagRead | WHvMapGpaRangeFlagExecute;
        if write {
            flags |= WHvMapGpaRangeFlagWrite;
        }
        // SAFETY: the caller keeps the memory valid until it is detached.
        self.steps.time("WHvMapGpaRange", || {
            check("WHvMapGpaRange", unsafe {
                WHvMapGpaRange(self.handle, memory as *const c_void, at, len, flags)
            })
        })
    }

    fn unmap(&self, at: u64, len: u64) -> Result<(), Error> {
        // SAFETY: the call takes plain values.
        check("WHvUnmapGpaRange", unsafe {
            WHvUnmapGpaRange(self.handle, at, len)
        })
    }

    fn make(&self, index: u32) -> Result<(), Error> {
        let shape = shape()?;
        // SAFETY: the call takes plain values.
        self.steps.time("WHvCreateVirtualProcessor", || {
            check("WHvCreateVirtualProcessor", unsafe {
                WHvCreateVirtualProcessor(self.handle, index, 0)
            })
        })?;
        (self.steps).time("its first registers", || self.ready(index, shape))?;
        if index == 0 {
            (self.steps).time("time stamp", || self.set_counter())?;
        }
        Ok(())
    }

    /// A processor goes with its partition.
    fn unmake(&self, _index: u32) -> Result<(), Error> {
        Ok(())
    }

    fn cancel(&self, index: u32) -> Result<(), Error> {
        // SAFETY: the call takes plain values, and the processor exists.
        check("WHvCancelRunVirtualProcessor", unsafe {
            WHvCancelRunVirtualProcessor(self.handle, index, 0)
        })
    }

    fn save(&self, index: u32) -> Result<Registers, Error> {
        let shape = shape()?;
        let values = self.get_names(index, &shape.kept)?;
        let sve = match shape.sve {
            Some(_) => self.sve_state(index)?,
            None => Vec::new(),
        };
        // SAFETY: a value is two words.
        Ok(Registers(Packed::of(&[unsafe { bytes_of(&values) }, &sve])))
    }

    fn put(&self, index: u32, saved: &Registers) -> Result<(), Error> {
        let shape = shape()?;
        let (values, sve) = saved.parts(shape);
        self.set_names(index, &shape.kept, &values)?;
        // After Q0 to Q31, which are the low bits of the Z registers.
        match shape.sve {
            Some(_) => self.set_sve_state(index, &sve),
            None => Ok(()),
        }
    }

    fn kept(saved: &Registers) -> usize {
        saved.0.bytes()
    }

    fn run(&self, index: u32) -> Result<Ran<Left>, Error> {
        Ok(match self.run_once(index)? {
            Run::Canceled => Ran::Canceled {
                stopped: partition::Hypervisor::stopped(self, index)?,
            },
            Run::Hvc(entry) if u64::from(entry) < aarch64::ENTRIES => {
                let syndromes = [WHvArm64RegisterEsrEl1, WHvArm64RegisterFarEl1];
                let [syndrome, address] = self.get_names(index, &syndromes)?[..] else {
                    unreachable!("two registers")
                };
                Ran::Left(Left::Vector {
                    entry: entry as u8,
                    syndrome: syndrome.0[0],
                    address: address.0[0],
                })
            }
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
            Run::Broken(reason) => Ran::Left(Left::Broken { reason }),
        })
    }

    /// The two kinds of tables have numbers of their own, and to change between them forgets nothing.
    fn forgets_with_tables(&self, _index: u32) -> bool {
        false
    }

    /// The broadcast `tlbi` of the fixed pages has every processor of the partition forget.
    fn forget(&self, index: u32) -> Result<Option<u64>, Error> {
        self.call(index, aarch64::FORGET, aarch64::FORGOTTEN)
    }

    /// Forgetting is instructions of the compartment's own.
    fn passes(&self, index: u32) -> Result<Option<u64>, Error> {
        partition::Hypervisor::forget(self, index)
    }

    fn stopped(&self, index: u32) -> Result<Left, Error> {
        let at = self.word(index, WHvArm64RegisterPc)?;
        Ok(Left::Stopped { at })
    }

    /// An ARM64 processor never keeps a translation that faulted, so one that is there now is
    /// found again at the next touch.
    fn outdated(_left: &Left) -> bool {
        false
    }

    fn get(&self, index: u32, registers: &[Reg]) -> Result<Vec<u64>, Error> {
        let shape = shape()?;
        let mut names = Vec::with_capacity(registers.len());
        for &register in registers {
            if let Place::Register(name) = place(register) {
                names.push(name);
            }
        }
        let mut found = self.get_names(index, &names)?.into_iter();
        Ok((registers.iter())
            .map(|&register| match place(register) {
                Place::Register(_) => found.next().expect("one value for each name").0[0],
                Place::Identity(at) => shape.identity[at],
            })
            .collect())
    }

    fn set(&self, index: u32, registers: &[(Reg, u64)]) -> Result<(), Error> {
        let mut words = Vec::with_capacity(registers.len());
        for &(register, value) in registers {
            match place(register) {
                Place::Register(name) => words.push((name, value)),
                Place::Identity(_) => {
                    return Err(Error {
                        call: "changing what the processor says of itself",
                        code: E_INVALIDARG,
                    })
                }
            }
        }
        (self.steps).time("registers", || self.set_words(index, &words))
    }

    fn area(&self, index: u32) -> Result<Vec<u8>, Error> {
        let shape = shape()?;
        let mut names: Vec<Name> = (0..32).map(|number| WHvArm64RegisterQ0 + number).collect();
        names.extend([WHvArm64RegisterFpsr, WHvArm64RegisterFpcr]);
        let values = self.get_names(index, &names)?;
        let mut vectors = aarch64::Vectors::zero(None);
        for (register, value) in vectors.v.iter_mut().zip(&values) {
            register[..8].copy_from_slice(&value.0[0].to_le_bytes());
            register[8..].copy_from_slice(&value.0[1].to_le_bytes());
        }
        vectors.fpsr = values[32].0[0] as u32;
        vectors.fpcr = values[33].0[0] as u32;
        if let Some(sve) = shape.sve {
            let state = self.sve_state(index)?;
            let registers = aarch64::sve_registers_len(sve.length);
            let held = state.get(sve.offset..sve.offset + registers).ok_or(Error {
                call: "WHvGetVirtualProcessorState",
                code: E_INVALIDARG,
            })?;
            vectors.sve = Some(aarch64::Sve {
                length: sve.length,
                registers: held.to_vec(),
            });
        }
        Ok(vectors.records())
    }

    fn set_area(&self, index: u32, area: &[u8]) -> Result<(), Error> {
        let shape = shape()?;
        let sve_length = shape.sve.map(|sve| sve.length);
        let vectors = aarch64::Vectors::from_records(area, sve_length).ok_or(Error {
            call: "reading the vector registers of a signal's frame",
            code: E_INVALIDARG,
        })?;
        let mut names: Vec<Name> = (0..32).map(|number| WHvArm64RegisterQ0 + number).collect();
        names.extend([WHvArm64RegisterFpsr, WHvArm64RegisterFpcr]);
        let mut values: Vec<Value> = (vectors.v.iter())
            .map(|register| {
                let low = u64::from_le_bytes(register[..8].try_into().expect("8 bytes"));
                let high = u64::from_le_bytes(register[8..].try_into().expect("8 bytes"));
                Value([low, high])
            })
            .collect();
        values.push(Value([u64::from(vectors.fpsr), 0]));
        values.push(Value([u64::from(vectors.fpcr), 0]));
        self.set_names(index, &names, &values)?;
        // After Q0 to Q31, which are the low bits of the Z registers.
        if let (Some(held), Some(sve)) = (shape.sve, &vectors.sve) {
            // The state's head as the platform gives it, and the registers behind it.
            let mut state = self.sve_state(index)?;
            state.resize(held.state_len, 0);
            let registers = held.offset..held.offset + sve.registers.len();
            state[registers].copy_from_slice(&sve.registers);
            self.set_sve_state(index, &state)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::compartment::{Access, Exit, Pages};

    /// `svc #0`, `b .`: a system call, then a loop.
    const SYSCALL_THEN_LOOP: [u32; 2] = [0xD400_0001, 0x1400_0000];

    /// Vectors of 256 bits, as a processor without them and one with them say it.
    fn shapes() -> [Shape; 2] {
        let identity = std::array::from_fn(|at| 0x1111_2222_3333_0000 + at as u64);
        let offset = size_of::<SveHead>();
        let sve = SveShape {
            length: 32,
            state_len: offset + aarch64::sve_registers_len(32),
            offset,
        };
        [None, Some(sve)].map(|sve| Shape::of(identity, 40, sve))
    }

    #[test]
    fn nfr4_a_process_is_told_what_the_platform_gives() {
        for shape in shapes() {
            let words = shape.to_words();
            let told = Shape::from_words(&words).expect("the same computer's");
            assert_eq!(told.to_words(), words);
            assert_eq!(told.kept, shape.kept);
            assert!(Shape::from_words(&words[1..]).is_none());
            assert!(Shape::from_words(&[&words[..], &[0]].concat()).is_none());
        }
        assert!(Shape::from_words(&[]).is_none());
        let mut words = shapes()[1].to_words();
        *words.last_mut().expect("the state's head") += 8;
        assert!(Shape::from_words(&words).is_none());
    }

    #[test]
    fn fr48_a_thread_keeps_its_registers_when_another_processor_runs_it() {
        if !Compartment::available() {
            eprintln!("skipped: the hypervisor is not available to this program");
            return;
        }
        let compartment = Compartment::new(SyscallTrap::Target).expect("a compartment");
        let mut text = Pages::new(8);
        for (at, word) in SYSCALL_THEN_LOOP.iter().enumerate() {
            text.bytes_mut()[at * 4..at * 4 + 4].copy_from_slice(&word.to_le_bytes());
        }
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
        let (values, _) = saved.parts(shape().expect("a shape"));
        assert_eq!(values[19].0[0], 0x1234_5678);
        assert_eq!(thread.run().expect("ran"), Exit::Syscall);
        assert_eq!(thread.get(&[Reg::X19]).expect("read"), [0x1234_5678]);
    }
}
