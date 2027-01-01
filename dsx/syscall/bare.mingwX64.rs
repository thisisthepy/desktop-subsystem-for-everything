//! The kernel's own compartment on a Windows host: a partition of the Windows Hypervisor Platform with
//! one processor.
//!
//! The platform keeps the processor's own interrupt controller and its timer, so a processor that
//! waits sleeps in the host until there is something for it. The pool's memory is given to the
//! partition a piece at a time, as the code first reaches for it.

// The platform's constants keep the names its headers give them.
#![allow(non_upper_case_globals)]

use crate::bare::{
    described, is_on_way, then, Controller, Counts, Fault, Left, Standing, Start, Table, Then, Way,
    DOUBLE_FAULT, HYPERVISORS, PAGE_FAULT,
};
use crate::compartment::{host_cpuid, register_name, Aligned, BASE_ATTRIBUTES};
use crate::x86_64::{Reg, Value};
use dsx_memory::{Pool, PAGE, VIEW};
use std::cell::Cell;
use std::ffi::c_void;
use std::io::{Error, Result};
use std::sync::{Arc, Mutex, PoisonError};
use windows_sys::Win32::System::Hypervisor::*;

/// What of the extended exits is asked for: `cpuid`, and the registers that the platform does not know.
const EXITS: u64 = 0b11;
/// A state segment of 64 bits that a processor has loaded.
const STATE_SEGMENT: u16 = 0x008B;
/// A general protection fault with a code of 0, as [`WHvRegisterPendingInterruption`] has it: it waits, is
/// an exception, brings a code, and is number 13.
const REFUSED: u64 = 1 | 3 << 1 | 1 << 4 | (PROTECTION as u64) << 16;
const PROTECTION: u8 = 13;

fn check(call: &str, code: i32) -> Result<()> {
    match code {
        0.. => Ok(()),
        _ => Err(Error::other(format!(
            "{call}: {}",
            Error::from_raw_os_error(code)
        ))),
    }
}

/// The read or write that the last run ended with, and where the code goes on after it.
enum Asked {
    Nothing,
    Port { len: u8, rax: u64, next: u64 },
    ReadRegister { next: u64 },
    WroteRegister { at: u64 },
}

pub fn ticks() -> Result<u64> {
    let (mut ticks, mut written) = (0u64, 0u32);
    // SAFETY: room for the eight bytes that the capability has.
    check("WHvGetCapability", unsafe {
        WHvGetCapability(
            WHvCapabilityCodeProcessorClockFrequency,
            (&raw mut ticks).cast(),
            8,
            &mut written,
        )
    })?;
    Ok(ticks)
}

/// Why a processor stops for good.
const NO_WAY: &str = "a fault as the code went to a fault";

/// A partition, which goes with this value.
struct Partition(WHV_PARTITION_HANDLE, Stopper);

/// The partition for another thread, for as long as there is one.
#[derive(Clone)]
pub struct Stopper(Arc<Mutex<Option<WHV_PARTITION_HANDLE>>>);

impl Stopper {
    pub fn stop(&self) -> Result<()> {
        // Held until the call is over, so that the partition does not go meanwhile.
        let partition = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(partition) = *partition else {
            return Ok(());
        };
        // SAFETY: the partition is there, and any thread may ask for this.
        check("WHvCancelRunVirtualProcessor", unsafe {
            WHvCancelRunVirtualProcessor(partition, 0, 0)
        })
    }
}

/// The same, for whoever interrupts its processor.
#[derive(Clone)]
pub struct Raiser(Stopper);

impl Raiser {
    pub fn raise(&self, vector: u8) -> Result<()> {
        // Held until the call is over, as for a stop.
        let partition = self.0 .0.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(partition) = *partition else {
            return Ok(());
        };
        // A fixed one, at an edge, for the processor whose controller has the number 0.
        let interrupt = WHV_INTERRUPT_CONTROL {
            _bitfield: 0,
            Destination: 0,
            Vector: vector.into(),
        };
        // SAFETY: the partition is there, any thread may ask for this, and the length is the structure's.
        check("WHvRequestInterrupt", unsafe {
            WHvRequestInterrupt(
                partition,
                &interrupt,
                size_of::<WHV_INTERRUPT_CONTROL>() as u32,
            )
        })
    }
}

/// What the platform's emulator of single instructions calls back with: whose instruction it is, and who answers.
struct Emulated<'e, 'a> {
    partition: WHV_PARTITION_HANDLE,
    pool: &'a Pool,
    page: u64,
    registers: &'e mut crate::bare::Registers<'a>,
}

/// The platform's emulator, which does an instruction that reads or writes a device's registers.
struct Emulator(*mut c_void);

const DONE: i32 = 0;
const NOT_DONE: i32 = 0x8000_4005_u32 as i32;

impl Emulator {
    fn new() -> Result<Self> {
        let callbacks = WHV_EMULATOR_CALLBACKS {
            Size: size_of::<WHV_EMULATOR_CALLBACKS>() as u32,
            Reserved: 0,
            WHvEmulatorIoPortCallback: Some(Self::port),
            WHvEmulatorMemoryCallback: Some(Self::memory),
            WHvEmulatorGetVirtualProcessorRegisters: Some(Self::get),
            WHvEmulatorSetVirtualProcessorRegisters: Some(Self::set),
            WHvEmulatorTranslateGvaPage: Some(Self::translate),
        };
        let mut emulator = std::ptr::null_mut();
        // SAFETY: the callbacks are there for as long as the program is, and there is room for the handle.
        check("WHvEmulatorCreateEmulator", unsafe {
            WHvEmulatorCreateEmulator(&callbacks, &mut emulator)
        })?;
        Ok(Self(emulator))
    }

    /// No instruction does both, and one of a port never comes here.
    unsafe extern "system" fn port(_: *const c_void, _: *mut WHV_EMULATOR_IO_ACCESS_INFO) -> i32 {
        NOT_DONE
    }

    unsafe extern "system" fn memory(
        context: *const c_void,
        access: *mut WHV_EMULATOR_MEMORY_ACCESS_INFO,
    ) -> i32 {
        // SAFETY: the call that this one is in has nothing else use what it gave as the context, and the access is the
        // emulator's own.
        let (it, access) = unsafe { (&mut *context.cast_mut().cast::<Emulated>(), &mut *access) };
        let is_write = access.Direction != 0;
        let len = usize::from(access.AccessSize).min(8);
        let place = access.GpaAddress.wrapping_sub(it.page);
        if place < PAGE {
            let [a, b, c, d, ..] = access.Data;
            let value = is_write.then_some(u32::from_le_bytes([a, b, c, d]));
            let answer = (it.registers)(place, value);
            if !is_write {
                access.Data = u64::from(answer).to_le_bytes();
            }
            return DONE;
        }
        let done = match is_write {
            true => it.pool.write(access.GpaAddress, &access.Data[..len]),
            false => it.pool.read(access.GpaAddress, &mut access.Data[..len]),
        };
        done.map_or(NOT_DONE, |()| DONE)
    }

    unsafe extern "system" fn get(
        context: *const c_void,
        names: *const WHV_REGISTER_NAME,
        count: u32,
        values: *mut WHV_REGISTER_VALUE,
    ) -> i32 {
        // SAFETY: as above, and the names and the room for the values are the emulator's.
        unsafe {
            let it = &*context.cast::<Emulated>();
            WHvGetVirtualProcessorRegisters(it.partition, 0, names, count, values)
        }
    }

    unsafe extern "system" fn set(
        context: *const c_void,
        names: *const WHV_REGISTER_NAME,
        count: u32,
        values: *const WHV_REGISTER_VALUE,
    ) -> i32 {
        // SAFETY: as above.
        unsafe {
            let it = &*context.cast::<Emulated>();
            WHvSetVirtualProcessorRegisters(it.partition, 0, names, count, values)
        }
    }

    unsafe extern "system" fn translate(
        context: *const c_void,
        address: u64,
        flags: WHV_TRANSLATE_GVA_FLAGS,
        result: *mut WHV_TRANSLATE_GVA_RESULT_CODE,
        at: *mut u64,
    ) -> i32 {
        let mut found = WHV_TRANSLATE_GVA_RESULT::default();
        // SAFETY: as above, with room for the two results.
        unsafe {
            let it = &*context.cast::<Emulated>();
            let code = WHvTranslateGva(it.partition, 0, address, flags, &mut found, at);
            *result = found.ResultCode;
            code
        }
    }

    /// Does the instruction that left for `access`. Whether it could.
    fn does(
        &self,
        mut with: Emulated<'_, '_>,
        stood: &WHV_VP_EXIT_CONTEXT,
        access: &WHV_MEMORY_ACCESS_CONTEXT,
    ) -> Result<bool> {
        let mut status = WHV_EMULATOR_STATUS::default();
        // SAFETY: the context is what the callbacks take it for, and all of it outlives the call.
        check("WHvEmulatorTryMmioEmulation", unsafe {
            WHvEmulatorTryMmioEmulation(
                self.0,
                (&raw mut with).cast_const().cast(),
                stood,
                access,
                &mut status,
            )
        })?;
        // SAFETY: any bits are a number. The lowest one says that it was done.
        Ok(unsafe { status.AsUINT32 } & 1 != 0)
    }
}

impl Drop for Emulator {
    fn drop(&mut self) {
        // SAFETY: the handle is this value's own.
        unsafe { WHvEmulatorDestroyEmulator(self.0) };
    }
}

impl Drop for Partition {
    fn drop(&mut self) {
        let stopper = &self.1 .0;
        *stopper.lock().unwrap_or_else(PoisonError::into_inner) = None;
        // SAFETY: the handle is this value's own, and its processor goes with it.
        unsafe { WHvDeletePartition(self.0) };
    }
}

pub struct Bare<'a> {
    partition: Partition,
    pool: &'a Pool,
    /// Which pieces of the pool the partition has.
    has: Vec<bool>,
    asked: Asked,
    steps: bool,
    /// The code was given [`EACH`] for its next instruction ([`Bare::tell_of_next`]), and nothing told of that yet.
    one: bool,
    /// It had that flag itself then.
    its_own: bool,
    /// The fault whose handler the processor was sent to last.
    sent: Option<Sent>,
    /// The pages that are looked at, and those of them that the code has for one instruction.
    looked_at: Vec<u64>,
    open: Vec<u64>,
    /// Every page is looked at, and those in the list are not there.
    all: bool,
    counts: Counts,
    /// The top of the stack as it was last asked for.
    seen: Cell<u64>,
    /// The page of a device's registers, and who answers there.
    registers: Option<(u64, crate::bare::Registers<'a>, Emulator)>,
}

/// A fault whose handler the processor was sent to, and where the code stood.
#[derive(Clone, Copy)]
struct Sent {
    vector: u8,
    at: u64,
    stack: u64,
}

/// The exceptions that are faults: not those of a debugger, and not the interrupt that nothing keeps off.
const FAULTS: u64 = 0xFFFF_FFFF & !(1 << 1 | 1 << 2 | 1 << 3);
/// What comes after an instruction that began with [`EACH`] among its flags. A kernel gives itself that flag too, and
/// has its own handler told of what comes then.
const STEP: u8 = 1;
/// Why it came, among those that the register DR6 has: of that flag, or of any reason there is.
const OF_EACH: u64 = 1 << 14;
const REASONS: u64 = 0xE00F;
const EACH: u64 = 1 << 8;

impl<'a> Bare<'a> {
    pub fn new(pool: &'a Pool, watch: Option<bool>) -> Result<Self> {
        let mut handle: WHV_PARTITION_HANDLE = 0;
        // SAFETY: room for the handle.
        check("WHvCreatePartition", unsafe {
            WHvCreatePartition(&mut handle)
        })?;
        let partition = Partition(handle, Stopper(Arc::new(Mutex::new(Some(handle)))));
        let property = |code, value: u64, len: usize| {
            // SAFETY: a value of the length that the property has.
            check("WHvSetPartitionProperty", unsafe {
                WHvSetPartitionProperty(handle, code, (&raw const value).cast(), len as u32)
            })
        };
        property(WHvPartitionPropertyCodeProcessorCount, 1, 4)?;
        if watch.is_some() {
            let (mut can, mut written) = (0u64, 0u32);
            // SAFETY: room for the eight bytes that the capability has.
            check("WHvGetCapability", unsafe {
                WHvGetCapability(
                    WHvCapabilityCodeExceptionExitBitmap,
                    (&raw mut can).cast(),
                    8,
                    &mut written,
                )
            })?;
            let faults = can & (FAULTS | 1 << STEP);
            property(WHvPartitionPropertyCodeExceptionExitBitmap, faults, 8)?;
        }
        let exits = if watch.is_some() {
            EXITS | 1 << 2
        } else {
            EXITS
        };
        property(WHvPartitionPropertyCodeExtendedVmExits, exits, 8)?;
        property(
            WHvPartitionPropertyCodeLocalApicEmulationMode,
            WHvX64LocalApicEmulationModeXApic as u64,
            4,
        )?;
        // SAFETY: both calls take the handle and plain values.
        unsafe {
            check("WHvSetupPartition", WHvSetupPartition(handle))?;
            check(
                "WHvCreateVirtualProcessor",
                WHvCreateVirtualProcessor(handle, 0, 0),
            )?;
        }
        Ok(Self {
            partition,
            pool,
            has: vec![false; pool.len().div_ceil(VIEW) as usize],
            asked: Asked::Nothing,
            steps: watch == Some(true),
            one: false,
            its_own: false,
            sent: None,
            looked_at: Vec::new(),
            open: Vec::new(),
            all: false,
            counts: Counts::default(),
            seen: Cell::new(0),
            registers: None,
        })
    }

    pub fn stopper(&self) -> Result<Stopper> {
        Ok(self.partition.1.clone())
    }

    pub fn memory(&self) -> u64 {
        self.pool.len()
    }

    pub fn answers(&mut self, page: u64, registers: crate::bare::Registers<'a>) -> Result<()> {
        self.registers = Some((page, registers, Emulator::new()?));
        Ok(())
    }

    pub fn raiser(&self) -> Raiser {
        Raiser(self.partition.1.clone())
    }

    pub fn counts(&self) -> Counts {
        self.counts
    }

    pub fn controller(&self) -> Option<Controller> {
        // Its registers are where they are in its own page.
        const LEN: usize = 4096;
        let mut page = vec![0u32; LEN / 4];
        let mut written = 0;
        // SAFETY: room for as many bytes as the call is told.
        let code = unsafe {
            WHvGetVirtualProcessorInterruptControllerState2(
                self.partition.0,
                0,
                page.as_mut_ptr().cast(),
                LEN as u32,
                &mut written,
            )
        };
        let word = |at: usize| (at + 4 <= written as usize).then(|| page[at / 4]);
        check("WHvGetVirtualProcessorInterruptControllerState2", code).ok()?;
        Some(Controller {
            on: word(0xF0)?,
            timer: word(0x320)?,
            begun: word(0x380)?,
            left: word(0x390)?,
        })
    }

    fn set(&self, name: WHV_REGISTER_NAME, value: WHV_REGISTER_VALUE) -> Result<()> {
        let value = Aligned(value);
        // SAFETY: one name and one value, as the call is told.
        check("WHvSetVirtualProcessorRegisters", unsafe {
            WHvSetVirtualProcessorRegisters(self.partition.0, 0, &name, 1, &value.0)
        })
    }

    fn set_word(&self, name: WHV_REGISTER_NAME, word: u64) -> Result<()> {
        self.set(name, WHV_REGISTER_VALUE { Reg64: word })
    }

    fn word(&self, name: WHV_REGISTER_NAME) -> Result<u64> {
        let mut value = Aligned(WHV_REGISTER_VALUE::default());
        // SAFETY: one name and one value, as the call is told, and any bits are a word.
        unsafe {
            check(
                "WHvGetVirtualProcessorRegisters",
                WHvGetVirtualProcessorRegisters(self.partition.0, 0, &name, 1, &mut value.0),
            )?;
            Ok(value.0.Reg64)
        }
    }

    pub fn start(&mut self, start: &Start) -> Result<()> {
        let segment = |base: u64, limit: u32, selector: u16, attributes: u16| {
            let mut held = WHV_X64_SEGMENT_REGISTER {
                Base: base,
                Limit: limit,
                Selector: selector,
                ..Default::default()
            };
            held.Anonymous.Attributes = attributes;
            WHV_REGISTER_VALUE { Segment: held }
        };
        for (reg, value) in &start.registers {
            match (*reg, *value) {
                (Reg::FsBase | Reg::GsBase, Value::Word(base)) => {
                    let value = segment(base, u32::MAX, 0, BASE_ATTRIBUTES);
                    self.set(register_name(*reg), value)?;
                }
                (reg, Value::Word(word)) => self.set_word(register_name(reg), word)?,
                (reg, Value::Segment(it)) => {
                    let value = segment(0, u32::MAX, it.selector, it.attributes);
                    self.set(register_name(reg), value)?;
                    if reg == Reg::Ss {
                        // The segments of data are all the stack's.
                        self.set(WHvX64RegisterDs, value)?;
                        self.set(WHvX64RegisterEs, value)?;
                    }
                }
            }
        }
        let table = |held: Table| WHV_REGISTER_VALUE {
            Table: WHV_X64_TABLE_REGISTER {
                Base: held.base,
                Limit: held.limit,
                ..Default::default()
            },
        };
        self.set(WHvX64RegisterGdtr, table(start.segments))?;
        self.set(WHvX64RegisterIdtr, table(start.gates))?;
        let (selector, task) = start.task;
        let task = segment(task.base, task.limit.into(), selector, STATE_SEGMENT);
        self.set(WHvX64RegisterTr, task)?;
        if self.steps {
            let flags = self.word(WHvX64RegisterRflags)?;
            self.set_word(WHvX64RegisterRflags, flags | EACH)?;
        }
        Ok(())
    }

    /// Gives the partition the piece of the pool that has the byte `at`. `false` when it has it, or there
    /// is none.
    fn bring(&mut self, at: u64) -> Result<bool> {
        let Some(has) = self.has.get_mut((at / VIEW) as usize) else {
            return Ok(false);
        };
        if *has {
            return Ok(false);
        }
        let start = at - at % VIEW;
        let len = VIEW.min(self.pool.len() - start);
        self.pool.commit(start, len)?;
        if !self.all {
            self.map(start, len)?;
        }
        self.has[(at / VIEW) as usize] = true;
        Ok(true)
    }

    /// Gives the partition these bytes of the pool, which are committed.
    fn map(&self, start: u64, len: u64) -> Result<()> {
        // What the code may do with a page is in its own tables.
        const ALL: WHV_MAP_GPA_RANGE_FLAGS =
            WHvMapGpaRangeFlagRead | WHvMapGpaRangeFlagWrite | WHvMapGpaRangeFlagExecute;
        let memory: *const c_void = self.pool.address(start).cast();
        // SAFETY: committed memory of the pool, which outlives this value and so the partition.
        check("WHvMapGpaRange", unsafe {
            WHvMapGpaRange(self.partition.0, memory, start, len, ALL)
        })
    }

    fn unmap(&self, start: u64, len: u64) -> Result<()> {
        // SAFETY: the call takes the handle and plain values, and only the partition loses the pages.
        check("WHvUnmapGpaRange", unsafe {
            WHvUnmapGpaRange(self.partition.0, start, len)
        })
    }

    pub fn look_at(&mut self, stretches: &[(u64, u64)]) -> Result<()> {
        for (at, len) in stretches {
            for page in (at / PAGE..(at + len).div_ceil(PAGE)).map(|page| page * PAGE) {
                if !self.looked_at.contains(&page) {
                    self.bring(page)?;
                    self.unmap(page, PAGE)?;
                    self.looked_at.push(page);
                }
            }
        }
        Ok(())
    }

    /// Gives the partition back the pages that are looked at. Those that are open are its own already.
    fn look_away(&mut self) -> Result<()> {
        for page in std::mem::take(&mut self.looked_at) {
            if !self.open.contains(&page) {
                self.map(page, PAGE)?;
            }
        }
        self.open.clear();
        Ok(())
    }

    pub fn look_at_all(&mut self, all: bool) -> Result<()> {
        if self.all == all {
            return Ok(());
        }
        // From here on, what is there is there as a whole or not at all.
        if self.all {
            self.close()?;
        } else {
            self.look_away()?;
        }
        let pieces = (0u64..).zip(&self.has).filter(|(_, has)| **has);
        for start in pieces.map(|(index, _)| index * VIEW) {
            let len = VIEW.min(self.pool.len() - start);
            if all {
                self.unmap(start, len)?;
            } else {
                self.map(start, len)?;
            }
        }
        self.all = all;
        Ok(())
    }

    pub fn tell_steps(&mut self) -> Result<()> {
        self.look_away()?;
        self.steps = true;
        self.seen.set(self.word(WHvX64RegisterRsp)?);
        let flags = self.word(WHvX64RegisterRflags)?;
        self.set_word(WHvX64RegisterRflags, flags | EACH)
    }

    /// What a processor answers for a leaf that it has not: one of Intel's what it does for its last ordinary
    /// one, and any other nothing.
    fn beyond(&self, subleaf: u32) -> Result<[u32; 4]> {
        const INTELS: u32 = u32::from_le_bytes(*b"Genu");
        let [last, vendor, ..] = self.platforms(0, 0)?;
        if vendor != INTELS {
            return Ok([0; 4]);
        }
        self.platforms(last, subleaf)
    }

    /// What the platform itself says of its processor for a leaf.
    fn platforms(&self, leaf: u32, subleaf: u32) -> Result<[u32; 4]> {
        let mut said = WHV_CPUID_OUTPUT::default();
        // SAFETY: room for the four numbers.
        check("WHvGetVirtualProcessorCpuidOutput", unsafe {
            WHvGetVirtualProcessorCpuidOutput(self.partition.0, 0, leaf, subleaf, &mut said)
        })?;
        Ok([said.Eax, said.Ebx, said.Ecx, said.Edx])
    }

    /// Has the run end after the code's next instruction, from how it stood as it left.
    ///
    /// One that lets interrupts in keeps them off for one more instruction. A processor that is entered so,
    /// and is to tell of each instruction, tells of one before it did any, and would stay where it is for
    /// ever. So an interrupt may come that one instruction earlier here.
    fn tell_of_next(&mut self, stood: &WHV_VP_EXIT_CONTEXT) -> Result<()> {
        const KEPT_OFF: u16 = 1 << 12;
        // SAFETY: any bits are a value of the number.
        if unsafe { stood.ExecutionState.AsUINT16 } & KEPT_OFF != 0 {
            // The lowest bit is this one. Another keeps off what nothing else does.
            let kept = self.word(WHvRegisterInterruptState)?;
            self.set_word(WHvRegisterInterruptState, kept & !1)?;
        }
        // One instruction may leave more than once, and has the flag from here from the second time on.
        if !std::mem::replace(&mut self.one, true) {
            self.its_own = stood.Rflags & EACH != 0;
        }
        if stood.Rflags & EACH == 0 {
            self.set_word(WHvX64RegisterRflags, stood.Rflags | EACH)?;
        }
        Ok(())
    }

    /// Has the processor go to the code's own handler of [`STEP`], for the `reasons` that the platform told, as if
    /// nothing had been told here.
    fn goes_to_its_step(&mut self, at: u64, flags: u64, reasons: u64) -> Result<bool> {
        let reasons = match reasons & REASONS {
            0 if flags & EACH != 0 => OF_EACH,
            reasons => reasons,
        };
        // Those of its breakpoints are of this one alone, and the others stay until the code takes them away.
        let before = self.word(WHvX64RegisterDr6)? & !0xF;
        self.set_word(WHvX64RegisterDr6, before | reasons)?;
        let fault = Fault {
            vector: STEP,
            code: 0,
            address: 0,
            at,
        };
        self.go_on_to(&fault, false)
    }

    /// Has the run tell of instructions again if it does not, though it is to: an interrupt may give the processor
    /// to other code, which has flags of its own, and what comes back may have been put away without that one.
    ///
    /// Whoever handles an interrupt or a fault is left alone. It is on another stack, or further down on this one
    /// than the code that was told of.
    fn find_again(&mut self, stood: &WHV_VP_EXIT_CONTEXT) -> Result<()> {
        /// No stack of a kernel is longer.
        const LONGEST: u64 = 0x2_0000;
        if !self.steps || stood.Rflags & EACH != 0 {
            return Ok(());
        }
        let seen = self.seen.get();
        let stack = self.word(WHvX64RegisterRsp)?;
        if (seen..seen.saturating_add(LONGEST)).contains(&stack) {
            self.counts.lost += 1;
            self.set_word(WHvX64RegisterRflags, stood.Rflags | EACH)?;
        }
        Ok(())
    }

    /// Takes back what the code had for one instruction.
    fn close(&mut self) -> Result<()> {
        while let Some(page) = self.open.pop() {
            self.unmap(page, PAGE)?;
        }
        Ok(())
    }

    pub fn run(&mut self) -> Result<Left> {
        // A read that nobody answered reads zeros, and a write goes by.
        match std::mem::replace(&mut self.asked, Asked::Nothing) {
            Asked::Nothing | Asked::WroteRegister { .. } => {}
            asked => {
                self.asked = asked;
                self.give(0)?;
            }
        }
        loop {
            let mut context = WHV_RUN_VP_EXIT_CONTEXT::default();
            // SAFETY: the buffer is the exit context the call fills, of the size given.
            check("WHvRunVirtualProcessor", unsafe {
                WHvRunVirtualProcessor(
                    self.partition.0,
                    0,
                    (&raw mut context).cast(),
                    size_of::<WHV_RUN_VP_EXIT_CONTEXT>() as u32,
                )
            })?;
            if self.all || !self.looked_at.is_empty() {
                // What is done here for one instruction takes longer than the code's timer does, which would
                // interrupt it again and again before it did any. The next run has the time go on.
                // SAFETY: the call takes the handle, and the one processor is not running.
                check("WHvSuspendPartitionTime", unsafe {
                    WHvSuspendPartitionTime(self.partition.0)
                })?;
            }
            let at = context.VpContext.Rip;
            // The low four bits are the length of the instruction that left.
            let next = at.wrapping_add(u64::from(context.VpContext._bitfield & 0xF));
            let is_step = context.ExitReason == WHvRunVpExitReasonException
                // SAFETY: that is what the reason has.
                && unsafe { context.Anonymous.VpException.ExceptionType } == STEP;
            if !is_step {
                self.find_again(&context.VpContext)?;
            }
            match context.ExitReason {
                WHvRunVpExitReasonX64Cpuid => self.counts.cpuid += 1,
                WHvRunVpExitReasonMemoryAccess => self.counts.memory += 1,
                WHvRunVpExitReasonX64IoPortAccess => self.counts.ports += 1,
                WHvRunVpExitReasonX64MsrAccess => self.counts.registers += 1,
                _ => {}
            }
            // SAFETY: each arm reads the member of the union its exit reason fills, and any bits are a
            // value of the numbers in it.
            unsafe {
                match context.ExitReason {
                    WHvRunVpExitReasonX64Cpuid => {
                        let asked = &context.Anonymous.CpuidAccess;
                        let (leaf, subleaf) = (asked.Rax as u32, asked.Rcx as u32);
                        let mut values = match leaf {
                            // Its caches and how fast it is are the host's.
                            2 | 4 | 0x15 | 0x16 => host_cpuid(leaf, subleaf),
                            leaf if HYPERVISORS.contains(&leaf) => self.beyond(subleaf)?,
                            // What it can do is what the platform has registers for here, which it says
                            // itself. The host's own processor has more.
                            _ => [
                                asked.DefaultResultRax,
                                asked.DefaultResultRbx,
                                asked.DefaultResultRcx,
                                asked.DefaultResultRdx,
                            ]
                            .map(|word| word as u32),
                        };
                        // Its counter is the host's own, from another beginning, and the code never goes
                        // to another computer. So it runs as evenly as the host's, which the platform does
                        // not say.
                        const POWER: u32 = 0x8000_0007;
                        const EVEN: u32 = 1 << 8;
                        if leaf == POWER {
                            values[3] |= host_cpuid(leaf, subleaf)[3] & EVEN;
                        }
                        let on = self.word(WHvX64RegisterCr4)?;
                        let [eax, ebx, ecx, edx] = described(leaf, subleaf, values, on);
                        self.set_word(WHvX64RegisterRax, eax.into())?;
                        self.set_word(WHvX64RegisterRbx, ebx.into())?;
                        self.set_word(WHvX64RegisterRcx, ecx.into())?;
                        self.set_word(WHvX64RegisterRdx, edx.into())?;
                        self.set_word(WHvX64RegisterRip, next)?;
                    }
                    WHvRunVpExitReasonMemoryAccess => {
                        let access = &context.Anonymous.MemoryAccess;
                        // The low two bits say what it was: read, write or run.
                        let write = access.AccessInfo.AsUINT32 & 3 == 1;
                        let (from, at) = (at, access.Gpa);
                        let page = at - at % PAGE;
                        let device = self.registers.as_mut();
                        if let Some((page, registers, emulator)) =
                            device.filter(|(device, ..)| *device == page)
                        {
                            let with = Emulated {
                                partition: self.partition.0,
                                pool: self.pool,
                                page: *page,
                                registers,
                            };
                            if emulator.does(with, &context.VpContext, access)? {
                                continue;
                            }
                            return Ok(Left::Broken(format!(
                                "the code at {from:#x} uses a device's registers in a way that is not known here"
                            )));
                        }
                        let is_looked_at = match self.all {
                            true => page < self.pool.len(),
                            false => self.looked_at.contains(&page),
                        };
                        if is_looked_at && !self.open.contains(&page) {
                            // One that the pool never gave yet.
                            self.bring(page)?;
                            self.map(page, PAGE)?;
                            self.open.push(page);
                            self.tell_of_next(&context.VpContext)?;
                            let info = access.AccessInfo.AsUINT32;
                            return Ok(Left::Touch {
                                at,
                                write,
                                from,
                                runs: info & 3 == 2,
                                // The bit that says whether it is there.
                                address: (info & 1 << 3 != 0).then_some(access.Gva),
                            });
                        }
                        if !self.bring(at)? {
                            return Ok(Left::Missing { at, write });
                        }
                    }
                    WHvRunVpExitReasonX64IoPortAccess => {
                        let access = &context.Anonymous.IoPortAccess;
                        // Whether it writes, three bits of how many bytes, and whether it goes through
                        // memory.
                        let info = access.AccessInfo.AsUINT32;
                        let (port, len) = (access.PortNumber, (info >> 1 & 7) as u8);
                        if info >> 4 & 1 != 0 {
                            return Ok(Left::Broken(format!(
                                "a string of port {port:#x}, of which no device is there"
                            )));
                        }
                        let rax = access.Rax;
                        if info & 1 != 0 {
                            self.set_word(WHvX64RegisterRip, next)?;
                            let value = (rax & mask(len)) as u32;
                            return Ok(Left::PortWrite { port, len, value });
                        }
                        self.asked = Asked::Port { len, rax, next };
                        return Ok(Left::PortRead { port, len });
                    }
                    WHvRunVpExitReasonX64MsrAccess => {
                        let access = &context.Anonymous.MsrAccess;
                        let number = access.MsrNumber;
                        if access.AccessInfo.AsUINT32 & 1 == 0 {
                            self.asked = Asked::ReadRegister { next };
                            return Ok(Left::RegisterRead { number });
                        }
                        self.set_word(WHvX64RegisterRip, next)?;
                        self.asked = Asked::WroteRegister { at };
                        let value = access.Rdx << 32 | access.Rax & mask(4);
                        return Ok(Left::RegisterWrite { number, value });
                    }
                    // Only a compartment that is watched leaves for one.
                    WHvRunVpExitReasonException if is_step => {
                        // The code may have loaded flags of its own.
                        let flags = context.VpContext.Rflags;
                        self.close()?;
                        if !self.steps {
                            let was_asked = std::mem::take(&mut self.one);
                            if was_asked && !self.its_own {
                                self.set_word(WHvX64RegisterRflags, flags & !EACH)?;
                            } else {
                                // A kernel that looks at itself has `syscall` tell of the first instruction that it leads
                                // to. Without that it would go on there as if a program had called it.
                                let reasons = context.Anonymous.VpException.ExceptionParameter;
                                if !self.goes_to_its_step(at, flags, reasons)? {
                                    return Ok(Left::Broken(NO_WAY.into()));
                                }
                            }
                            if was_asked && self.all {
                                return Ok(Left::Step { at });
                            }
                            continue;
                        }
                        self.tell_of_next(&context.VpContext)?;
                        return Ok(Left::Step { at });
                    }
                    WHvRunVpExitReasonException => {
                        self.close()?;
                        let told = &context.Anonymous.VpException;
                        let fault = Fault {
                            vector: told.ExceptionType,
                            code: told.ErrorCode,
                            // Only a page fault is at an address.
                            address: match told.ExceptionType {
                                PAGE_FAULT => told.ExceptionParameter,
                                _ => 0,
                            },
                            at,
                        };
                        // The lowest bit says that it brings a code.
                        let has_code = told.ExceptionInfo.AsUINT32 & 1 != 0;
                        self.counts.faults += 1;
                        if !self.go_on_to(&fault, has_code)? {
                            return Ok(Left::Broken(NO_WAY.into()));
                        }
                        return Ok(Left::Fault(fault));
                    }
                    WHvRunVpExitReasonX64Halt => return Ok(Left::Halted),
                    WHvRunVpExitReasonCanceled => return Ok(Left::Interrupted),
                    WHvRunVpExitReasonUnrecoverableException => {
                        return Ok(Left::Broken(NO_WAY.into()))
                    }
                    other => {
                        return Ok(Left::Broken(format!("the host's platform says {other:#x}")))
                    }
                }
            }
        }
    }

    /// Has the processor go to the code's own handler of `fault`, as if nothing had been told. `false` when a
    /// processor stops for good instead. The platform would see to that itself, but not for a fault that
    /// was told of: it is as new to it as the first.
    fn go_on_to(&mut self, fault: &Fault, has_code: bool) -> Result<bool> {
        if fault.vector == PAGE_FAULT {
            self.set_word(WHvX64RegisterCr2, fault.address)?;
        }
        let stack = self.word(WHvX64RegisterRsp)?;
        let first = match self.sent.take() {
            Some(sent) if (sent.at, sent.stack) == (fault.at, stack) => {
                let way = self.way(sent.vector, stack)?;
                is_on_way(fault, &way).then_some(sent.vector)
            }
            _ => None,
        };
        let (vector, code) = match first.map_or(Then::Goes, |first| then(first, fault.vector)) {
            Then::Goes => (fault.vector, has_code.then_some(fault.code)),
            Then::Doubles => (DOUBLE_FAULT, Some(0)),
            Then::Stops => return Ok(false),
        };
        self.sent = Some(Sent {
            vector,
            at: fault.at,
            stack,
        });
        let mut waits = 1 | 3 << 1 | u64::from(vector) << 16;
        if let Some(code) = code {
            waits |= 1 << 4 | u64::from(code) << 32;
        }
        self.set_word(WHvRegisterPendingInterruption, waits)?;
        Ok(true)
    }

    /// The way to the handler of `vector` for code whose stack is at `stack`.
    fn way(&self, vector: u8, stack: u64) -> Result<Way> {
        let mut held: [Aligned; 4] =
            std::array::from_fn(|_| Aligned(WHV_REGISTER_VALUE::default()));
        let names = [
            WHvX64RegisterIdtr,
            WHvX64RegisterGdtr,
            WHvX64RegisterTr,
            WHvX64RegisterCs,
        ];
        for (name, held) in names.iter().zip(&mut held) {
            // SAFETY: one name and one value, as the call is told.
            check("WHvGetVirtualProcessorRegisters", unsafe {
                WHvGetVirtualProcessorRegisters(self.partition.0, 0, name, 1, &mut held.0)
            })?;
        }
        // SAFETY: the first two are tables and the others segments, and any bits are a value of either.
        let (gates, segments, task, code) = unsafe {
            (
                held[0].0.Table,
                held[1].0.Table,
                held[2].0.Segment,
                held[3].0.Segment,
            )
        };
        let gate = gates.Base.wrapping_add(u64::from(vector) * 16);
        // The gate may name one of seven stacks that the state segment has. Without one it is the same
        // stack, or the first of the state segment for a program's code.
        const FIRST: u64 = 4;
        const NAMED: u64 = 36;
        let named = self.held_at(gate).map_or(0, |gate| gate >> 32 & 7);
        let from = match named {
            0 if code.Selector & 3 == 0 => None,
            0 => Some(FIRST),
            named => Some(NAMED + (named - 1) * 8),
        };
        let stack = match from {
            Some(from) => self.held_at(task.Base.wrapping_add(from)).unwrap_or(0),
            None => stack,
        };
        Ok(Way {
            vector,
            gate,
            segments: Table {
                base: segments.Base,
                limit: segments.Limit,
            },
            task: Table {
                base: task.Base,
                limit: task.Limit.min(u16::MAX.into()) as u16,
            },
            stack,
        })
    }

    /// The word at the code's address `at`. `None` where nothing is.
    fn held_at(&self, at: u64) -> Option<u64> {
        let mut word = [0; 8];
        // It may go from one page to the next.
        for (index, into) in word.iter_mut().enumerate() {
            let mut result = WHV_TRANSLATE_GVA_RESULT::default();
            let mut place = 0;
            // SAFETY: room for both answers.
            let code = unsafe {
                WHvTranslateGva(
                    self.partition.0,
                    0,
                    at.wrapping_add(index as u64),
                    WHvTranslateGvaFlagValidateRead | WHvTranslateGvaFlagPrivilegeExempt,
                    &mut result,
                    &mut place,
                )
            };
            if code < 0 || result.ResultCode != WHvTranslateGvaResultSuccess {
                return None;
            }
            let mut byte = [0];
            self.pool.commit(place, 1).ok()?;
            self.pool.read(place, &mut byte).ok()?;
            *into = byte[0];
        }
        Some(u64::from_le_bytes(word))
    }

    pub fn give(&mut self, value: u64) -> Result<()> {
        match std::mem::replace(&mut self.asked, Asked::Nothing) {
            Asked::Port { len, rax, next } => {
                // Four bytes clear the upper half of the register, and fewer leave the rest.
                let kept = if len == 4 { 0 } else { rax & !mask(len) };
                self.set_word(WHvX64RegisterRax, kept | value & mask(len))?;
                self.set_word(WHvX64RegisterRip, next)
            }
            Asked::ReadRegister { next } => {
                self.set_word(WHvX64RegisterRax, value & mask(4))?;
                self.set_word(WHvX64RegisterRdx, value >> 32)?;
                self.set_word(WHvX64RegisterRip, next)
            }
            _ => Err(nothing_asked()),
        }
    }

    pub fn refuse(&mut self) -> Result<()> {
        match std::mem::replace(&mut self.asked, Asked::Nothing) {
            // The code stands at the instruction still.
            Asked::ReadRegister { .. } => {}
            Asked::WroteRegister { at } => self.set_word(WHvX64RegisterRip, at)?,
            _ => return Err(nothing_asked()),
        }
        self.sent = Some(Sent {
            vector: PROTECTION,
            at: self.word(WHvX64RegisterRip)?,
            stack: self.word(WHvX64RegisterRsp)?,
        });
        self.set_word(WHvRegisterPendingInterruption, REFUSED)
    }

    pub fn standing(&self) -> Result<Standing> {
        let mut code = Aligned(WHV_REGISTER_VALUE::default());
        // SAFETY: one name and one value, as the call is told, and any bits are a segment.
        let selector = unsafe {
            check(
                "WHvGetVirtualProcessorRegisters",
                WHvGetVirtualProcessorRegisters(
                    self.partition.0,
                    0,
                    &WHvX64RegisterCs,
                    1,
                    &mut code.0,
                ),
            )?;
            code.0.Segment.Selector
        };
        let stack = self.word(WHvX64RegisterRsp)?;
        self.seen.set(stack);
        Ok(Standing {
            at: self.word(WHvX64RegisterRip)?,
            stack,
            flags: self.word(WHvX64RegisterRflags)?,
            result: self.word(WHvX64RegisterRax)?,
            given: [
                self.word(WHvX64RegisterRcx)?,
                self.word(WHvX64RegisterRdx)?,
                self.word(WHvX64RegisterR8)?,
                self.word(WHvX64RegisterR9)?,
            ],
            kept: [
                self.word(WHvX64RegisterRbx)?,
                self.word(WHvX64RegisterRbp)?,
                self.word(WHvX64RegisterRsi)?,
                self.word(WHvX64RegisterRdi)?,
                self.word(WHvX64RegisterR12)?,
                self.word(WHvX64RegisterR13)?,
                self.word(WHvX64RegisterR14)?,
                self.word(WHvX64RegisterR15)?,
            ],
            tables: self.word(WHvX64RegisterCr3)?,
            modes: self.word(WHvX64RegisterEfer)?,
            fault: self.word(WHvX64RegisterCr2)?,
            program: selector & 3 != 0,
        })
    }
}

/// The lowest `len` bytes of a word.
fn mask(len: u8) -> u64 {
    match len {
        8.. => u64::MAX,
        _ => (1 << (8 * u32::from(len))) - 1,
    }
}

fn nothing_asked() -> Error {
    Error::other("the code asked for nothing that could be answered so")
}

#[cfg(test)]
mod tests {
    use super::*;

    const CODE: u64 = 0x1000;
    const DATA: u64 = 0x2000;

    /// One way to take memory from a processor that runs, and what the processor leaves for then.
    struct Way {
        name: &'static str,
        take: fn(&mut Bare<'_>) -> Result<()>,
    }

    /// Runs until the processor leaves for something: the page that it has not, or `None` when it wrote to its port.
    fn leaves(bare: &Bare<'_>) -> Result<Option<u64>> {
        let mut context = WHV_RUN_VP_EXIT_CONTEXT::default();
        // SAFETY: the buffer is the exit context the call fills, of the size given.
        check("WHvRunVirtualProcessor", unsafe {
            WHvRunVirtualProcessor(
                bare.partition.0,
                0,
                (&raw mut context).cast(),
                size_of::<WHV_RUN_VP_EXIT_CONTEXT>() as u32,
            )
        })?;
        let next = context.VpContext.Rip + u64::from(context.VpContext._bitfield & 0xF);
        // SAFETY: each arm reads what its reason has.
        unsafe {
            match context.ExitReason {
                WHvRunVpExitReasonMemoryAccess => {
                    let at = context.Anonymous.MemoryAccess.Gpa;
                    Ok(Some(at - at % PAGE))
                }
                WHvRunVpExitReasonX64IoPortAccess => {
                    bare.set_word(WHvX64RegisterRip, next)?;
                    Ok(None)
                }
                WHvRunVpExitReasonException => {
                    let flags = context.VpContext.Rflags;
                    bare.set_word(WHvX64RegisterRflags, flags & !EACH)?;
                    leaves(bare)
                }
                other => panic!("it left for {other:#x} at {:#x}", context.VpContext.Rip),
            }
        }
    }

    /// A kernel gives itself the flag that has the processor tell of its next instruction, and calls itself as a program
    /// does: its own handler is told of where the call leads. A run that is watched has the handler told too, also while
    /// a page is looked at, and what is asked for here alone comes to no handler.
    #[test]
    #[ignore = "needs a hypervisor of the host's"]
    fn x_nfr7_a_step_that_the_code_asks_for_itself_comes_to_its_own_handler() {
        use crate::x86_64::Segment;
        const LEADS: u64 = 0x1100;
        const HANDLER: u64 = 0x1200;
        const TABLES: u64 = 0x5000;
        const SEGMENTS: u64 = 0x8000;
        const TASK: u64 = 0x8800;
        const GATES: u64 = 0x9000;
        const STACK: u64 = 0xB000;
        const TASK_LEN: u16 = 104;
        let pool = Pool::create(1 << 20).unwrap();
        pool.commit(0, 1 << 20).unwrap();
        let word = |at: u64, word: u64| pool.write(at, &word.to_le_bytes()).unwrap();
        // Each address is that of the memory.
        word(TABLES, (TABLES + PAGE) | 3);
        word(TABLES + PAGE, (TABLES + 2 * PAGE) | 3);
        word(TABLES + 2 * PAGE, 0x83);
        word(SEGMENTS + 0x10, 0x0020_9B00_0000_0000);
        word(SEGMENTS + 0x18, 0x00CF_9300_0000_FFFF);
        word(
            SEGMENTS + 0x20,
            u64::from(TASK_LEN - 1) | TASK << 16 | 0x89 << 40,
        );
        // A gate for the kernel's code, which nothing keeps off.
        word(
            GATES + 16 * u64::from(STEP),
            HANDLER | 0x10 << 16 | 0x8E00 << 32,
        );
        // mov al, [DATA]; out 0x82, al; pushfq; or word [rsp], 0x100; popfq; syscall; hlt
        let code = [
            0x8A, 0x04, 0x25, 0x00, 0x20, 0x00, 0x00, 0xE6, 0x82, 0x9C, 0x66, 0x81, 0x0C, 0x24,
            0x00, 0x01, 0x9D, 0x0F, 0x05, 0xF4,
        ];
        pool.write(CODE, &code).unwrap();
        // nop; out 0x81, al; hlt
        pool.write(LEADS, &[0x90, 0xE6, 0x81, 0xF4]).unwrap();
        // out 0x80, al; hlt
        pool.write(HANDLER, &[0xE6, 0x80, 0xF4]).unwrap();
        let value = |reg, word| (reg, Value::Word(word));
        let segment = |selector, attributes| {
            Value::Segment(Segment {
                selector,
                attributes,
            })
        };
        let table = |base, limit| Table { base, limit };
        let start = Start {
            registers: vec![
                value(Reg::Cr3, TABLES),
                value(Reg::Cr0, 0x8005_0033),
                value(Reg::Cr4, 0x620),
                value(Reg::Efer, 1 | 1 << 8 | 1 << 10 | 1 << 11),
                (Reg::Cs, segment(0x10, 0xA09B)),
                (Reg::Ss, segment(0x18, 0xC093)),
                value(Reg::Rflags, 2),
                value(Reg::Rip, CODE),
                value(Reg::Rsp, STACK),
            ],
            segments: table(SEGMENTS, 0x2F),
            gates: table(GATES, 256 * 16 - 1),
            task: (0x20, table(TASK, TASK_LEN - 1)),
        };
        for looks in [false, true] {
            let mut bare = Bare::new(&pool, Some(false)).unwrap();
            bare.start(&start).unwrap();
            // Its calls lead to that code with every flag but this one taken away that a kernel's take.
            bare.set_word(WHvX64RegisterStar, 0x10 << 32).unwrap();
            bare.set_word(WHvX64RegisterLstar, LEADS).unwrap();
            bare.set_word(WHvX64RegisterSfmask, 0x4600).unwrap();
            let leaves = |bare: &mut Bare<'_>| match bare.run().unwrap() {
                Left::PortWrite { port, .. } => port,
                left => panic!("it left for {left:?}, at {:?}", bare.standing().unwrap()),
            };
            if looks {
                bare.look_at(&[(DATA, 1)]).unwrap();
                assert!(matches!(bare.run().unwrap(), Left::Touch { at: DATA, .. }));
            }
            assert_eq!(leaves(&mut bare), 0x82, "looks: {looks}");
            assert_eq!(leaves(&mut bare), 0x80, "looks: {looks}");
            let mut frame = [0; 24];
            let stack = bare.standing().unwrap().stack;
            pool.read(stack, &mut frame).unwrap();
            let on_stack = |at: usize| u64::from_le_bytes(frame[at * 8..][..8].try_into().unwrap());
            assert!((LEADS..=LEADS + 1).contains(&on_stack(0)));
            assert_ne!(on_stack(2) & EACH, 0, "the flag is still the code's");
            assert_ne!(bare.word(WHvX64RegisterDr6).unwrap() & OF_EACH, 0);
        }
    }

    /// The processors of some hosts were seen to go on using memory that was taken from them, where the host is a virtual
    /// machine itself. This says which ways of taking it are right on the computer that it runs on.
    #[test]
    #[ignore = "needs a hypervisor of the host's"]
    fn x_nfr7_memory_that_is_taken_is_gone_for_a_processor_that_runs() {
        const ROUNDS: usize = 50;
        let ways = [
            Way {
                name: "a page",
                take: |bare| bare.unmap(DATA, PAGE),
            },
            Way {
                name: "the page of the code",
                take: |bare| bare.unmap(CODE, PAGE),
            },
            Way {
                name: "a whole piece",
                take: |bare| bare.unmap(0, VIEW),
            },
            Way {
                name: "a whole piece, page by page",
                take: |bare| (0..VIEW / PAGE).try_for_each(|page| bare.unmap(page * PAGE, PAGE)),
            },
            Way {
                name: "a whole piece, twice",
                take: |bare| bare.unmap(0, VIEW).and_then(|()| bare.unmap(0, VIEW)),
            },
            Way {
                name: "a whole piece, with the time standing still",
                take: |bare| {
                    // SAFETY: the call takes the handle, and the one processor is not running.
                    check("WHvSuspendPartitionTime", unsafe {
                        WHvSuspendPartitionTime(bare.partition.0)
                    })?;
                    bare.unmap(0, VIEW)
                },
            },
            Way {
                name: "a whole piece behind a page of it that was given again",
                take: |bare| {
                    bare.unmap(CODE, PAGE)?;
                    assert_eq!(leaves(bare)?, Some(CODE));
                    bare.map(CODE, PAGE)?;
                    bare.unmap(0, VIEW)
                },
            },
            Way {
                name: "the same, and the next instruction is told of",
                take: |bare| {
                    bare.unmap(CODE, PAGE)?;
                    assert_eq!(leaves(bare)?, Some(CODE));
                    bare.map(CODE, PAGE)?;
                    let flags = bare.word(WHvX64RegisterRflags)?;
                    bare.set_word(WHvX64RegisterRflags, flags | EACH)?;
                    bare.unmap(0, VIEW)
                },
            },
        ];
        let name = [0x8000_0002u32, 0x8000_0003, 0x8000_0004].map(|leaf| host_cpuid(leaf, 0));
        let name = name.into_iter().flatten().flat_map(u32::to_le_bytes);
        println!("{}", String::from_utf8_lossy(&name.collect::<Vec<u8>>()));

        let pool = Pool::create(1 << 20).unwrap();
        pool.commit(0, VIEW).unwrap();
        // As a processor is after it was turned on, with addresses of 16 bits that are those of the memory:
        // `mov al, [DATA]`, `out 0x80, al`, and again.
        let code = [0xA0, 0x00, 0x20, 0xE6, 0x80, 0xEB, 0xF9];
        pool.write(CODE, &code).unwrap();
        let mut wrong = 0;
        for way in ways {
            let mut bare = Bare::new(&pool, Some(false)).unwrap();
            bare.map(0, VIEW).unwrap();
            let code = WHV_REGISTER_VALUE {
                Segment: WHV_X64_SEGMENT_REGISTER {
                    Base: 0,
                    Limit: 0xFFFF,
                    Selector: 0,
                    Anonymous: WHV_X64_SEGMENT_REGISTER_0 { Attributes: 0x9B },
                },
            };
            bare.set(WHvX64RegisterCs, code).unwrap();
            bare.set_word(WHvX64RegisterRip, CODE).unwrap();
            let mut stale = 0;
            for _ in 0..ROUNDS {
                assert_eq!(leaves(&bare).unwrap(), None);
                (way.take)(&mut bare).unwrap();
                match leaves(&bare).unwrap() {
                    Some(_) => {
                        bare.map(0, VIEW).unwrap();
                        assert_eq!(leaves(&bare).unwrap(), None);
                    }
                    // It read what it no longer had, by code that it no longer had.
                    None => {
                        stale += 1;
                        bare.map(0, VIEW).unwrap();
                    }
                }
            }
            println!("{}: {stale} of {ROUNDS} times it was still there", way.name);
            wrong += stale;
        }
        assert_eq!(wrong, 0);
    }
}
