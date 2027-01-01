//! A compartment on Windows: a partition of the Windows Hypervisor Platform. What a partition
//! and its processors are for, and when they come and go, is the same on every host
//! ([`crate::partition`]); this file holds the platform's calls.

// The platform's constants keep the names its headers give them.
#![allow(non_upper_case_globals)]

use crate::counter::{host as counter, Unsure};
use crate::host_calls::{self, Kind};
use crate::packed::{bytes_of, bytes_of_mut, Packed};
use crate::partition::{self, Ran};
use crate::steps::Steps;
use crate::x86_64::{Left, Reg, Value, TOP_TABLE, X64};
use crate::{Error, SyscallTrap};
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU16, AtomicU32, Ordering};
use std::sync::{Mutex, OnceLock};
use windows_sys::Win32::System::Hypervisor::*;
use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleA, GetProcAddress};

fn check(call: &'static str, code: i32) -> Result<(), Error> {
    if code < 0 {
        Err(Error { call, code })
    } else {
        Ok(())
    }
}

/// The most virtual processors Windows gives a partition. A partition's processor count is
/// fixed before it is set up, and the 241st processor is refused with 0xC035000E whatever the
/// count says (measured on Windows 11 build 26300).
const MOST: u32 = 240;

const INVALID_OPCODE: u64 = 6;
/// The bit of an exit's execution state that says that the processor has an exception yet to go to the
/// handler of.
const INTERRUPTION_PENDING: u16 = 1 << 6;

/// The last ways out of a thread and where the host took it, for when it ends with an exception that
/// nobody can explain, in a build that counts.
#[cfg(feature = "counts")]
pub(crate) mod trace {
    use std::cell::Cell;

    /// One of them, as numbers in the order that [`said`] names.
    #[derive(Clone, Copy)]
    pub(super) enum Step {
        None,
        /// The processor, the reason, the execution state, where the code was, and its selector.
        Left(u32, i32, u16, u64, u16),
        /// What a memory access was: its kind, and the address in the compartment and in the process.
        Memory(u32, u64, u64),
        /// The code was to go on in ring 0: the processor, the address, and what
        /// waited then: the interruption, the event in two halves, the processor's activity and what
        /// interrupts wait for. Then what waited after that.
        Taken(u32, u64, [u64; 5], [u64; 5]),
    }

    const STEPS: usize = 32;
    thread_local! {
        static LAST: Cell<([Step; STEPS], usize)> = const { Cell::new(([Step::None; STEPS], 0)) };
    }

    pub(super) fn note(step: Step) {
        let (mut last, count) = LAST.get();
        last[count % STEPS] = step;
        LAST.set((last, count + 1));
    }

    /// The calling thread's, the oldest first.
    pub(crate) fn said() -> String {
        let (last, count) = LAST.get();
        let lines = (0..STEPS).filter_map(|at| match last[(count + at) % STEPS] {
            Step::None => None,
            Step::Left(index, reason, state, at, selector) => Some(format!(
                "  processor {index} left for {reason:#x} at {at:#x}, selector {selector:#x}, execution \
                 state {state:#x}\n"
            )),
            Step::Memory(kind, inside, address) => Some(format!(
                "    memory access {kind:#x} at {inside:#x}, address {address:#x}\n"
            )),
            Step::Taken(index, to, was, is) => Some(format!(
                "  processor {index} taken to {to:#x}: interruption, event, activity and interrupt state \
                 were {was:x?} and are {is:x?}\n"
            )),
        });
        lines.collect()
    }
}
/// The processor's exceptions, vectors 0 to 31, without the non-maskable interrupt (2).
const EXCEPTIONS: u64 = 0xFFFF_FFFB;
const E_NOTIMPL: i32 = 0x8000_4001u32 as i32;
const WHV_E_INSUFFICIENT_BUFFER: i32 = 0x8037_0301u32 as i32;

/// The bit of CR4 by which the processor keeps what it looked up under the number that is in the low bits of
/// CR3, and the one whose every change has it forget all that it looked up.
const NUMBERS: u64 = 1 << 17;
const GLOBAL: u64 = 1 << 7;
/// Where the address of the tables begins in CR3, and the bit of what CR3 is given that has the processor keep
/// what it looked up under the new number. It is not in CR3 itself.
const TABLES: u64 = !0xFFF;
const KEEPS: u64 = 1 << 63;
/// How many pairs of numbers there are: one for the process's tables, and one for the guest kernel's.
const PAIRS: u16 = 1 << 11;

/// Whether the hypervisor refused [`NUMBERS`] although it has them.
static REFUSED: AtomicBool = AtomicBool::new(false);

/// Whether the hypervisor gives a partition numbers for its address spaces (PCID).
fn has_numbers() -> bool {
    const PCID_SUPPORT: u64 = 1 << 18;
    static HAS: OnceLock<bool> = OnceLock::new();
    *HAS.get_or_init(|| {
        let mut features = 0u64;
        let mut written = 0u32;
        // SAFETY: the buffer is the eight bytes the capability takes.
        let code = unsafe {
            WHvGetCapability(
                WHvCapabilityCodeProcessorFeatures,
                (&raw mut features).cast(),
                size_of::<u64>() as u32,
                &mut written,
            )
        };
        code >= 0 && features & PCID_SUPPORT != 0
    })
}

/// The controls of a processor that a partition has only when it asks for them by name: what keeps ring 3
/// from choosing where ring 0 branches to, with its other thread's (IBRS, STIBP), what makes the processor
/// forget all of that (IBPB), what has loads wait for the stores before them (SSBD), and whether the first
/// may stay on. In the platform's `WHV_X64_PROCESSOR_FEATURES`.
const IBRS: u64 = 1 << 44;
const STIBP: u64 = 1 << 45;
const IBPB: u64 = 1 << 46;
const SSBD: u64 = 1 << 48;
const IBRS_ALL: u64 = 1 << 52;
const CONTROLS: u64 = IBRS | STIBP | IBPB | SSBD | IBRS_ALL;

/// The processor's features as the platform takes them, in two words.
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Features {
    words: u32,
    reserved: u32,
    features: [u64; 2],
}

/// Which of [`CONTROLS`] this computer's hypervisor has for a partition.
fn controls() -> u64 {
    static HAS: OnceLock<u64> = OnceLock::new();
    *HAS.get_or_init(|| {
        let mut has = Features::default();
        let mut written = 0u32;
        // SAFETY: the buffer is as long as the call is told.
        let code = unsafe {
            WHvGetCapability(
                WHvCapabilityCodeProcessorFeaturesBanks,
                (&raw mut has).cast(),
                size_of::<Features>() as u32,
                &mut written,
            )
        };
        if code < 0 {
            0
        } else {
            has.features[0] & CONTROLS
        }
    })
}

/// What SPEC_CTRL has on each processor of a partition for as long as there is one: the control that may
/// stay on while a program runs, and the one that keeps the core's other thread out. Where the first may not
/// stay on, the way into the kernel turns it on ([`crate::defences::Way::KeepsApart`]).
fn stays_on(controls: u64) -> u64 {
    u64::from(controls & (IBRS | IBRS_ALL) == IBRS | IBRS_ALL)
        | u64::from(controls & STIBP != 0) << 1
}

/// What this computer's processors need of the kernel's code in a compartment.
pub fn defences() -> crate::defences::Defences {
    static NEEDED: OnceLock<crate::defences::Defences> = OnceLock::new();
    *NEEDED.get_or_init(|| {
        let has = controls();
        let keeps_apart = stays_on(has) & 1 != 0;
        crate::defences::Defences::here([keeps_apart, has & IBRS != 0])
    })
}

/// What CR3 holds for the page tables at `table` with the numbers of `pair`.
fn numbered(table: u64, pair: u16) -> u64 {
    let kernels = table & TABLES == crate::inside::TOP;
    table & TABLES | u64::from(pair) << 1 | u64::from(kernels)
}

/// A partition of the Windows Hypervisor Platform.
///
/// # What its processors remember of the page tables
///
/// A processor forgets what it looked up as it is given other page tables, and each call of a program's
/// changes them twice. So the process's tables and the guest kernel's have a number each, as the processor
/// allows, and it uses what it looked up under one only while it has that one. A program finds nothing of the
/// kernel's by that: it is under the other number, as it is in the other tables.
///
/// When a processor is to forget, both get numbers that it never had, so there is nothing to have it forget
/// and nobody has to know what the platform does as it sets CR3. Once all numbers were used the processor
/// forgets everything, by an instruction of its own.
pub struct Partition {
    handle: WHV_PARTITION_HANDLE,
    /// What the first processor whose counter could be told says of it, and the [`counter::epoch`] of
    /// then. The others say the same until the computer
    /// sleeps, since the processors of a partition have one offset. No word: that one's counter
    /// was written since, and each is looked at by itself.
    first: Mutex<Option<(u32, Option<u32>)>>,
    /// Whether a thread may be in the page tables of the guest's kernel, and not in the process's.
    inside: bool,
    /// Which of the [`PAIRS`] each processor has now. None where a processor has no numbers.
    pairs: Box<[AtomicU16]>,
    /// How many programs the partition had before, and at which of them each processor forgot what the one
    /// before had taught it of where code branches to. None where the hypervisor has no way to have it forget.
    programs: AtomicU32,
    forgot_at: Box<[AtomicU32]>,
    /// What making it took, in a build that says where the time goes.
    steps: Steps,
}

// SAFETY: the handle is the platform's, which any thread may use.
unsafe impl Send for Partition {}
// SAFETY: as above; the platform orders the calls on one handle itself.
unsafe impl Sync for Partition {}

impl Partition {
    unsafe fn property<T>(
        &self,
        code: WHV_PARTITION_PROPERTY_CODE,
        value: &T,
    ) -> Result<(), Error> {
        check(
            "WHvSetPartitionProperty",
            WHvSetPartitionProperty(
                self.handle,
                code,
                (value as *const T).cast(),
                size_of::<T>() as u32,
            ),
        )
    }

    /// Answers the code's `cpuid` with what this host processor tells a host program, and
    /// moves the code past the instruction. The thread that runs the code is the one asking,
    /// so the values that differ from processor to processor are those of the processor the
    /// code runs on.
    fn answer_cpuid(
        &self,
        index: u32,
        leaf: u32,
        subleaf: u32,
        at: &WHV_VP_EXIT_CONTEXT,
    ) -> Result<(), Error> {
        let [eax, ebx, ecx, edx] = crate::compartment::host_cpuid(leaf, subleaf);
        // The low four bits are the length of the instruction that left.
        let length = u64::from(at._bitfield & 0xF);
        partition::Hypervisor::set(
            self,
            index,
            &[
                (Reg::Rax, Value::Word(eax.into())),
                (Reg::Rbx, Value::Word(ebx.into())),
                (Reg::Rcx, Value::Word(ecx.into())),
                (Reg::Rdx, Value::Word(edx.into())),
                (Reg::Rip, Value::Word(at.Rip + length)),
            ],
        )
    }

    /// Has the time stamp count from the host's, and not from zero. Otherwise a process whose
    /// partition was made again would see it go back.
    ///
    /// It is set on the first processor, and the partition's time starts before there is a
    /// second: the hypervisor has each one that is made from then on count with the first. Set
    /// on each of them, they would differ by what the calls take.
    fn set_time_stamp(&self) -> Result<(), Error> {
        // SAFETY: the instruction reads a counter and nothing else.
        let now = unsafe { core::arch::x86_64::_rdtsc() };
        let value = Aligned(WHV_REGISTER_VALUE { Reg64: now });
        // SAFETY: one name and one value, as the call is told.
        check(
            "WHvSetVirtualProcessorRegisters",
            host_calls::of(Kind::Write, || unsafe {
                WHvSetVirtualProcessorRegisters(self.handle, 0, &WHvX64RegisterTsc, 1, &value.0)
            }),
        )?;
        // SAFETY: the call takes the partition's handle.
        check("WHvResumePartitionTime", unsafe {
            WHvResumePartitionTime(self.handle)
        })
    }

    /// What waits on processor `index` for its next run, as [`trace::Step::Taken`] has it. All ones for
    /// what cannot be read.
    #[cfg(feature = "counts")]
    fn waiting(&self, index: u32) -> [u64; 5] {
        let read = |name: WHV_REGISTER_NAME| {
            let mut value = Aligned(WHV_REGISTER_VALUE::default());
            // SAFETY: one name and one value, as the call is told, and any 16 bytes are both words.
            host_calls::of(Kind::Look, || unsafe {
                let code =
                    WHvGetVirtualProcessorRegisters(self.handle, index, &name, 1, &mut value.0);
                (code >= 0).then_some(value.0.Reg128.Anonymous)
            })
            .map_or([u64::MAX; 2], |words| [words.Low64, words.High64])
        };
        let [interruption, _] = read(WHvRegisterPendingInterruption);
        let event = read(WHvRegisterPendingEvent);
        let [activity, _] = read(WHvRegisterInternalActivityState);
        let [state, _] = read(WHvRegisterInterruptState);
        [interruption, event[0], event[1], activity, state]
    }

    /// The next code is that of another program than before: each processor forgets where the last one's
    /// branched to before it runs again. Nothing runs in the partition now.
    pub(crate) fn others_code_comes(&self) {
        self.programs.fetch_add(1, Ordering::Relaxed);
    }

    /// Has processor `index` do that, where it has not yet.
    fn forgets_branches(&self, index: u32) -> Result<(), Error> {
        let Some(forgot) = self.forgot_at.get(index as usize) else {
            return Ok(());
        };
        // Only the thread that has the processor comes here.
        let programs = self.programs.load(Ordering::Relaxed);
        if forgot.load(Ordering::Relaxed) == programs {
            return Ok(());
        }
        self.set_word(index, WHvX64RegisterPredCmd, 1)?;
        forgot.store(programs, Ordering::Relaxed);
        Ok(())
    }

    /// Sets one register that is a word.
    fn set_word(&self, index: u32, name: WHV_REGISTER_NAME, word: u64) -> Result<(), Error> {
        self.set_value(index, name, WHV_REGISTER_VALUE { Reg64: word })
    }

    /// Has processor `index` look up segments, handlers and its state where ring 0 has them, or nowhere. They
    /// are the same for every thread. A processor begins with a table of 64 KiB at address 0 for each, which
    /// is where a program has its memory.
    fn set_tables(&self, index: u32) -> Result<(), Error> {
        let table = |(base, limit)| WHV_REGISTER_VALUE {
            Table: WHV_X64_TABLE_REGISTER {
                Base: base,
                Limit: limit,
                ..Default::default()
            },
        };
        let segment = |limit, attributes| {
            let mut held = WHV_X64_SEGMENT_REGISTER {
                Limit: limit,
                ..Default::default()
            };
            held.Anonymous.Attributes = attributes;
            WHV_REGISTER_VALUE { Segment: held }
        };
        // Its last byte's place is 0, so that no entry is whole.
        const NONE: (u64, u16) = (0, 0);
        let (segments, gates) = match self.inside {
            true => (crate::door::SEGMENTS_REGISTER, crate::door::GATES_REGISTER),
            false => (NONE, NONE),
        };
        let all = [
            (WHvX64RegisterGdtr, table(segments)),
            (WHvX64RegisterIdtr, table(gates)),
            (WHvX64RegisterLdtr, segment(0, LOCAL_SEGMENTS)),
            // Where `sysenter` goes: without a segment it is an exception.
            (WHvX64RegisterSysenterCs, WHV_REGISTER_VALUE { Reg64: 0 }),
            // Each thread has its own where there is a kernel ([`Reg::Tr`]).
            (
                WHvX64RegisterTr,
                segment(crate::door::STATE_SEGMENT_LIMIT, STATE_SEGMENT),
            ),
        ];
        let names = all.map(|(name, _)| name);
        let mut values = Values::new();
        for (slot, (_, value)) in values.0.iter_mut().zip(all) {
            *slot = value;
        }
        // SAFETY: both arrays have as many entries as the call is told.
        check(
            "WHvSetVirtualProcessorRegisters",
            host_calls::of(Kind::Write, || unsafe {
                WHvSetVirtualProcessorRegisters(
                    self.handle,
                    index,
                    names.as_ptr(),
                    names.len() as u32,
                    values.0.as_ptr(),
                )
            }),
        )
    }

    fn set_value(
        &self,
        index: u32,
        name: WHV_REGISTER_NAME,
        value: WHV_REGISTER_VALUE,
    ) -> Result<(), Error> {
        let value = Aligned(value);
        // SAFETY: one name and one value, as the call is told.
        check(
            "WHvSetVirtualProcessorRegisters",
            host_calls::of(Kind::Write, || unsafe {
                WHvSetVirtualProcessorRegisters(self.handle, index, &name, 1, &value.0)
            }),
        )
    }

    /// The pair of numbers that processor `index` has, where it has any.
    fn pair(&self, index: u32) -> Option<&AtomicU16> {
        self.pairs
            .get(index as usize)
            .filter(|_| !REFUSED.load(Ordering::Relaxed))
    }

    /// `table` as CR3 of processor `index` holds it now.
    fn table(&self, index: u32, table: u64) -> u64 {
        match self.pair(index) {
            Some(pair) => numbered(table, pair.load(Ordering::Relaxed)),
            None => table,
        }
    }

    /// Gives processor `index` numbers that it had not since it last forgot everything. False when there are
    /// none left. The thread on it has them once CR3 has them.
    fn renumber(&self, index: u32) -> bool {
        let Some(pair) = self.pair(index) else {
            return true;
        };
        // Only the thread that has the processor comes here.
        let next = pair.load(Ordering::Relaxed) + 1;
        if next == PAIRS {
            return false;
        }
        pair.store(next, Ordering::Relaxed);
        true
    }

    /// Has processor `index` forget all it looked up, under any number. Or says where in the compartment it
    /// needs memory that is not attached.
    fn forgets_all(&self, index: u32) -> Result<Option<u64>, Error> {
        let kept = self.values(index)?;
        let cr4 = partition::Hypervisor::get(self, index, &[Reg::Cr4])?[0];
        partition::Hypervisor::set(
            self,
            index,
            &[
                (Reg::Rax, Value::Word(cr4 ^ GLOBAL)),
                (Reg::Rcx, Value::Word(cr4)),
                (Reg::Rip, Value::Word(crate::door::Doorway::get().forget)),
                (Reg::Rflags, Value::Word(crate::door::FLAGS_FIXED)),
                (Reg::Cs, Value::Segment(crate::x86_64::RING0_CODE)),
                (Reg::Ss, Value::Segment(crate::x86_64::RING0_DATA)),
            ],
        )?;
        let missing = self.until_halted(index)?;
        self.set_values(index, &kept)?;
        Ok(missing)
    }

    /// How many of [`REGISTERS`] make up a thread of this partition.
    fn kept(&self) -> u32 {
        REGISTERS.len() as u32 - if self.inside { 0 } else { ONLY_INSIDE }
    }

    /// The registers of processor `index` without its extended state.
    fn values(&self, index: u32) -> Result<Saved, Error> {
        let mut values = Saved([WHV_REGISTER_VALUE::default(); REGISTERS.len()]);
        // SAFETY: both arrays have as many entries as the call is told.
        check(
            "WHvGetVirtualProcessorRegisters",
            host_calls::of(Kind::Read, || unsafe {
                WHvGetVirtualProcessorRegisters(
                    self.handle,
                    index,
                    REGISTERS.as_ptr(),
                    self.kept(),
                    values.0.as_mut_ptr(),
                )
            }),
        )?;
        Ok(values)
    }

    fn set_values(&self, index: u32, values: &Saved) -> Result<(), Error> {
        let done = self.set_all(index, values);
        if done.is_ok() || self.pair(index).is_none() {
            return done;
        }
        // A processor takes numbers only once it has page tables of 64-bit code, and a hypervisor may look at
        // the registers one after the other.
        // SAFETY: both are registers of 64 bits.
        let [cr3, cr4] = [CR3_AT, CR4_AT].map(|at| unsafe { values.0[at].Reg64 });
        let mut plain = Saved(values.0);
        plain.0[CR3_AT].Reg64 = cr3 & TABLES;
        plain.0[CR4_AT].Reg64 = cr4 & !NUMBERS;
        self.set_all(index, &plain)?;
        self.set_word(index, WHvX64RegisterCr4, cr4)?;
        self.set_word(index, WHvX64RegisterCr3, cr3)
    }

    fn set_all(&self, index: u32, values: &Saved) -> Result<(), Error> {
        // SAFETY: both arrays have as many entries as the call is told.
        check(
            "WHvSetVirtualProcessorRegisters",
            host_calls::of(Kind::Write, || unsafe {
                WHvSetVirtualProcessorRegisters(
                    self.handle,
                    index,
                    REGISTERS.as_ptr(),
                    self.kept(),
                    values.0.as_ptr(),
                )
            }),
        )
    }

    /// Has `asks` ask the code of a line that processor `index` runs, for what its counter has more than
    /// the host's: it is given the line, and what runs the code. That runs on the processor in real mode,
    /// in a page at address 0, where a compartment has nothing: the thread whose registers are
    /// there finds them as they were, or, with the outer error, cannot go on.
    fn asked<T>(
        &self,
        index: u32,
        asks: impl FnOnce(&counter::Line, &mut dyn FnMut() -> Result<(), Error>) -> T,
    ) -> Result<T, Error> {
        let kept = self.values(index)?;
        let line = counter::Line::new();
        let at = (&raw const *line).cast_mut().cast();
        let len = size_of::<counter::Line>() as u64;
        // SAFETY: the line outlives its place in the partition, which ends below. What both
        // sides write in it is atomic.
        unsafe { partition::Hypervisor::map(self, 0, at, len, true) }?;
        let found = asks(&line, &mut || match self.halts(index, 0)? {
            None => Ok(()),
            // The line is at the address that it runs at.
            Some(_) => Err(Error {
                call: "reading the counter in the compartment",
                code: 0,
            }),
        });
        partition::Hypervisor::unmap(self, 0, len)?;
        self.set_values(index, &kept)?;
        Ok(found)
    }

    /// Whether the counters of the computer's own processors are as near each other as `within` has room
    /// for, as processor `index` finds them ([`counter::even`]).
    pub(crate) fn even(
        &self,
        index: u32,
        within: &counter::Within,
    ) -> Result<Result<(), Unsure>, Error> {
        self.asked(index, |line, answers| {
            let found = counter::kept(within, line, answers)?;
            counter::even(within, found, line, answers)
        })
    }

    /// Has processor `index` say beside its counter by how much that is behind the host's, with
    /// `clock` as the epoch. What it says, and whether its counter was written for that: one that
    /// is further from the host's than can be said, as after a sleep, is given the host's anew. The
    /// outer error is of a thread that cannot go on.
    pub(crate) fn tells(
        &self,
        index: u32,
        clock: u32,
        within: &counter::Within,
    ) -> Result<Result<(u32, bool), Unsure>, Error> {
        (self.steps).time("comparing the counters", || {
            self.compared(index, clock, within)
        })
    }

    /// As [`Partition::tells`].
    fn compared(
        &self,
        index: u32,
        clock: u32,
        within: &counter::Within,
    ) -> Result<Result<(u32, bool), Unsure>, Error> {
        let mut written = false;
        let lag = loop {
            let found = self.asked(index, |line, answers| {
                counter::difference(within, line, answers)
            })?;
            match found.map(|bounds| bounds.lag()) {
                Err(why) => return Ok(Err(why)),
                Ok(Some(lag)) => break lag,
                Ok(None) if written => {
                    let why = "it is not near the host's once written";
                    return Ok(Err(Unsure::Failed(why.into())));
                }
                Ok(None) => {
                    self.set_word(index, WHvX64RegisterTsc, (within.counter.now)())?;
                    written = true;
                }
            }
        };
        let said = clock | lag;
        Ok(
            match self.set_word(index, WHvX64RegisterTscAux, said.into()) {
                Ok(()) => Ok((said, written)),
                Err(error) => Err(Unsure::Failed(error.to_string())),
            },
        )
    }

    /// Runs the code at `at` of the compartment, in its first 64 KiB, in real mode until it halts. Or says
    /// where in the compartment it needs memory that is not attached.
    fn halts(&self, index: u32, at: u64) -> Result<Option<u64>, Error> {
        let segment = |attributes| {
            let mut held = WHV_X64_SEGMENT_REGISTER {
                Limit: 0xFFFF,
                ..Default::default()
            };
            held.Anonymous.Attributes = attributes;
            WHV_REGISTER_VALUE { Segment: held }
        };
        let word = |value| WHV_REGISTER_VALUE { Reg64: value };
        let names = [
            // As a processor starts: no paging, no protection.
            (WHvX64RegisterCr0, word(0x10)),
            (WHvX64RegisterCr4, word(0)),
            (WHvX64RegisterEfer, word(0)),
            (WHvX64RegisterCs, segment(0x9B)),
            (WHvX64RegisterSs, segment(0x93)),
            (WHvX64RegisterRip, word(at)),
            (WHvX64RegisterRflags, word(2)),
            (WHvX64RegisterDr7, word(crate::x86_64::DR7_FIXED)),
        ];
        let mut values = Values::new();
        for (slot, (_, value)) in values.0.iter_mut().zip(&names) {
            *slot = *value;
        }
        let names = names.map(|(name, _)| name);
        // SAFETY: both arrays have as many entries as the call is told.
        check(
            "WHvSetVirtualProcessorRegisters",
            host_calls::of(Kind::Write, || unsafe {
                WHvSetVirtualProcessorRegisters(
                    self.handle,
                    index,
                    names.as_ptr(),
                    names.len() as u32,
                    values.0.as_ptr(),
                )
            }),
        )?;
        self.until_halted(index)
    }

    /// Runs the compartment's own instructions that processor `index` stands at until they halt. Or says where
    /// they need memory that is not attached.
    fn until_halted(&self, index: u32) -> Result<Option<u64>, Error> {
        loop {
            match partition::Hypervisor::run(self, index)? {
                Ran::Left(Left::Halted { .. }) => return Ok(None),
                Ran::Memory { at, .. } => return Ok(Some(at)),
                // Whoever stops the thread left a mark, which is looked at before its code runs.
                Ran::Canceled { .. } | Ran::Again => {}
                _ => {
                    return Err(Error {
                        call: "running the compartment's own instructions",
                        code: 0,
                    })
                }
            }
        }
    }
}

impl Drop for Partition {
    fn drop(&mut self) {
        // SAFETY: the handle is this partition's own and is not used again.
        unsafe {
            WHvDeletePartition(self.handle);
        }
    }
}

/// The registers that make up a thread, and those that a new processor needs to run one. The
/// debug registers go with the thread too: a debugger's breakpoints are the thread's own.
const REGISTERS: [WHV_REGISTER_NAME; 39] = [
    WHvX64RegisterCr0,
    WHvX64RegisterCr3,
    WHvX64RegisterCr4,
    WHvX64RegisterEfer,
    WHvX64RegisterXCr0,
    WHvX64RegisterStar,
    WHvX64RegisterLstar,
    WHvX64RegisterSfmask,
    WHvX64RegisterCs,
    WHvX64RegisterSs,
    WHvX64RegisterFs,
    WHvX64RegisterGs,
    WHvX64RegisterRax,
    WHvX64RegisterRcx,
    WHvX64RegisterRdx,
    WHvX64RegisterRbx,
    WHvX64RegisterRsp,
    WHvX64RegisterRbp,
    WHvX64RegisterRsi,
    WHvX64RegisterRdi,
    WHvX64RegisterR8,
    WHvX64RegisterR9,
    WHvX64RegisterR10,
    WHvX64RegisterR11,
    WHvX64RegisterR12,
    WHvX64RegisterR13,
    WHvX64RegisterR14,
    WHvX64RegisterR15,
    WHvX64RegisterRip,
    WHvX64RegisterRflags,
    WHvX64RegisterDr0,
    WHvX64RegisterDr1,
    WHvX64RegisterDr2,
    WHvX64RegisterDr3,
    WHvX64RegisterDr7,
    // An exception that the thread's code made and that its processor has yet to go to the handler of: it
    // is that thread's, and not the next one's on the processor.
    WHvRegisterPendingInterruption,
    WHvRegisterPendingEvent,
    // Only a thread that can be in the guest kernel's code has them: `Partition::kept`.
    WHvX64RegisterKernelGsBase,
    WHvX64RegisterTr,
];
const ONLY_INSIDE: u32 = 2;
/// Where some of them are.
const CR3_AT: usize = 1;
const CR4_AT: usize = 2;
const RIP_AT: usize = 28;
const _: () = assert!(
    REGISTERS[CR3_AT] == WHvX64RegisterCr3
        && REGISTERS[CR4_AT] == WHvX64RegisterCr4
        && REGISTERS[RIP_AT] == WHvX64RegisterRip
);

/// The hypervisor's library reads and writes them as 16-byte aligned data, which the type's own
/// alignment (8) does not promise.
#[repr(C, align(16))]
struct Saved([WHV_REGISTER_VALUE; REGISTERS.len()]);

/// One value, aligned as [`Saved`].
#[repr(C, align(16))]
pub(crate) struct Aligned(pub(crate) WHV_REGISTER_VALUE);

/// A thread's registers while another thread has its processor: the values of [`REGISTERS`], and
/// its extended state as the hypervisor gives it.
pub struct Registers(Packed);

// SAFETY: the partition runs code only in the memory it is given.
unsafe impl partition::Hypervisor for Partition {
    type Saved = Registers;
    type Reg = Reg;
    type Value = Value;
    type Left = Left;
    type Format = X64;
    type Affinity = ();

    const BOUND: bool = false;
    const FORGETS_FIRST: bool = false;
    /// Seen on AMD's processors where Windows itself runs in a virtual machine, every time, and on no other
    /// computer that was tried. Nothing says which computers do it.
    const LATER_ONES_REMEMBER: bool = true;
    const FORGETS_FOR_ANOTHER: bool = true;
    const GRAIN: u64 = 0x1000;

    fn available() -> bool {
        let mut present = 0i32;
        let mut written = 0u32;
        // SAFETY: the buffer is the four bytes the capability takes.
        let code = unsafe {
            WHvGetCapability(
                WHvCapabilityCodeHypervisorPresent,
                (&mut present as *mut i32).cast(),
                size_of::<i32>() as u32,
                &mut written,
            )
        };
        code >= 0 && present != 0
    }

    fn most() -> u32 {
        MOST
    }

    fn new(trap: SyscallTrap) -> Result<Self, Error> {
        let mut handle: WHV_PARTITION_HANDLE = 0;
        let steps = Steps::default();
        // SAFETY: the calls take the handle and plain values that live across each call.
        unsafe {
            steps.time("WHvCreatePartition", || {
                check("WHvCreatePartition", WHvCreatePartition(&mut handle))
            })?;
            let inside = trap == SyscallTrap::Inside;
            let numbers = if inside && has_numbers() { MOST } else { 0 };
            let made = Partition {
                handle,
                first: Mutex::new(None),
                inside,
                pairs: (0..numbers).map(|_| AtomicU16::new(0)).collect(),
                programs: AtomicU32::new(0),
                forgot_at: (0..if controls() & IBPB != 0 { MOST } else { 0 })
                    .map(|_| AtomicU32::new(0))
                    .collect(),
                steps,
            };
            made.steps.time("processor count", || {
                made.property(WHvPartitionPropertyCodeProcessorCount, &MOST)
            })?;
            if controls() != 0 {
                // What a partition has by itself, and those controls. Nothing a program sees changes: its
                // `cpuid` is answered here.
                let mut features = Features::default();
                let mut written = 0u32;
                check(
                    "WHvGetPartitionProperty",
                    WHvGetPartitionProperty(
                        handle,
                        WHvPartitionPropertyCodeProcessorFeaturesBanks,
                        (&raw mut features).cast(),
                        size_of::<Features>() as u32,
                        &mut written,
                    ),
                )?;
                features.words = 2;
                features.features[0] |= controls();
                made.steps.time("features", || {
                    made.property(WHvPartitionPropertyCodeProcessorFeaturesBanks, &features)
                })?;
            }
            // Every exception leaves the compartment: there is no handler inside it, but for a page
            // fault where the guest's kernel has a place (`crate::door`). Bit 2 of
            // the extended exits asks for that, for the exceptions the bitmap names. The
            // invalid opcode exception must be among them when `syscall` is left undefined.
            let mut can_exit = 0u64;
            let mut written = 0u32;
            made.steps.time("WHvGetCapability", || {
                check(
                    "WHvGetCapability",
                    WHvGetCapability(
                        WHvCapabilityCodeExceptionExitBitmap,
                        (&mut can_exit as *mut u64).cast(),
                        size_of::<u64>() as u32,
                        &mut written,
                    ),
                )
            })?;
            let handled = match trap {
                SyscallTrap::Inside => 1 << crate::door::PAGE_FAULT,
                _ => 0,
            };
            let exceptions = can_exit & EXCEPTIONS & !handled;
            if trap == SyscallTrap::Undefined && exceptions & (1 << INVALID_OPCODE) == 0 {
                return Err(Error {
                    call: "WHvGetCapability",
                    code: E_NOTIMPL,
                });
            }
            // Bit 0 asks for `cpuid` to leave the compartment, so the code gets the host
            // processor's own answers rather than the hypervisor's.
            made.steps.time("exits", || {
                made.property(WHvPartitionPropertyCodeExtendedVmExits, &5u64)?;
                made.property(WHvPartitionPropertyCodeExceptionExitBitmap, &exceptions)
            })?;
            made.steps.time("WHvSetupPartition", || {
                check("WHvSetupPartition", WHvSetupPartition(handle))
            })?;
            Ok(made)
        }
    }

    unsafe fn map(&self, at: u64, memory: *mut u8, len: u64, write: bool) -> Result<(), Error> {
        // What the code may do with each page is in the page tables.
        let mut flags = WHvMapGpaRangeFlagRead | WHvMapGpaRangeFlagExecute;
        if write {
            flags |= WHvMapGpaRangeFlagWrite;
        }
        // SAFETY: the caller keeps the memory valid until it is detached.
        self.steps.time("WHvMapGpaRange", || {
            check(
                "WHvMapGpaRange",
                host_calls::of(Kind::Map, || unsafe {
                    WHvMapGpaRange(self.handle, memory as *const c_void, at, len, flags)
                }),
            )
        })
    }

    fn unmap(&self, at: u64, len: u64) -> Result<(), Error> {
        // SAFETY: the call takes plain values.
        check(
            "WHvUnmapGpaRange",
            host_calls::of(Kind::Map, || unsafe {
                WHvUnmapGpaRange(self.handle, at, len)
            }),
        )
    }

    /// Otherwise the hypervisor takes up each page when the code first touches it, which takes
    /// about 12 us a page; here it takes less than 1 us (measured on Windows 11 build 26300).
    ///
    /// Pages the host wrote to its disk are left for the code's touch: it may never come.
    fn populate(&self, ranges: &[(u64, u64)], write: bool) -> Result<(), Error> {
        const AVOID_HARD_FAULTS: u32 = 1 << 1;
        static ADVISE: OnceLock<Option<Advise>> = OnceLock::new();
        let advise = ADVISE.get_or_init(|| {
            let found = platform_call("WHvAdviseGpaRange\0").ok()?;
            // SAFETY: the call has this signature in the platform's header.
            Some(unsafe {
                std::mem::transmute::<unsafe extern "system" fn() -> isize, Advise>(found)
            })
        });
        // A host that has no such call takes every page up at the touch.
        let Some(advise) = advise else {
            return Ok(());
        };
        let ranges: Vec<WHV_MEMORY_RANGE_ENTRY> = (ranges.iter())
            .map(|&(at, len)| WHV_MEMORY_RANGE_ENTRY {
                GuestAddress: at,
                SizeInBytes: len,
            })
            .collect();
        let how = WHV_ADVISE_GPA_RANGE_POPULATE {
            Flags: WHV_ADVISE_GPA_RANGE_POPULATE_FLAGS {
                AsUINT32: AVOID_HARD_FAULTS,
            },
            AccessType: if write {
                WHvMemoryAccessWrite
            } else {
                WHvMemoryAccessRead
            },
        };
        let ask = |ranges: &[WHV_MEMORY_RANGE_ENTRY]| {
            // SAFETY: the ranges and the buffer live across the call, which takes their sizes.
            self.steps.time("WHvAdviseGpaRange", || {
                host_calls::of(Kind::TakeUp, || unsafe {
                    advise(
                        self.handle,
                        ranges.as_ptr(),
                        ranges.len() as u32,
                        WHvAdviseGpaRangeCodePopulate,
                        (&how as *const WHV_ADVISE_GPA_RANGE_POPULATE).cast(),
                        size_of::<WHV_ADVISE_GPA_RANGE_POPULATE>() as u32,
                    )
                })
            })
        };
        // One page that is on the disk alone fails the call, and the ranges behind it are left.
        let done = ask(&ranges);
        if done < 0 && ranges.len() > 1 {
            // The last one that failed says why.
            let failed = (ranges.chunks(1)).fold(0, |last, one| match ask(one) {
                code if code < 0 => code,
                _ => last,
            });
            return check("WHvAdviseGpaRange", failed);
        }
        check("WHvAdviseGpaRange", done)
    }

    fn make(&self, index: u32) -> Result<(), Error> {
        // SAFETY: the call takes plain values.
        self.steps.time("WHvCreateVirtualProcessor", || {
            check(
                "WHvCreateVirtualProcessor",
                host_calls::of(Kind::Make, || unsafe {
                    WHvCreateVirtualProcessor(self.handle, index, 0)
                }),
            )
        })?;
        let on = stays_on(controls());
        if on != 0 {
            self.set_word(index, WHvX64RegisterSpecCtrl, on)?;
        }
        if index == 0 {
            (self.steps).time("time stamp", || self.set_time_stamp())?;
        }
        self.set_tables(index)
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
        let values = self.values(index)?;
        let area = self.area(index)?;
        // SAFETY: each value began as zeros and has 16 bytes that the hypervisor wrote.
        Ok(Registers(Packed::of(&[
            unsafe { bytes_of(&values.0) },
            &area,
        ])))
    }

    fn put(&self, index: u32, saved: &Registers) -> Result<(), Error> {
        let mut values = Saved([WHV_REGISTER_VALUE::default(); REGISTERS.len()]);
        let mut area = vec![0; saved.0.len() - size_of::<Saved>()];
        // SAFETY: any 16 bytes are a value.
        (saved.0).put_into(&mut [unsafe { bytes_of_mut(&mut values.0) }, &mut area]);
        if self.pair(index).is_some() {
            // The numbers are those of the processor that the thread had before.
            // SAFETY: both are registers of 64 bits.
            let [cr3, rip] = [CR3_AT, RIP_AT].map(|at| unsafe { values.0[at].Reg64 });
            values.0[CR3_AT].Reg64 = self.table(index, cr3 & TABLES);
            if let Some(from) = crate::door::Doorway::get().takes_tables_again(rip) {
                values.0[RIP_AT].Reg64 = from;
            }
        }
        // Before the area: they say which parts of it there are.
        self.set_values(index, &values)?;
        self.set_area(index, &area)
    }

    fn kept(saved: &Registers) -> usize {
        saved.0.bytes()
    }

    fn run(&self, index: u32) -> Result<Ran<Left>, Error> {
        self.forgets_branches(index)?;
        let mut context = WHV_RUN_VP_EXIT_CONTEXT::default();
        // SAFETY: the buffer is the exit context the call fills, of the size given.
        self.steps.time("the first run, until the code left", || {
            check(
                "WHvRunVirtualProcessor",
                host_calls::of(Kind::Run, || unsafe {
                    WHvRunVirtualProcessor(
                        self.handle,
                        index,
                        (&mut context as *mut WHV_RUN_VP_EXIT_CONTEXT).cast(),
                        size_of::<WHV_RUN_VP_EXIT_CONTEXT>() as u32,
                    )
                }),
            )
        })?;
        self.steps.say();
        #[cfg(feature = "counts")]
        {
            // SAFETY: any bits are a value of it.
            let state = unsafe { context.VpContext.ExecutionState.AsUINT16 };
            let (at, selector) = (context.VpContext.Rip, context.VpContext.Cs.Selector);
            trace::note(trace::Step::Left(
                index,
                context.ExitReason,
                state,
                at,
                selector,
            ));
            if context.ExitReason == WHvRunVpExitReasonMemoryAccess {
                // SAFETY: the reason says that this member is filled.
                let access = unsafe { context.Anonymous.MemoryAccess };
                // SAFETY: any bits are a value of it.
                let kind = unsafe { access.AccessInfo.AsUINT32 };
                trace::note(trace::Step::Memory(kind, access.Gpa, access.Gva));
            }
        }
        // A cancel may come while the platform brings what the processor needs to go to its handler. The
        // page fault waits in the processor then, for the next run, which may be of other code: the
        // kernel's, for an interrupt, or another thread's. The instruction that made it makes it again.
        // SAFETY: any bits are a value of it.
        if unsafe { context.VpContext.ExecutionState.AsUINT16 } & INTERRUPTION_PENDING != 0 {
            self.set_word(index, WHvRegisterPendingInterruption, 0)?;
        }
        let (at, flags) = (context.VpContext.Rip, context.VpContext.Rflags);
        // SAFETY: each arm reads the member of the union its exit reason fills.
        Ok(unsafe {
            match context.ExitReason {
                WHvRunVpExitReasonX64Cpuid => {
                    let asked = &context.Anonymous.CpuidAccess;
                    let (leaf, subleaf) = (asked.Rax as u32, asked.Rcx as u32);
                    self.answer_cpuid(index, leaf, subleaf, &context.VpContext)?;
                    Ran::Again
                }
                // The page tables lead to a page the host has nothing for (any more). The
                // code's own address is known on Intel's processors only.
                WHvRunVpExitReasonMemoryAccess => {
                    let at = context.Anonymous.MemoryAccess.Gpa;
                    let reason = context.ExitReason;
                    Ran::Memory {
                        at,
                        unless: Left::Memory {
                            at,
                            reason,
                            ring0: context.VpContext.Cs.Selector & 3 == 0,
                        },
                    }
                }
                WHvRunVpExitReasonCanceled => Ran::Canceled {
                    stopped: Left::Stopped { at, flags },
                },
                WHvRunVpExitReasonX64Halt => Ran::Left(Left::Halted {
                    at,
                    ring0: context.VpContext.Cs.Selector & 3 == 0,
                }),
                WHvRunVpExitReasonException => {
                    let exception = &context.Anonymous.VpException;
                    Ran::Left(Left::Exception {
                        vector: exception.ExceptionType,
                        at,
                        flags,
                        ring0: context.VpContext.Cs.Selector & 3 == 0,
                        instruction: std::array::from_fn(|at| exception.InstructionBytes[at]),
                        code: exception.ErrorCode,
                        address: exception.ExceptionParameter,
                    })
                }
                reason => Ran::Left(Left::Broken { reason }),
            }
        })
    }

    #[cfg(feature = "counts")]
    fn counted(&self, index: u32) -> Option<[u64; 4]> {
        let mut time = WHV_PROCESSOR_RUNTIME_COUNTERS::default();
        let mut ways = WHV_PROCESSOR_INTERCEPT_COUNTERS::default();
        let sets = [
            (
                WHvProcessorCounterSetRuntime,
                (&raw mut time).cast::<c_void>(),
                size_of_val(&time),
            ),
            (
                WHvProcessorCounterSetIntercepts,
                (&raw mut ways).cast(),
                size_of_val(&ways),
            ),
        ];
        for (set, to, len) in sets {
            let mut written = 0u32;
            // SAFETY: each buffer is the structure that its set of counters fills, with its length.
            let code = host_calls::of(Kind::Look, || unsafe {
                WHvGetVirtualProcessorCounters(
                    self.handle,
                    index,
                    set,
                    to,
                    len as u32,
                    &mut written,
                )
            });
            if code < 0 {
                return None;
            }
        }
        let missed = ways.NestedPageFaultIntercepts;
        Some([
            time.TotalRuntime100ns * 100,
            time.HypervisorRuntime100ns * 100,
            missed.Count,
            missed.Time100ns * 100,
        ])
    }

    /// Giving a processor its top table is what makes it forget, as on real hardware, or numbers that it
    /// has nothing under.
    fn forget(&self, index: u32) -> Result<Option<u64>, Error> {
        if !self.inside {
            let table = (Reg::Cr3, Value::Word(TOP_TABLE));
            partition::Hypervisor::set(self, index, &[table])?;
            return Ok(None);
        }
        if !self.renumber(index) {
            if let Some(at) = self.forgets_all(index)? {
                return Ok(Some(at));
            }
            self.pairs[index as usize].store(0, Ordering::Relaxed);
        }
        // A thread in the kernel's code goes on there, with the tables it has.
        let stands = partition::Hypervisor::get(self, index, &[Reg::Cr3, Reg::Rip])?;
        let mut registers = vec![(Reg::Cr3, Value::Word(stands[0]))];
        // It may have the old number in a register, on its way to the other tables.
        let again = crate::door::Doorway::get().takes_tables_again(stands[1]);
        registers.extend(again.map(|from| (Reg::Rip, Value::Word(from))));
        partition::Hypervisor::set(self, index, &registers)?;
        Ok(None)
    }

    fn forgets_with_tables(&self, index: u32) -> bool {
        self.renumber(index)
    }

    fn tables(&self, index: u32) -> [u64; 2] {
        let keeps = if self.pair(index).is_some() { KEEPS } else { 0 };
        [crate::inside::TOP, TOP_TABLE].map(|table| self.table(index, table) | keeps)
    }

    /// The entry page begins with a `hlt`.
    fn passes(&self, index: u32) -> Result<Option<u64>, Error> {
        let kept = self.values(index)?;
        // They are the thread's, and not for this.
        self.set_word(index, WHvRegisterPendingInterruption, 0)?;
        self.set_word(index, WHvRegisterPendingEvent, 0)?;
        let missing = self.halts(index, crate::x86_64::ENTRY_PAGE)?;
        self.set_values(index, &kept)?;
        Ok(missing)
    }

    fn stopped(&self, index: u32) -> Result<Left, Error> {
        let stands = partition::Hypervisor::get(self, index, &[Reg::Rip, Reg::Rflags])?;
        Ok(Left::Stopped {
            at: stands[0],
            flags: stands[1],
        })
    }

    /// A page fault on an entry that is there. Where the compartment has a handler for them none leaves
    /// it, and the processor forgets the entry by itself as it goes to the handler.
    fn outdated(left: &Left) -> bool {
        matches!(left, Left::Exception { vector: 14, code, .. } if code & 1 != 0)
    }

    fn clock() -> u32 {
        counter::epoch()
    }

    /// TSC_AUX says by how much the processor's counter is behind the host's. Where that cannot
    /// be told, it says 0, as a processor does that was just made, or what it said before the
    /// computer slept. No page of the time says either, so the code then asks its kernel for the
    /// time.
    fn set_clock(&self, index: u32, clock: u32) -> Result<bool, Error> {
        let Some(within) = counter::within() else {
            return Ok(true);
        };
        let known = |told: Result<_, Unsure>| told.map_err(counter::untold).ok();
        let mut first = self.first.lock().unwrap_or_else(|held| held.into_inner());
        let said = match *first {
            Some((then, Some(said))) if then == clock => Some(said),
            Some(_) => {
                drop(first);
                known(self.tells(index, clock, &within)?).map(|(said, _)| said)
            }
            None => {
                let told = known(self.tells(index, clock, &within)?);
                // What could not be told is not kept: it says something of the host now, and nothing of
                // the counter.
                if let Some((said, written)) = told {
                    *first = Some((clock, (!written).then_some(said)));
                }
                told.map(|(said, _)| said)
            }
        };
        // A platform that has no such register leaves it as it is.
        let _ = self.set_word(index, WHvX64RegisterTscAux, said.unwrap_or(0).into());
        Ok(said.is_some())
    }

    fn get(&self, index: u32, registers: &[Reg]) -> Result<Vec<u64>, Error> {
        assert!(registers.len() <= MOST_AT_ONCE);
        let mut names = [0 as WHV_REGISTER_NAME; MOST_AT_ONCE];
        for (slot, register) in names.iter_mut().zip(registers) {
            *slot = name(*register);
        }
        let mut values = Values::new();
        // SAFETY: both arrays hold at least `registers.len()` entries.
        check(
            "WHvGetVirtualProcessorRegisters",
            host_calls::of(Kind::Read, || unsafe {
                WHvGetVirtualProcessorRegisters(
                    self.handle,
                    index,
                    names.as_ptr(),
                    registers.len() as u32,
                    values.0.as_mut_ptr(),
                )
            }),
        )?;
        // SAFETY: a base is read from the segment register it is part of; the general, control
        // and model specific registers are 64-bit values.
        Ok(values.0[..registers.len()]
            .iter()
            .zip(registers)
            .map(|(value, register)| unsafe {
                if is_base(*register) {
                    value.Segment.Base
                } else if *register == Reg::Cr3 {
                    // Which tables it has, whatever their number.
                    value.Reg64 & TABLES
                } else {
                    value.Reg64
                }
            })
            .collect())
    }

    /// A processor whose code goes on somewhere else ([`Reg::Rip`]) has nothing left of an exception that the
    /// code before made and that it has yet to go to the handler of. It would go there from the new code,
    /// with the old one's address and error code. The code before makes it again if it goes on.
    ///
    /// There are two places for one: what the processor itself was about to do, and what the platform is
    /// to have it do, as when the platform found the page of the next instruction missing. An exit says
    /// nothing of the second, and to ask would be one more call, so both are cleared with the rest.
    fn set(&self, index: u32, registers: &[(Reg, Value)]) -> Result<(), Error> {
        const WAITING: [WHV_REGISTER_NAME; 2] =
            [WHvRegisterPendingInterruption, WHvRegisterPendingEvent];
        assert!(registers.len() + WAITING.len() <= MOST_AT_ONCE);
        let mut count = registers.len();
        let mut names = [0 as WHV_REGISTER_NAME; MOST_AT_ONCE];
        let mut values = Values::new();
        for (at, (register, value)) in registers.iter().enumerate() {
            names[at] = name(*register);
            match value {
                Value::Word(base) if *register == Reg::Tr => {
                    let mut held = WHV_X64_SEGMENT_REGISTER {
                        Base: *base,
                        Limit: crate::door::STATE_SEGMENT_LIMIT,
                        Selector: 0,
                        ..Default::default()
                    };
                    held.Anonymous.Attributes = STATE_SEGMENT;
                    values.0[at].Segment = held;
                }
                Value::Word(base) if is_base(*register) => {
                    let mut held = WHV_X64_SEGMENT_REGISTER {
                        Base: *base,
                        Limit: 0xFFFF_FFFF,
                        Selector: 0,
                        ..Default::default()
                    };
                    held.Anonymous.Attributes = BASE_ATTRIBUTES;
                    values.0[at].Segment = held;
                }
                Value::Word(table) if *register == Reg::Cr3 => {
                    values.0[at].Reg64 = self.table(index, *table);
                }
                Value::Word(word) if *register == Reg::Cr4 && self.pair(index).is_some() => {
                    values.0[at].Reg64 = word | NUMBERS;
                }
                Value::Word(word) => values.0[at].Reg64 = *word,
                Value::Segment(segment) => {
                    let mut held = WHV_X64_SEGMENT_REGISTER {
                        Base: 0,
                        Limit: 0xFFFF_FFFF,
                        Selector: segment.selector,
                        ..Default::default()
                    };
                    held.Anonymous.Attributes = segment.attributes;
                    values.0[at].Segment = held;
                }
            }
        }
        if registers.iter().any(|(register, _)| *register == Reg::Rip) {
            // Their values are zeros already.
            names[count..][..WAITING.len()].copy_from_slice(&WAITING);
            count += WAITING.len();
        }
        #[cfg(feature = "counts")]
        let taken = registers.iter().find_map(|(register, value)| match value {
            Value::Word(to) if *register == Reg::Rip && *to >= crate::x86_64::RING0_BASE => {
                Some((*to, self.waiting(index)))
            }
            _ => None,
        });
        // SAFETY: both arrays hold at least `count` entries.
        let sets = |values: &Values| {
            check(
                "WHvSetVirtualProcessorRegisters",
                host_calls::of(Kind::Write, || unsafe {
                    WHvSetVirtualProcessorRegisters(
                        self.handle,
                        index,
                        names.as_ptr(),
                        count as u32,
                        values.0.as_ptr(),
                    )
                }),
            )
        };
        let mut done = self.steps.time("registers", || sets(&values));
        let numbers = registers.iter().position(|(one, _)| *one == Reg::Cr4);
        if let (Err(_), Some(at), Some(pair)) = (&done, numbers, self.pair(index)) {
            // SAFETY: the register has 64 bits.
            let cr4 = unsafe { values.0[at].Reg64 };
            values.0[at].Reg64 = cr4 & !NUMBERS;
            // Only the first processor of all is asked for them: no other one has any then.
            if pair.load(Ordering::Relaxed) == 0 {
                done = sets(&values);
                REFUSED.store(done.is_ok(), Ordering::Relaxed);
            }
        }
        #[cfg(feature = "counts")]
        if let Some((to, was)) = taken {
            trace::note(trace::Step::Taken(index, to, was, self.waiting(index)));
        }
        done
    }

    fn area(&self, index: u32) -> Result<Vec<u8>, Error> {
        // How long an area is on this computer, once one was read. A longer allocation that is
        // cut after the call leaves the heap with rests that nothing fills: three times the area
        // for each thread, and it takes longer to clear.
        static LEN: AtomicU32 = AtomicU32::new(0);
        let call = platform_call("WHvGetVirtualProcessorXsaveState\0")?;
        // SAFETY: this is the signature the platform documents for the call.
        let call: GetArea = unsafe { std::mem::transmute(call) };
        loop {
            // The registers every processor has and the header of the area, before one was read.
            let len = LEN.load(Ordering::Relaxed).max(576);
            let mut area = vec![0u8; len as usize];
            let mut written = 0u32;
            // SAFETY: the buffer is as long as the call is told.
            let code = host_calls::of(Kind::State, || unsafe {
                call(
                    self.handle,
                    index,
                    area.as_mut_ptr().cast(),
                    len,
                    &mut written,
                )
            });
            // It then says how long the area is.
            if code == WHV_E_INSUFFICIENT_BUFFER && written > len {
                LEN.fetch_max(written, Ordering::Relaxed);
                continue;
            }
            check("WHvGetVirtualProcessorXsaveState", code)?;
            area.truncate(written as usize);
            return Ok(area);
        }
    }

    fn set_area(&self, index: u32, area: &[u8]) -> Result<(), Error> {
        let call = platform_call("WHvSetVirtualProcessorXsaveState\0")?;
        // SAFETY: this is the signature the platform documents for the call.
        let call: SetArea = unsafe { std::mem::transmute(call) };
        // SAFETY: the buffer is as long as the call is told.
        check(
            "WHvSetVirtualProcessorXsaveState",
            host_calls::of(Kind::State, || unsafe {
                call(self.handle, index, area.as_ptr().cast(), area.len() as u32)
            }),
        )
    }
}

pub(crate) fn name(register: Reg) -> WHV_REGISTER_NAME {
    match register {
        Reg::Rax => WHvX64RegisterRax,
        Reg::Rcx => WHvX64RegisterRcx,
        Reg::Rdx => WHvX64RegisterRdx,
        Reg::Rbx => WHvX64RegisterRbx,
        Reg::Rsp => WHvX64RegisterRsp,
        Reg::Rbp => WHvX64RegisterRbp,
        Reg::Rsi => WHvX64RegisterRsi,
        Reg::Rdi => WHvX64RegisterRdi,
        Reg::R8 => WHvX64RegisterR8,
        Reg::R9 => WHvX64RegisterR9,
        Reg::R10 => WHvX64RegisterR10,
        Reg::R11 => WHvX64RegisterR11,
        Reg::R12 => WHvX64RegisterR12,
        Reg::R13 => WHvX64RegisterR13,
        Reg::R14 => WHvX64RegisterR14,
        Reg::R15 => WHvX64RegisterR15,
        Reg::Rip => WHvX64RegisterRip,
        Reg::Rflags => WHvX64RegisterRflags,
        Reg::Cr0 => WHvX64RegisterCr0,
        Reg::Cr3 => WHvX64RegisterCr3,
        Reg::Cr4 => WHvX64RegisterCr4,
        Reg::Efer => WHvX64RegisterEfer,
        Reg::Star => WHvX64RegisterStar,
        Reg::Lstar => WHvX64RegisterLstar,
        Reg::Sfmask => WHvX64RegisterSfmask,
        Reg::Cs => WHvX64RegisterCs,
        Reg::Ss => WHvX64RegisterSs,
        // The hypervisor keeps a base inside its segment register.
        Reg::FsBase => WHvX64RegisterFs,
        Reg::GsBase => WHvX64RegisterGs,
        Reg::KernelGsBase => WHvX64RegisterKernelGsBase,
        Reg::Tr => WHvX64RegisterTr,
        Reg::Xcr0 => WHvX64RegisterXCr0,
        Reg::Dr0 => WHvX64RegisterDr0,
        Reg::Dr1 => WHvX64RegisterDr1,
        Reg::Dr2 => WHvX64RegisterDr2,
        Reg::Dr3 => WHvX64RegisterDr3,
        Reg::Dr6 => WHvX64RegisterDr6,
        Reg::Dr7 => WHvX64RegisterDr7,
    }
}

fn is_base(register: Reg) -> bool {
    matches!(register, Reg::FsBase | Reg::GsBase | Reg::Tr)
}

/// What FS and GS hold beside their base: no selector, and a data segment's attributes, as
/// 64-bit user code has them. Only the base means anything to 64-bit code.
pub(crate) const BASE_ATTRIBUTES: u16 = 0xC0F3;
/// A state segment of 64 bits that a processor has loaded.
const STATE_SEGMENT: u16 = 0x008B;
/// The segments of a program's own, which none has here.
const LOCAL_SEGMENTS: u16 = 0x0082;

/// The most registers one call reads or writes.
const MOST_AT_ONCE: usize = 48;

/// The values of one call. The hypervisor's library reads and writes them as 16-byte aligned
/// data, which the type's own alignment (8) does not promise: without this an optimised build
/// faults inside the call whenever the array lands on an odd multiple of 8.
#[repr(C, align(16))]
struct Values([WHV_REGISTER_VALUE; MOST_AT_ONCE]);

impl Values {
    fn new() -> Self {
        Values([WHV_REGISTER_VALUE::default(); MOST_AT_ONCE])
    }
}

/// The hypervisor platform's call `name` (a C string), found when it is used.
///
/// The two calls for the XSAVE area are not imported like the rest: the hypervisor platform
/// of a computer with another kind of processor does not have them, and a program that
/// imports a call its library lacks does not start at all, even to say that it cannot run.
fn platform_call(name: &'static str) -> Result<unsafe extern "system" fn() -> isize, Error> {
    // SAFETY: both names end in a zero byte; the library is loaded, since this program
    // imports its other calls.
    let found = unsafe {
        GetProcAddress(
            GetModuleHandleA(c"WinHvPlatform.dll".as_ptr().cast()),
            name.as_ptr(),
        )
    };
    found.ok_or(Error {
        call: name.trim_end_matches('\0'),
        code: NO_SUCH_CALL,
    })
}

/// `ERROR_PROC_NOT_FOUND` as a result code.
const NO_SUCH_CALL: i32 = 0x8007_007Fu32 as i32;

type Advise = unsafe extern "system" fn(
    WHV_PARTITION_HANDLE,
    *const WHV_MEMORY_RANGE_ENTRY,
    u32,
    WHV_ADVISE_GPA_RANGE_CODE,
    *const c_void,
    u32,
) -> windows_sys::core::HRESULT;
type GetArea = unsafe extern "system" fn(
    WHV_PARTITION_HANDLE,
    u32,
    *mut c_void,
    u32,
    *mut u32,
) -> windows_sys::core::HRESULT;
type SetArea = unsafe extern "system" fn(
    WHV_PARTITION_HANDLE,
    u32,
    *const c_void,
    u32,
) -> windows_sys::core::HRESULT;

impl crate::compartment::Compartment {
    /// What the platform gives every compartment of this computer, as numbers for a process that
    /// is to have one. An x86-64 processor says all that is needed itself but for how near the host's its
    /// counter has to be known: each process waits for that long after it reads the time, so that it is
    /// the same for all.
    pub fn platform() -> Result<Vec<u64>, Error> {
        Ok(vec![counter::told()])
    }

    /// Tells this process what [`Compartment::platform`](Self::platform) said in another one of
    /// this computer. `false` when the numbers are not that.
    pub fn know(platform: &[u64]) -> bool {
        let &[bounds] = platform else { return false };
        counter::know(bounds);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::partition::Hypervisor;
    use crate::x86_64::PAGE;
    use crate::{Access, Exit, Pages};
    use std::sync::atomic::AtomicU64;
    use std::sync::mpsc::TryRecvError;

    /// The hypervisor's turn, for one test at a time: a process holds one partition at a time, and
    /// what is asked of a second one fails. `None` where the hypervisor is off.
    fn hypervisor() -> Option<std::sync::MutexGuard<'static, ()>> {
        static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());
        if Partition::available() {
            return Some(
                ONE_AT_A_TIME
                    .lock()
                    .unwrap_or_else(|held| held.into_inner()),
            );
        }
        eprintln!("skipped: this computer's hypervisor is off");
        None
    }

    /// What a program writes at the low addresses is no table of the processor's: neither its handlers, its
    /// segments, its own segments nor its state are looked up there. Each instruction that asks for one is an
    /// exception where it stands, and the code that the table would lead to does not run.
    #[test]
    fn x_fr2_no_table_that_a_program_writes_leads_anywhere() {
        const LOW: u64 = 0x1_0000;
        const POINTER: u64 = CODE + 0x800;
        const TO: u64 = CODE + 0xC00;
        let Some(_turn) = hypervisor() else {
            return;
        };
        // A handler, a gate for a call and a segment of 32-bit code, each for ring 3 to use and to `TO`, with
        // each segment for ring 0's code that there may be.
        let gate = |kind: u64, selector: u64| {
            let low =
                TO & 0xFFFF | selector << 16 | (0xE0 | kind) << 40 | (TO >> 16 & 0xFFFF) << 48;
            [low, TO >> 32]
        };
        let ring0 = u64::from(crate::x86_64::RING0_CODE.selector);
        let old_code = 0x00CF_FB00_0000_FFFF;
        let whole_code = 0x00AF_FB00_0000_FFFF;
        let tables = [
            gate(0xE, ring0),
            gate(0xC, ring0),
            [old_code; 2],
            [whole_code; 2],
        ];
        let far = |instruction: u8| {
            let mut code = vec![0xFF, instruction, 0x25];
            code.extend((POINTER as u32).to_le_bytes());
            code
        };
        let mut codes: Vec<(String, Vec<u8>, u16)> = [0, 1, 2, 8, 13, 14, 15, 32, 128, 255]
            .map(|number| (format!("int {number}"), vec![0xCD, number], 0))
            .into();
        codes.push(("sysenter".into(), vec![0x0F, 0x34], 0));
        // Behind the segments that ring 0 has, of the table that all have and of a program's own.
        for index in [0, 1, 2, 5, 6, 7, 16, 256, 4095, 8191] {
            for own in [0, 4] {
                let selector = index << 3 | own | 3;
                if index == 0 && own == 0 {
                    continue;
                }
                codes.push((format!("call {selector:#x}"), far(0x1C), selector));
                codes.push((format!("jmp {selector:#x}"), far(0x2C), selector));
                let [low, high] = selector.to_le_bytes();
                // mov eax, selector; mov ds, eax
                let load = vec![0xB8, low, high, 0, 0, 0x8E, 0xD8];
                codes.push((format!("mov ds, {selector:#x}"), load, selector));
            }
        }
        let (kernel, mut pieces) = kernel_with(&[]);
        // With the kernel in it and with a thread that has its way there, as one of the guest's has before its
        // program runs. Then with one that has none yet, and without a kernel.
        for (inside, opened) in [(true, true), (true, false), (false, false)] {
            let compartment = match inside {
                false => crate::Compartment::new(SyscallTrap::Target).unwrap(),
                true => match crate::Compartment::resting_with(kernel.clone()).unwrap() {
                    Some(compartment) => compartment,
                    None => continue,
                },
            };
            let mut text = Pages::new(1);
            let mut low = Pages::new(LOW as usize);
            // SAFETY: both allocations outlive the thread's last run.
            unsafe {
                for (at, pages, access) in [
                    (CODE, &mut text, Access::READ_EXECUTE),
                    (0, &mut low, Access::READ_WRITE),
                ] {
                    let len = pages.len();
                    let memory = pages.bytes_mut().as_mut_ptr();
                    compartment.attach(at, memory, len, access).unwrap();
                }
                for (pages, from) in pieces.iter_mut().zip([0, PIECE, DATA]).filter(|_| inside) {
                    let memory = pages.bytes_mut().as_mut_ptr();
                    compartment
                        .attach_kernel(from, memory, PIECE as usize)
                        .unwrap();
                }
            }
            let mut thread = compartment.thread(CODE, LOW - 0x100).unwrap();
            for table in tables {
                for (at, word) in low.bytes_mut().chunks_exact_mut(8).enumerate() {
                    word.copy_from_slice(&table[at % 2].to_le_bytes());
                }
                for (name, code, selector) in &codes {
                    let bytes = text.bytes_mut();
                    // What is not the instruction is none.
                    bytes.fill(0x0F);
                    bytes
                        .iter_mut()
                        .skip(1)
                        .step_by(2)
                        .for_each(|it| *it = 0x0B);
                    bytes[..code.len()].copy_from_slice(code);
                    let pointer = (POINTER - CODE) as usize;
                    bytes[pointer..pointer + 4].copy_from_slice(&(TO as u32).to_le_bytes());
                    bytes[pointer + 4..pointer + 6].copy_from_slice(&selector.to_le_bytes());
                    thread.begin(CODE, LOW - 0x100).unwrap();
                    if opened {
                        let door = Door {
                            stack: kernel.base + DATA + STACK,
                            state: kernel.base + DATA + STATE,
                            enter: kernel.base,
                        };
                        thread.open(door).unwrap();
                    }
                    let left = thread.run().unwrap();
                    let at = thread.frame().unwrap()[crate::x86_64::FRAME_RIP];
                    // One that loads a segment stands behind the instruction that chose it.
                    let stands = CODE + if name.starts_with("mov") { 5 } else { 0 };
                    let allowed = match name.as_str() {
                        // One processor has none in 64-bit code.
                        "sysenter" => [13, 6],
                        _ => [13, 13],
                    };
                    let vector = match left {
                        Exit::Fault { vector } => vector,
                        other => {
                            panic!("{name}, {table:x?}, inside {inside}, opened {opened}: {other:?} at {at:#x}")
                        }
                    };
                    assert!(
                        allowed.contains(&vector) && at == stands,
                        "{name}, {table:x?}, inside {inside}, opened {opened}: exception {vector} at {at:#x}"
                    );
                }
            }
        }
    }

    /// How often the thread stopped because the hypervisor had no page for what its code
    /// touched, whether the hypervisor then found the page or the host was told.
    fn pages_missed(thread: &crate::Thread) -> u64 {
        let mut counters = WHV_PROCESSOR_INTERCEPT_COUNTERS::default();
        let mut written = 0u32;
        let held = thread.host().sit().unwrap();
        // SAFETY: the buffer is the structure this set of counters fills.
        let code = unsafe {
            WHvGetVirtualProcessorCounters(
                held.partition().hypervisor.handle,
                held.index,
                WHvProcessorCounterSetIntercepts,
                (&mut counters as *mut WHV_PROCESSOR_INTERCEPT_COUNTERS).cast(),
                size_of::<WHV_PROCESSOR_INTERCEPT_COUNTERS>() as u32,
                &mut written,
            )
        };
        assert!(code >= 0, "counters: {code:#x}");
        counters.NestedPageFaultIntercepts.Count
    }

    #[test]
    fn nfr1_a_threads_registers_are_kept_in_no_more_than_they_take() {
        let Some(_turn) = hypervisor() else {
            return;
        };
        let compartment = crate::Compartment::new(SyscallTrap::Target).unwrap();
        let thread = compartment.thread(0x40_0000, 0x60_0000).unwrap();
        let held = thread.host().sit().unwrap();
        let hypervisor = &held.partition().hypervisor;
        // The x87 part as it is at a processor's start may be left out: its bit in the header is not
        // set then, and what stands in its place says nothing.
        let told = |area: &[u8]| {
            const START: &[u8] = &[0x7F, 0x03];
            let mut area = area.to_vec();
            let starts = area[..2] == *START && area[2..24].iter().all(|&byte| byte == 0);
            if area[512] & 1 == 0 || starts {
                area[..24].fill(0);
                area[512] &= !1;
            }
            area
        };
        // The first may find how long an area is.
        for _ in 0..2 {
            let area = hypervisor.area(held.index).unwrap();
            assert!(area.len() >= 576);
            assert_eq!(area.capacity(), area.len());
            let saved = hypervisor.save(held.index).unwrap();
            // A thread that did nothing yet has few registers that are not zeros.
            assert_eq!(saved.0.len(), size_of::<Saved>() + area.len());
            let kept = <Partition as partition::Hypervisor>::kept(&saved);
            assert!((1..1024).contains(&kept), "{kept} bytes");
            hypervisor.put(held.index, &saved).unwrap();
            assert_eq!(told(&hypervisor.area(held.index).unwrap()), told(&area));
        }
    }

    /// How much of this thread's stack was used at some time, but for less than a page.
    #[inline(never)]
    fn stack_used() -> usize {
        use windows_sys::Win32::System::Memory::{VirtualQuery, MEMORY_BASIC_INFORMATION};
        use windows_sys::Win32::System::Threading::GetCurrentThreadStackLimits;
        let (mut low, mut high) = (0, 0);
        let mut there = MEMORY_BASIC_INFORMATION::default();
        // SAFETY: both only write what they are given, and the second is told its size.
        unsafe {
            GetCurrentThreadStackLimits(&mut low, &mut high);
            let here = (&raw const there).cast();
            let told = VirtualQuery(here, &mut there, size_of_val(&there));
            assert_ne!(told, 0);
        }
        // Windows commits a stack page by page as it is used, so what was used is one range.
        high - there.BaseAddress as usize
    }

    #[test]
    fn nfr1_a_thread_that_finds_the_partition_there_needs_no_stack_to_make_one() {
        let Some(_turn) = hypervisor() else {
            return;
        };
        let compartment = crate::Compartment::new(SyscallTrap::Target).unwrap();
        std::thread::scope(|threads| {
            threads.spawn(|| {
                let before = stack_used();
                drop(compartment.awake().unwrap());
                let more = stack_used() - before;
                assert!(more <= 4096, "{more} bytes of stack more");
            });
        });
    }

    #[test]
    fn fr48_attached_pages_are_ready_before_the_code_touches_them() {
        const CODE_AT: u64 = 0x40_0000;
        const DATA_AT: u64 = 0x60_0000;
        const PAGES: u64 = 16;
        // again: or byte [rsi], 1; add rsi, 0x1000; dec ecx; jnz again; syscall
        const TOUCHES: &[u8] = &[
            0x80, 0x0E, 0x01, 0x48, 0x81, 0xC6, 0, 0x10, 0, 0, 0xFF, 0xC9, 0x75, 0xF2, 0x0F, 0x05,
        ];
        let Some(_turn) = hypervisor() else {
            return;
        };
        let compartment = crate::Compartment::new(SyscallTrap::Target).unwrap();
        let mut text = Pages::new(TOUCHES.len());
        text.bytes_mut()[..TOUCHES.len()].copy_from_slice(TOUCHES);
        let mut data = Pages::new((PAGES << 12) as usize);
        // The host has every page in its memory, as it does when a kernel maps one.
        data.bytes_mut().fill(2);
        let mut thread = compartment.thread(CODE_AT, DATA_AT).unwrap();
        // SAFETY: both allocations outlive the thread's last run.
        unsafe {
            for (at, pages, access) in [
                (CODE_AT, &mut text, Access::READ_EXECUTE),
                (DATA_AT, &mut data, Access::READ_WRITE),
            ] {
                let len = pages.len();
                compartment
                    .attach(at, pages.bytes_mut().as_mut_ptr(), len, access)
                    .unwrap();
            }
        }
        let mut missed = [0; 2];
        for missed in &mut missed {
            thread
                .set(&[
                    (Reg::Rip, Value::Word(CODE_AT)),
                    (Reg::Rsi, Value::Word(DATA_AT)),
                    (Reg::Rcx, Value::Word(PAGES)),
                ])
                .unwrap();
            let before = pages_missed(&thread);
            assert_eq!(thread.run().unwrap(), Exit::Syscall);
            *missed = pages_missed(&thread) - before;
        }
        assert!(missed[0] < PAGES, "missed {missed:?}");
    }

    const CODE: u64 = 0x40_0000;
    /// Where the code is that stays, behind the code that leaves.
    const STAYS: u64 = 0x100;
    const SWAPPED: u64 = 0x60_0000;
    /// What the page has before it goes and after, and what the later thread writes.
    const OLD: u8 = 0x11;
    const NEW: u8 = 0x22;
    const WROTE: u8 = 0x33;

    /// A compartment with code that reads a byte of a page into `al` and writes `cl` there. Then it does a
    /// system call, or, at [`STAYS`], says so in the page behind and goes on for ever.
    fn with_a_page_that_goes() -> (crate::Compartment, Pages, Pages) {
        let compartment = crate::Compartment::new(SyscallTrap::Target).unwrap();
        let mut text = Pages::new(1);
        let leaves = [0x8A, 0x03, 0x88, 0x0B, 0x0F, 0x05];
        let stays = [
            0x8A, 0x03, 0x88, 0x0B, 0xC6, 0x83, 0, 0x10, 0, 0, 1, 0xEB, 0xFE,
        ];
        text.bytes_mut()[..leaves.len()].copy_from_slice(&leaves);
        text.bytes_mut()[STAYS as usize..][..stays.len()].copy_from_slice(&stays);
        let mut data = Pages::new(2 * PAGE as usize);
        data.bytes_mut()[0] = OLD;
        // SAFETY: both allocations are returned with the compartment and outlive its use.
        unsafe {
            for (at, pages, access) in [
                (CODE, &mut text, Access::READ_EXECUTE),
                (SWAPPED, &mut data, Access::READ_WRITE),
            ] {
                let len = pages.len();
                let memory = pages.bytes_mut().as_mut_ptr();
                compartment.attach(at, memory, len, access).unwrap();
            }
        }
        (compartment, text, data)
    }

    /// A thread at `code` that writes `writes`.
    fn swaps(compartment: &crate::Compartment, code: u64, writes: u8) -> crate::Thread<'_> {
        let thread = compartment.thread(CODE + code, SWAPPED).unwrap();
        let registers = [
            (Reg::Rbx, Value::Word(SWAPPED)),
            (Reg::Rcx, Value::Word(writes.into())),
        ];
        thread.set(&registers).unwrap();
        thread
    }

    /// The host has the first page back, and another one comes to be in its place, under what is attached.
    fn goes(data: &Pages) {
        use windows_sys::Win32::System::Memory::{
            VirtualAlloc, VirtualFree, MEM_COMMIT, MEM_DECOMMIT, PAGE_READWRITE,
        };
        let at = data.start.cast::<c_void>();
        // SAFETY: the page is the test's own, and is there again before anybody looks.
        unsafe {
            assert_ne!(VirtualFree(at, PAGE as usize, MEM_DECOMMIT), 0);
            assert!(!VirtualAlloc(at, PAGE as usize, MEM_COMMIT, PAGE_READWRITE).is_null());
            data.start.write_volatile(NEW);
        }
    }

    /// A thread that begins now finds the page that is there, and writes to that one.
    /// `later` is one that writes [`WROTE`].
    fn a_later_thread_has_the_new_page(mut later: crate::Thread<'_>, data: &Pages) {
        assert_eq!(later.run().unwrap(), Exit::Syscall);
        let found = later.get(&[Reg::Rax]).unwrap()[0] as u8;
        assert_eq!(found, NEW, "it found the page that went");
        // SAFETY: the page is there, and only that thread wrote to it.
        let there = unsafe { data.start.read_volatile() };
        assert_eq!(there, WROTE, "it wrote to the page that went");
    }

    #[test]
    fn x_fr2_a_later_thread_reaches_no_page_that_went_while_the_others_wait() {
        let Some(_turn) = hypervisor() else { return };
        for _ in 0..20 {
            let (compartment, _text, data) = with_a_page_that_goes();
            let mut first = swaps(&compartment, 0, OLD);
            assert_eq!(first.run().unwrap(), Exit::Syscall);
            goes(&data);
            let later = swaps(&compartment, 0, WROTE);
            first.sits_beside(&later);
            assert_eq!(compartment.processors(), 2);
            a_later_thread_has_the_new_page(later, &data);
            // It goes on with its own registers, whoever had its processor.
            assert_eq!(first.get(&[Reg::Rbx, Reg::Rcx]).unwrap()[0], SWAPPED);
            first.set(&[(Reg::Rip, Value::Word(CODE))]).unwrap();
            assert_eq!(first.run().unwrap(), Exit::Syscall);
            assert_eq!(first.get(&[Reg::Rax]).unwrap()[0] as u8, WROTE);
        }
    }

    #[test]
    fn x_fr2_a_later_thread_reaches_no_page_that_went_after_the_compartment_rested() {
        let Some(_turn) = hypervisor() else { return };
        for _ in 0..20 {
            let (compartment, _text, data) = with_a_page_that_goes();
            let mut first = swaps(&compartment, 0, OLD);
            assert_eq!(first.run().unwrap(), Exit::Syscall);
            // Only what the code uses is attached again from here on, and it uses none of the compartment's
            // own pages.
            assert!(compartment.rest(std::time::Duration::ZERO).unwrap());
            first.set(&[(Reg::Rip, Value::Word(CODE))]).unwrap();
            assert_eq!(first.run().unwrap(), Exit::Syscall);
            goes(&data);
            let later = swaps(&compartment, 0, WROTE);
            first.sits_beside(&later);
            assert_eq!(compartment.processors(), 2);
            a_later_thread_has_the_new_page(later, &data);
        }
    }

    #[test]
    fn x_fr2_a_later_thread_reaches_no_page_that_went_while_the_others_run() {
        let Some(_turn) = hypervisor() else { return };
        for _ in 0..20 {
            let (compartment, _text, data) = with_a_page_that_goes();
            let (says, place) = std::sync::mpsc::channel();
            std::thread::scope(|scope| {
                let runs = scope.spawn(|| {
                    let mut first = swaps(&compartment, STAYS, OLD);
                    says.send(first.place()).unwrap();
                    first.run().unwrap()
                });
                // SAFETY: the page behind is there, and the code writes one byte of it.
                while unsafe { data.start.add(PAGE as usize).read_volatile() } == 0 {
                    std::thread::yield_now();
                }
                goes(&data);
                a_later_thread_has_the_new_page(swaps(&compartment, 0, WROTE), &data);
                assert_eq!(compartment.processors(), 2);
                assert!(!runs.is_finished(), "it goes on by itself");
                compartment.stop(place.recv().unwrap()).unwrap();
                assert_eq!(runs.join().unwrap(), Exit::Stopped);
            });
        }
    }

    use crate::door::Door;
    use crate::inside::{Kernel, PIECE};

    /// Where the test kernel's data is in its memory.
    const DATA: u64 = 2 << 30;

    /// A kernel with a piece that holds `code`, one of read-only data, and one of data.
    fn kernel_with(code: &[u8]) -> (Kernel, [Pages; 3]) {
        let kernel = Kernel {
            base: 0x12_3456_0000,
            len: 3 << 30,
            code: 0..PIECE,
            constants: PIECE..2 * PIECE,
            maps: None,
        };
        let mut pieces = [(); 3].map(|()| Pages::new(PIECE as usize));
        pieces[0].bytes_mut()[..code.len()].copy_from_slice(code);
        (kernel, pieces)
    }

    /// Has the thread stand at the start of the kernel's code, in ring 0 and with the kernel's page
    /// tables, with `rbx` for the code to use.
    fn enter_kernel(thread: &crate::Thread, kernel: &Kernel, rbx: u64) {
        thread
            .set(&[
                (Reg::Cr3, Value::Word(crate::inside::TOP)),
                (Reg::Cs, Value::Segment(crate::x86_64::RING0_CODE)),
                (Reg::Ss, Value::Segment(crate::x86_64::RING0_DATA)),
                (Reg::Rip, Value::Word(kernel.base)),
                (Reg::Rbx, Value::Word(rbx)),
            ])
            .unwrap();
    }

    /// Has `theirs`, a pool as another process opens it, have the piece of `maker` at `piece`.
    fn give_to(maker: &dsx_memory::Pool, theirs: &dsx_memory::Pool, piece: u64) {
        use windows_sys::Win32::Foundation::{DuplicateHandle, DUPLICATE_SAME_ACCESS, HANDLE};
        use windows_sys::Win32::System::Threading::GetCurrentProcess;
        let (handle, _) = maker.piece(piece).unwrap();
        let mut own = std::ptr::null_mut();
        // SAFETY: the handle is the maker's, and the new one is given to the other pool alone.
        unsafe {
            let (me, from) = (GetCurrentProcess(), handle as HANDLE);
            let made = DuplicateHandle(me, from, me, &mut own, 0, 0, DUPLICATE_SAME_ACCESS);
            assert_ne!(made, 0);
            theirs.give(piece, own as usize).unwrap();
        }
    }

    /// Whether `pool` holds just `pages` of the piece at `piece` right after `act`. It says what is in the
    /// process's working set, which the host may make smaller at any moment, as when its memory is short: what
    /// `act` brought in may be out again by the look. So it is done a few times, and has to be so once.
    fn holds_after(
        pool: &dsx_memory::Pool,
        piece: u64,
        pages: u16,
        mut act: impl FnMut(),
    ) -> Result<(), String> {
        let mut seen = Vec::new();
        for _ in 0..10 {
            act();
            let held = pool.piece_held(piece);
            if held == pages {
                return Ok(());
            }
            seen.push(held);
        }
        Err(format!(
            "{pages:#b} was to be held at {piece:#x}, and it was {seen:x?}"
        ))
    }

    /// Taking up makes no page of a process's own out of one that all have: what the kernel's code writes
    /// after it is in the maker's memory and in another process's, and what the maker writes is what that
    /// code finds. So it is for code, for what is read alone, and for data.
    #[test]
    fn x_nfr4_what_is_taken_up_is_the_same_memory_for_every_process() {
        const VIEW: u64 = dsx_memory::VIEW;
        // mov rax, [rbx]; inc rax; mov [rbx], rax; hlt
        const ADDS: [u8; 10] = [0x48, 0x8B, 0x03, 0x48, 0xFF, 0xC0, 0x48, 0x89, 0x03, 0xF4];
        const HALTED: Exit = Exit::Fault { vector: 13 };
        const TO_READ: u64 = PIECE;
        const TO_WRITE: u64 = 2 * PIECE;
        let Some(_turn) = hypervisor() else {
            return;
        };
        let (kernel, _) = kernel_with(&[]);
        let compartment = crate::Compartment::resting_with(kernel.clone()).unwrap();
        let Some(compartment) = compartment else {
            eprintln!("skipped: this processor has too few addresses");
            return;
        };
        let maker = dsx_memory::Pool::create(4 * VIEW).unwrap();
        maker.commit(0, 4 * VIEW).unwrap();
        let [theirs, others] = [(); 2].map(|()| dsx_memory::Pool::open(maker.len()).unwrap());
        maker.write(0, &ADDS).unwrap();
        let set = |at: u64, word: u64| maker.write(at, &word.to_le_bytes()).unwrap();
        for at in [TO_READ, TO_WRITE, TO_WRITE + dsx_memory::PAGE] {
            set(at, 40);
        }
        for piece in [0, TO_READ, TO_WRITE] {
            give_to(&maker, &theirs, piece);
            give_to(&maker, &others, piece);
            // SAFETY: the pool outlives the last run of the compartment's thread.
            unsafe { compartment.attach_kernel(piece, theirs.address(piece), VIEW as usize) }
                .unwrap();
        }
        // A compartment that rests has nothing to take up.
        let _awake = compartment.awake().unwrap();
        let mut thread = compartment.thread(0x40_0000, 0x60_0000).unwrap();
        // The pages that were written above. The maker's process says which it holds, and may hold fewer.
        let all = [(0, 0b1), (TO_READ, 0b1), (TO_WRITE, 0b11)];
        holds_after(&theirs, TO_WRITE, 0b11, || compartment.take_up_kernel(&all))
            .expect("it is taken up");
        let word = |pool: &dsx_memory::Pool, at: u64| {
            let mut bytes = [0; 8];
            pool.read(at, &mut bytes).unwrap();
            u64::from_le_bytes(bytes)
        };
        for at in [TO_WRITE, TO_WRITE + dsx_memory::PAGE] {
            enter_kernel(&thread, &kernel, kernel.base + at);
            assert_eq!(thread.run().unwrap(), HALTED);
            assert_eq!(
                [&maker, &theirs, &others].map(|pool| word(pool, at)),
                [41; 3]
            );
            set(at, 100);
            enter_kernel(&thread, &kernel, kernel.base + at);
            assert_eq!(thread.run().unwrap(), HALTED);
            assert_eq!(
                [&maker, &theirs, &others].map(|pool| word(pool, at)),
                [101; 3]
            );
        }
        // None of the piece is named, as where its maker's process holds none of it just then, and nothing changes.
        compartment.take_up_kernel(&[(TO_WRITE, 0), (TO_READ, 0)]);
        enter_kernel(&thread, &kernel, kernel.base + TO_WRITE);
        assert_eq!(thread.run().unwrap(), HALTED);
        assert_eq!(
            [&maker, &theirs, &others].map(|pool| word(pool, TO_WRITE)),
            [102; 3]
        );
        // What is read alone is read as the maker has it, and the write behind that is refused.
        for value in [40, 70] {
            set(TO_READ, value);
            enter_kernel(&thread, &kernel, kernel.base + TO_READ);
            assert_ne!(thread.run().unwrap(), HALTED);
            assert_eq!(thread.kernel_registers().unwrap()[0], value + 1);
            assert_eq!(
                [&maker, &others].map(|pool| word(pool, TO_READ)),
                [value; 2]
            );
        }
        // The maker's code is what runs: dec rax.
        maker.write(3, &[0x48, 0xFF, 0xC8]).unwrap();
        enter_kernel(&thread, &kernel, kernel.base + TO_WRITE);
        assert_eq!(thread.run().unwrap(), HALTED);
        assert_eq!([&maker, &others].map(|pool| word(pool, TO_WRITE)), [101; 2]);
        drop(thread);
        for piece in [0, TO_READ, TO_WRITE] {
            compartment.detach_kernel(piece, VIEW as usize).unwrap();
        }
    }

    /// A page of the kernel's memory that a program has is where that memory is in the compartment: more of
    /// them, wherever they lie, are nothing more to attach. The program reaches each for as long as the
    /// kernel says so, and what took the place of one that went is not there for it.
    #[test]
    fn nfr4_a_programs_pages_of_the_kernels_memory_need_no_attachment_of_their_own() {
        const VIEW: u64 = dsx_memory::VIEW;
        const PAGE: u64 = dsx_memory::PAGE;
        const PIECES: u64 = 24;
        const CODE_AT: u64 = 0x40_0000;
        const DATA_AT: u64 = 0x60_0000;
        // mov rax, [rbx]; mov [rbx + 8], rax; ud2
        use dsx_memory::Attach;
        const COPIES: [u8; 9] = [0x48, 0x8B, 0x03, 0x48, 0x89, 0x43, 0x08, 0x0F, 0x0B];
        const DONE: Exit = Exit::Fault { vector: 6 };
        let Some(_turn) = hypervisor() else {
            return;
        };
        let maker = dsx_memory::Pool::create(32 * VIEW).unwrap();
        maker.commit(0, maker.len()).unwrap();
        let theirs = dsx_memory::Pool::open(maker.len()).unwrap();
        let kernel = Kernel {
            base: 0x12_3456_0000,
            len: maker.len(),
            code: 0..PIECE,
            constants: PIECE..2 * PIECE,
            maps: None,
        };
        let Some(compartment) = crate::Compartment::resting_with(kernel).unwrap() else {
            eprintln!("skipped: this processor has too few addresses");
            return;
        };
        let mut text = Pages::new(COPIES.len());
        text.bytes_mut()[..COPIES.len()].copy_from_slice(&COPIES);
        let (memory, len) = (text.bytes_mut().as_mut_ptr(), text.len());
        // SAFETY: the pages and the pool, which has all its addresses, outlive the compartment's last run.
        unsafe {
            (compartment.attach(CODE_AT, memory, len, Access::READ_EXECUTE)).unwrap();
            compartment.shares_kernel(theirs.address(0));
        }
        let attach = |guest: u64, at: u64, access| {
            let piece = at - at % VIEW;
            let memory = dsx_memory::Memory {
                base: theirs.address(piece),
                len: VIEW,
                write: true,
            };
            // SAFETY: as above.
            unsafe { Attach::attach(&compartment, guest, memory, at - piece, PAGE, access) }
                .unwrap();
        };
        let set = |at: u64, word: u64| maker.write(at, &word.to_le_bytes()).unwrap();
        let of = |piece: u64| (2 + piece) * VIEW + piece % 16 * PAGE;
        let attached = || compartment.host.attached_from(0);
        // The first entries make the page tables.
        give_to(&maker, &theirs, 2 * VIEW);
        attach(DATA_AT, of(0), Access::READ_WRITE);
        assert!(compartment.has_kernel(2 * VIEW));
        let before = attached();
        for piece in 0..PIECES {
            if piece != 0 {
                give_to(&maker, &theirs, (2 + piece) * VIEW);
            }
            set(of(piece), 0xA000 + piece);
            attach(DATA_AT + piece * PAGE, of(piece), Access::READ_WRITE);
        }
        Attach::settle(&compartment).unwrap();
        assert_eq!(attached(), before, "a page came with an attachment");

        let mut thread = compartment.thread(CODE_AT, 0x70_0000).unwrap();
        let word = |at: u64| {
            let mut bytes = [0; 8];
            maker.read(at, &mut bytes).unwrap();
            u64::from_le_bytes(bytes)
        };
        let goes = |thread: &mut crate::Thread, piece: u64| {
            let to = DATA_AT + piece * PAGE;
            (thread.set(&[
                (Reg::Rip, Value::Word(CODE_AT)),
                (Reg::Rbx, Value::Word(to)),
            ]))
            .unwrap();
            thread.run().unwrap()
        };
        for piece in 0..PIECES {
            assert_eq!(goes(&mut thread, piece), DONE);
            assert_eq!(word(of(piece) + 8), 0xA000 + piece);
        }
        // The first thread came with the page that its slot is in, and the pages with nothing still.
        let new = |before: &[(u64, u64)]| -> Vec<(u64, u64)> {
            let now = attached().into_iter();
            now.filter(|one| !before.contains(one)).collect()
        };
        assert_eq!(new(&before), [(crate::inside::SLOTS, PAGE)]);
        let before = attached();
        let refused = |piece: u64, write: bool| Exit::Memory {
            address: DATA_AT + piece * PAGE + if write { 8 } else { 0 },
            write,
            execute: false,
        };
        // To read alone.
        attach(DATA_AT + PAGE, of(1), Access::READ);
        Attach::settle(&compartment).unwrap();
        assert_eq!(goes(&mut thread, 1), refused(1, true));
        // One goes, and the kernel has other memory there.
        Attach::detach(&compartment, DATA_AT, PAGE).unwrap();
        Attach::settle(&compartment).unwrap();
        theirs.take(2 * VIEW).unwrap();
        maker.give_back(2 * VIEW, VIEW).unwrap();
        maker.commit(2 * VIEW, VIEW).unwrap();
        set(of(0), 0xB000);
        give_to(&maker, &theirs, 2 * VIEW);
        assert_eq!(goes(&mut thread, 0), refused(0, false));
        attach(DATA_AT, of(0), Access::READ_WRITE);
        Attach::settle(&compartment).unwrap();
        assert_eq!(goes(&mut thread, 0), DONE);
        assert_eq!(word(of(0) + 8), 0xB000);
        // A page whose memory went is the program's own to touch, by its own address.
        theirs.take(3 * VIEW).unwrap();
        assert_eq!(goes(&mut thread, 1), refused(1, false));
        assert_eq!(attached(), before, "a page came with an attachment");
        // What the kernel only reads has a place of its own for a program.
        set(VIEW, 0xC000);
        give_to(&maker, &theirs, VIEW);
        attach(DATA_AT, VIEW, Access::READ_WRITE);
        Attach::settle(&compartment).unwrap();
        let inside = &compartment.kernel.as_ref().unwrap().inside;
        let its = new(&before);
        assert!(
            matches!(its[..], [(at, VIEW)] if !inside.has(at)),
            "{its:x?} came with it"
        );
        assert_eq!(goes(&mut thread, 0), DONE);
        assert_eq!(word(VIEW + 8), 0xC000);
    }

    /// A page of the kernel's that nobody used has no memory, and to take it up would give it some.
    #[test]
    fn x_nfr4_the_pages_of_a_piece_that_are_named_are_taken_up_and_no_other_comes_to_be() {
        const VIEW: u64 = dsx_memory::VIEW;
        const PAGE: u64 = dsx_memory::PAGE;
        let Some(_turn) = hypervisor() else {
            return;
        };
        let (kernel, _pieces) = kernel_with(&[0xF4]);
        let compartment = crate::Compartment::resting_with(kernel).unwrap();
        let Some(compartment) = compartment else {
            eprintln!("skipped: this processor has too few addresses");
            return;
        };
        let _awake = compartment.awake().unwrap();
        let maker = dsx_memory::Pool::create(4 * VIEW).unwrap();
        let theirs = dsx_memory::Pool::open(maker.len()).unwrap();
        maker.commit(2 * VIEW, 2 * VIEW).unwrap();
        let used = |piece: u64| {
            for page in [0, 1, 5] {
                maker.write(piece + page * PAGE, b"used").unwrap();
            }
        };
        for piece in [2 * VIEW, 3 * VIEW] {
            used(piece);
            give_to(&maker, &theirs, piece);
        }
        const THERE: u16 = 0b10_0011;
        holds_after(&maker, 2 * VIEW, THERE, || used(2 * VIEW)).unwrap();
        assert_eq!(theirs.piece_held(2 * VIEW), 0);
        // SAFETY: the pool outlives the compartment's use of it, which ends with this test.
        unsafe { compartment.attach_kernel(2 * VIEW, theirs.address(2 * VIEW), VIEW as usize) }
            .unwrap();
        // What the process holds beside those that were named would be more than these each time.
        holds_after(&theirs, 2 * VIEW, THERE, || {
            compartment.take_up_kernel(&[(2 * VIEW, THERE), (3 * VIEW, THERE)])
        })
        .unwrap();
        assert_eq!(theirs.piece_held(3 * VIEW), 0, "it is not attached");
        compartment.detach_kernel(2 * VIEW, VIEW as usize).unwrap();
    }

    #[test]
    fn x_fr2_the_kernels_code_reaches_its_memory_at_its_own_addresses_once_attached() {
        // mov rax, [rbx]; inc rax; mov [rbx], rax; hlt
        const ADDS: &[u8] = &[0x48, 0x8B, 0x03, 0x48, 0xFF, 0xC0, 0x48, 0x89, 0x03, 0xF4];
        // A `hlt` that is not the system call target's is told as a fault.
        const HALTED: Exit = Exit::Fault { vector: 13 };
        let Some(_turn) = hypervisor() else {
            return;
        };
        let (kernel, mut pieces) = kernel_with(ADDS);
        let compartment = crate::Compartment::resting_with(kernel.clone());
        let Some(compartment) = compartment.unwrap() else {
            eprintln!("skipped: this processor has too few addresses");
            return;
        };
        let mut thread = compartment.thread(0x40_0000, 0x60_0000).unwrap();
        let attach = |from: u64, pages: &mut Pages| {
            let memory = pages.bytes_mut().as_mut_ptr();
            // SAFETY: the pieces outlive the thread's last run.
            unsafe { compartment.attach_kernel(from, memory, PIECE as usize) }.unwrap();
        };
        pieces[2].bytes_mut()[8..16].copy_from_slice(&41u64.to_le_bytes());

        // Nothing of the kernel's is there before it is attached, and the thread says so.
        enter_kernel(&thread, &kernel, kernel.base + DATA + 8);
        assert!(matches!(thread.run().unwrap(), Exit::Broken { .. }));
        attach(0, &mut pieces[0]);
        assert!(matches!(thread.run().unwrap(), Exit::Broken { .. }));
        // It goes on with the instruction that reached for it.
        attach(DATA, &mut pieces[2]);
        assert_eq!(thread.run().unwrap(), HALTED);
        assert_eq!(thread.get(&[Reg::Rax]).unwrap(), [42]);
        assert_eq!(pieces[2].bytes()[8..16], 42u64.to_le_bytes());
        let cost = compartment.kernel_cost().unwrap();
        assert_eq!((cost.attached, cost.wide_ranges), (2 * PIECE, 2));

        // A rest takes nothing away, and what is detached is gone.
        drop(thread);
        assert!(compartment.rest(std::time::Duration::ZERO).unwrap());
        let mut thread = compartment.thread(0x40_0000, 0x60_0000).unwrap();
        enter_kernel(&thread, &kernel, kernel.base + DATA + 8);
        assert_eq!(thread.run().unwrap(), HALTED);
        assert_eq!(pieces[2].bytes()[8..16], 43u64.to_le_bytes());
        compartment.detach_kernel(DATA, PIECE as usize).unwrap();
        enter_kernel(&thread, &kernel, kernel.base + DATA + 8);
        assert!(matches!(thread.run().unwrap(), Exit::Broken { .. }));

        // So is every page of a piece that the process lets go of.
        attach(DATA, &mut pieces[2]);
        assert!(compartment.has_kernel(DATA));
        let gone = dsx_memory::Memory {
            base: pieces[2].bytes_mut().as_mut_ptr(),
            len: PIECE,
            write: true,
        };
        compartment.release(gone).unwrap();
        assert!(!compartment.has_kernel(DATA) && compartment.has_kernel(0));
        for page in (0..PIECE).step_by(4096) {
            enter_kernel(&thread, &kernel, kernel.base + DATA + page);
            assert!(matches!(thread.run().unwrap(), Exit::Broken { .. }));
        }
    }

    /// A thread may wait where the kernel's code left the compartment, with all that it has there. It goes on
    /// at that place when the partition went meanwhile.
    #[test]
    fn nfr1_a_thread_in_the_kernels_code_goes_on_there_after_the_partition_went() {
        const LEAVES: usize = 10;
        #[rustfmt::skip]
        const CODE: &[u8] = &[
            // mov rax, [rbx]; inc rax; mov [rbx], rax; hlt
            0x48, 0x8B, 0x03, 0x48, 0xFF, 0xC0, 0x48, 0x89, 0x03, 0xF4,
            // swapgs; add rax, r15; add rax, gs:[0]; mov [rbx], rax; hlt
            0x0F, 0x01, 0xF8, 0x4C, 0x01, 0xF8,
            0x65, 0x48, 0x03, 0x04, 0x25, 0, 0, 0, 0,
            0x48, 0x89, 0x03, 0xF4,
        ];
        const HALTED: Exit = Exit::Fault { vector: 13 };
        const BEHIND_GS: usize = 64;
        let Some(_turn) = hypervisor() else {
            return;
        };
        let (kernel, mut pieces) = kernel_with(CODE);
        let compartment = crate::Compartment::resting_with(kernel.clone());
        let Some(compartment) = compartment.unwrap() else {
            eprintln!("skipped: this processor has too few addresses");
            return;
        };
        pieces[2].bytes_mut()[BEHIND_GS..][..8].copy_from_slice(&1000u64.to_le_bytes());
        for (from, piece) in [(0, 0), (DATA, 2)] {
            let memory = pieces[piece].bytes_mut().as_mut_ptr();
            // SAFETY: the pieces outlive the threads' last run.
            unsafe { compartment.attach_kernel(from, memory, PIECE as usize) }.unwrap();
        }
        let threads = [(); 3].map(|()| compartment.thread(0x40_0000, 0x60_0000).unwrap());
        let mut threads: Vec<_> = (1u64..).zip(threads).collect();
        for _ in 0..3 {
            for (number, thread) in &mut threads {
                enter_kernel(thread, &kernel, kernel.base + DATA + 8 * *number);
                let behind = kernel.base + DATA + BEHIND_GS as u64;
                (thread.set(&[
                    (Reg::R15, Value::Word(100 * *number)),
                    (Reg::KernelGsBase, Value::Word(behind)),
                ]))
                .unwrap();
                assert_eq!(thread.run().unwrap(), HALTED);
                let next = kernel.base + LEAVES as u64;
                thread.set(&[(Reg::Rip, Value::Word(next))]).unwrap();
            }
            assert!(compartment.rest(std::time::Duration::ZERO).unwrap());
            for (number, thread) in &mut threads {
                assert_eq!(thread.run().unwrap(), HALTED, "thread {number}");
                let place = 8 * *number as usize;
                // SAFETY: the code that writes there does not run now.
                let cell = unsafe {
                    let data = pieces[2].bytes().as_ptr().add(place);
                    data.cast::<u64>().read_volatile()
                };
                assert_eq!(cell, 1 + 100 * *number + 1000, "thread {number}");
                pieces[2].bytes_mut()[place..][..8].fill(0);
            }
        }
    }

    #[test]
    fn x_fr2_a_program_reaches_nothing_of_the_kernels_and_the_kernel_writes_its_data_alone() {
        // mov [rbx], rbx; hlt
        const WRITES: &[u8] = &[0x48, 0x89, 0x1B, 0xF4];
        const CODE_AT: u64 = 0x40_0000;
        let Some(_turn) = hypervisor() else {
            return;
        };
        let (kernel, mut pieces) = kernel_with(WRITES);
        let compartment = crate::Compartment::resting_with(kernel.clone());
        let Some(compartment) = compartment.unwrap() else {
            eprintln!("skipped: this processor has too few addresses");
            return;
        };
        let mut text = Pages::new(WRITES.len());
        text.bytes_mut()[..WRITES.len()].copy_from_slice(WRITES);
        let mut thread = compartment.thread(CODE_AT, 0x60_0000).unwrap();
        for (pages, from) in pieces.iter_mut().zip([0, PIECE, DATA]) {
            let memory = pages.bytes_mut().as_mut_ptr();
            // SAFETY: the pieces outlive the thread's last run.
            unsafe { compartment.attach_kernel(from, memory, PIECE as usize) }.unwrap();
        }
        let (memory, len) = (text.bytes_mut().as_mut_ptr(), text.len());
        // SAFETY: as above.
        unsafe { compartment.attach(CODE_AT, memory, len, Access::READ_EXECUTE) }.unwrap();

        let refused = |address| Exit::Memory {
            address,
            write: true,
            execute: false,
        };
        for from in [0, PIECE, DATA] {
            let address = kernel.base + from;
            thread.begin(CODE_AT, 0x60_0000).unwrap();
            thread.set(&[(Reg::Rbx, Value::Word(address))]).unwrap();
            assert_eq!(thread.run().unwrap(), refused(address));
        }
        for from in [0, PIECE] {
            let address = kernel.base + from;
            enter_kernel(&thread, &kernel, address);
            assert_eq!(thread.run().unwrap(), refused(address));
        }
        enter_kernel(&thread, &kernel, kernel.base + DATA);
        assert_eq!(thread.run().unwrap(), Exit::Fault { vector: 13 });
    }

    #[test]
    fn x_fr33_the_kernels_code_has_the_programs_memory_with_the_programs_rights() {
        // mov rax, [rbx]; inc rax; mov [rbx], rax; hlt
        const ADDS: &[u8] = &[0x48, 0x8B, 0x03, 0x48, 0xFF, 0xC0, 0x48, 0x89, 0x03, 0xF4];
        const WINDOW: u64 = 0xFFFF_8000_0000_0000;
        let Some(_turn) = hypervisor() else {
            return;
        };
        let (kernel, mut pieces) = kernel_with(ADDS);
        let compartment = crate::Compartment::resting_with(kernel.clone());
        let Some(compartment) = compartment.unwrap() else {
            eprintln!("skipped: this processor has too few addresses");
            return;
        };
        let mut thread = compartment.thread(0x40_0000, 0x60_0000).unwrap();
        let memory = pieces[0].bytes_mut().as_mut_ptr();
        // SAFETY: the piece outlives the thread's last run.
        unsafe { compartment.attach_kernel(0, memory, PIECE as usize) }.unwrap();
        let mut data = Pages::new(4096);
        let len = data.len();
        let refused = |address, write| Exit::Memory {
            address,
            write,
            execute: false,
        };
        // A low address, one in the middle, and one where programs have their stacks.
        for (count, at) in (0u64..).zip([0x60_0000, 0x7123_4567_8000, 0x7FFF_1234_5000]) {
            enter_kernel(&thread, &kernel, WINDOW + at);
            assert_eq!(thread.run().unwrap(), refused(WINDOW + at, false));
            for (access, sum) in [(Access::READ_WRITE, count + 1), (Access::READ, count + 1)] {
                // SAFETY: as above.
                unsafe { compartment.attach(at, data.bytes_mut().as_mut_ptr(), len, access) }
                    .unwrap();
                enter_kernel(&thread, &kernel, WINDOW + at);
                let left = thread.run().unwrap();
                match access.write {
                    true => assert_eq!(left, Exit::Fault { vector: 13 }),
                    false => assert_eq!(left, refused(WINDOW + at, true)),
                }
                assert_eq!(word(&data, 0), sum);
            }
            compartment.detach(at, len).unwrap();
            enter_kernel(&thread, &kernel, WINDOW + at);
            assert_eq!(thread.run().unwrap(), refused(WINDOW + at, false));
        }
    }

    /// The value a place in the kernel's data starts with, `at` bytes from where that begins.
    fn word(pages: &Pages, at: usize) -> u64 {
        u64::from_le_bytes(pages.bytes()[at..at + 8].try_into().unwrap())
    }

    /// Where the thread's registers end on its kernel stack, the word that says where it is, and
    /// what the kernel's code writes when it leaves, from the start of the test kernel's data.
    const STACK: u64 = 0x2008;
    const STATE: u64 = 0x3000;
    const LEFT: u64 = 0x4000;

    /// Runs `test` with a thread whose program is `program` and whose calls enter `code`, at the
    /// start of the kernel's memory.
    fn with_door(
        code: &[u8],
        program: &[u8],
        test: impl FnOnce(&crate::Compartment, &mut crate::Thread, &Kernel, &Pages),
    ) {
        const CODE_AT: u64 = 0x40_0000;
        let Some(_turn) = hypervisor() else {
            return;
        };
        let (kernel, mut pieces) = kernel_with(code);
        let compartment = crate::Compartment::resting_with(kernel.clone());
        let Some(compartment) = compartment.unwrap() else {
            eprintln!("skipped: this processor has too few addresses");
            return;
        };
        let mut text = Pages::new(program.len());
        text.bytes_mut()[..program.len()].copy_from_slice(program);
        for (pages, from) in pieces.iter_mut().zip([0, PIECE, DATA]) {
            let memory = pages.bytes_mut().as_mut_ptr();
            // SAFETY: the pieces outlive the thread's last run.
            unsafe { compartment.attach_kernel(from, memory, PIECE as usize) }.unwrap();
        }
        let (memory, len) = (text.bytes_mut().as_mut_ptr(), text.len());
        // SAFETY: as above.
        unsafe { compartment.attach(CODE_AT, memory, len, Access::READ_EXECUTE) }.unwrap();
        let mut thread = compartment.thread(CODE_AT, 0x60_0000).unwrap();
        let data = kernel.base + DATA;
        thread
            .open(Door {
                stack: data + STACK,
                state: data + STATE,
                enter: kernel.base,
            })
            .unwrap();
        test(&compartment, &mut thread, &kernel, &pieces[2]);
        drop(thread);
    }

    /// syscall; ud2
    const CALLS: &[u8] = &[0x0F, 0x05, 0x0F, 0x0B];
    const RETURNED: Exit = Exit::Fault { vector: 6 };

    #[test]
    fn x_fr1_a_call_is_answered_by_the_kernels_code_without_leaving_the_compartment() {
        // mov rax, [rdi + 80]; add rax, [rdi + 112]; mov [rdi + 80], rax; ret
        const ADDS: &[u8] = &[
            0x48, 0x8B, 0x47, 0x50, 0x48, 0x03, 0x47, 0x70, 0x48, 0x89, 0x47, 0x50, 0xC3,
        ];
        with_door(ADDS, CALLS, |_, thread, _, data| {
            let mut before = thread.frame().unwrap();
            for (index, word) in before.iter_mut().enumerate() {
                // Every register but where the thread is, its stack, its flags and the two bases.
                if ![4, 16, 17, 18, 19].contains(&index) {
                    *word = 0x1000 + index as u64;
                }
            }
            before[4] = 0x60_0000;
            before[18] = 0x7000;
            before[19] = 0x8000;
            thread.set_frame(&before).unwrap();
            assert_eq!(thread.run().unwrap(), RETURNED);
            let after = thread.frame().unwrap();
            let mut expected = before;
            expected[0] = before[0] + before[7];
            expected[16] = before[16] + 2;
            // `syscall` itself changes these two.
            expected[1] = expected[16];
            expected[11] = after[17] & !crate::x86_64::RESUME_FLAG;
            expected[17] = after[17];
            assert_eq!(after, expected);
            // The registers were on its kernel stack: the end is ss, and before it the stack.
            assert_eq!(word(data, STACK as usize - 8), 0x1B);
            assert_eq!(word(data, STACK as usize - 16), 0x60_0000);
            assert_eq!(word(data, STATE as usize) as u32, crate::door::USER);
        });
    }

    /// The process's tables and the kernel's have numbers that go with them, and nothing else has.
    #[test]
    fn x_fr2_the_programs_tables_and_the_kernels_never_have_one_number() {
        let mut all = std::collections::BTreeSet::new();
        for pair in 0..PAIRS {
            for table in [TOP_TABLE, crate::inside::TOP] {
                let cr3 = numbered(table, pair);
                assert_eq!(cr3 & TABLES, table);
                assert!(all.insert(cr3 & !TABLES), "{cr3:#x}");
                // One that has a number already gets the other in its place.
                assert_eq!(numbered(numbered(table, 5), pair), cr3);
            }
        }
        assert_eq!(all.len(), 1 << 12);
    }

    /// Neither the program nor the kernel's code finds a page that was replaced, however often that is.
    #[test]
    fn x_fr33_what_a_page_was_is_forgotten_by_the_program_and_the_kernels_code() {
        const WINDOW: u64 = 0xFFFF_8000_0000_0000;
        const AT: u64 = 0x50_0000;
        // mov rbx, [rsi]; syscall; mov rdx, [rsi]; ud2
        const READS: &[u8] = &[0x48, 0x8B, 0x1E, 0x0F, 0x05, 0x48, 0x8B, 0x16, 0x0F, 0x0B];
        let opened = crate::door::guards() & 1 << 21 != 0;
        // mov rcx, [rdi + 104]; mov rax, WINDOW; stac; mov rax, [rax + rcx]; clac; mov [rdi + 80], rax; ret
        let mut code = vec![0x48, 0x8B, 0x4F, 0x68, 0x48, 0xB8];
        code.extend(WINDOW.to_le_bytes());
        code.extend(if opened { &[0x0F, 0x01, 0xCB][..] } else { &[] });
        code.extend([0x48, 0x8B, 0x04, 0x08]);
        code.extend(if opened { &[0x0F, 0x01, 0xCA][..] } else { &[] });
        code.extend([0x48, 0x89, 0x47, 0x50, 0xC3]);
        let mut pages = [Pages::new(4096), Pages::new(4096)];
        for (page, says) in pages.iter_mut().zip([7u64, 8]) {
            page.bytes_mut()[..8].copy_from_slice(&says.to_le_bytes());
        }
        with_door(&code, READS, |compartment, thread, _, _| {
            let mut before = thread.frame().unwrap();
            before[6] = AT;
            // Every number is used, and then the first ones again.
            for turn in 0..usize::from(PAIRS) + 3 {
                let page = &mut pages[turn % 2];
                let (memory, len) = (page.bytes_mut().as_mut_ptr(), page.len());
                // SAFETY: the pages outlive the thread's last run.
                unsafe { compartment.attach(AT, memory, len, Access::READ) }.unwrap();
                compartment.settle().unwrap();
                thread.set_frame(&before).unwrap();
                assert_eq!(thread.run().unwrap(), RETURNED);
                let after = thread.frame().unwrap();
                let says = 7 + turn as u64 % 2;
                assert_eq!([after[0], after[2], after[3]], [says; 3], "turn {turn}");
            }
            if !has_numbers() || REFUSED.load(Ordering::Relaxed) {
                eprintln!("this computer's hypervisor gives address spaces no numbers");
            }
        });
    }

    /// What work that is over noted on the thread's stack is not there for the next: not for a call, and
    /// not for a touch.
    #[test]
    fn x_fr33_the_kernels_work_begins_without_the_note_of_the_work_before() {
        let note = (crate::door::REGISTERS_LEN + crate::door::NOTE) as u32;
        // mov rax, [rdi + note]; mov [rdi + 80], rax; mov qword [rdi + note], 7; ret
        let mut code = vec![0x48, 0x8B, 0x87];
        code.extend(note.to_le_bytes());
        code.extend([0x48, 0x89, 0x47, 0x50, 0x48, 0xC7, 0x87]);
        code.extend(note.to_le_bytes());
        code.extend([7, 0, 0, 0, 0xC3]);
        let noted = (STACK + crate::door::NOTE) as usize;
        with_door(&code, CALLS, |_, thread, _, data| {
            let before = thread.frame().unwrap();
            for _ in 0..2 {
                thread.set_frame(&before).unwrap();
                assert_eq!(thread.run().unwrap(), RETURNED);
                assert_eq!(thread.frame().unwrap()[0], 0);
                assert_eq!(word(data, noted), 7);
            }
        });
        with_door(&code, TOUCHES, |_, thread, _, data| {
            for _ in 0..2 {
                touching(thread);
                thread.hears_touches(true);
                assert_eq!(thread.run().unwrap(), Exit::Touched);
                assert_eq!(thread.frame().unwrap()[0], 0);
                assert_eq!(word(data, noted), 7);
            }
        });
    }

    #[test]
    fn x_fr33_a_call_that_changed_the_memory_leaves_once_before_the_program_goes_on() {
        // or qword ptr gs:[96], 4; ret
        const ASKS: &[u8] = &[
            0x65, 0x48, 0x83, 0x0C, 0x25, 0x60, 0x00, 0x00, 0x00, 0x04, 0xC3,
        ];
        with_door(ASKS, CALLS, |compartment, thread, _, data| {
            let before = thread.frame().unwrap();
            assert_eq!(thread.run().unwrap(), Exit::Changed);
            // It is behind the call, with its own registers.
            let after = thread.frame().unwrap();
            assert_eq!(
                (after[16], after[4], after[3]),
                (before[16] + 2, before[4], before[3])
            );
            assert_eq!(word(data, STATE as usize) as u32, crate::door::USER);
            assert_eq!(thread.run().unwrap(), RETURNED);

            // With a stop it leaves behind the call as well, once for each at most.
            thread.set_frame(&before).unwrap();
            compartment.stop(thread.place()).unwrap();
            let mut left = Vec::new();
            loop {
                match thread.run().unwrap() {
                    // It goes on where it was.
                    Exit::KernelStopped => {}
                    RETURNED => break,
                    exit => left.push((exit, thread.frame().unwrap()[16])),
                }
            }
            assert!((1..=2).contains(&left.len()), "{left:x?}");
            assert_eq!(left[left.len() - 1].1, before[16] + 2, "{left:x?}");
        });
    }

    /// Notes the second argument and the third, and returns.
    fn notes_the_touch() -> Vec<u8> {
        // mov rax, there; mov [rax], rsi; mov [rax + 8], rdx; ret
        let mut code = vec![0x48, 0xB8];
        code.extend((0x12_3456_0000u64 + DATA + LEFT).to_le_bytes());
        code.extend([0x48, 0x89, 0x30, 0x48, 0x89, 0x50, 0x08, 0xC3]);
        code
    }

    /// mov [rax], rbx; ud2
    const TOUCHES: &[u8] = &[0x48, 0x89, 0x18, 0x0F, 0x0B];
    const TOUCHED_AT: u64 = 0x50_0000;
    const TOUCH: Exit = Exit::Memory {
        address: TOUCHED_AT + 8,
        write: true,
        execute: false,
    };

    fn touching(thread: &mut crate::Thread) -> [u64; crate::x86_64::FRAME.len()] {
        let mut frame = thread.frame().unwrap();
        for (index, word) in frame.iter_mut().enumerate() {
            if ![4, 16, 17, 18, 19].contains(&index) {
                *word = 0x1000 + index as u64;
            }
        }
        (frame[0], frame[17], frame[18], frame[19]) = (TOUCHED_AT + 8, 0x4D7, 0x7000, 0x8000);
        thread.set_frame(&frame).unwrap();
        thread.hears_touches(false);
        assert_eq!(thread.run().unwrap(), TOUCH);
        thread.frame().unwrap()
    }

    /// Where the thread stood as it left is only good until somebody has it go on elsewhere.
    #[test]
    fn x_fr33_a_thread_whose_registers_changed_after_a_touch_goes_on_with_those() {
        with_door(&notes_the_touch(), TOUCHES, |_, thread, _, data| {
            let mut frame = touching(thread);
            // Behind the instruction that touched, on another stack.
            (frame[4], frame[16]) = (0x5F_0000, frame[16] + 3);
            thread.set_frame(&frame).unwrap();
            thread.hears_touches(true);
            assert_eq!(thread.run().unwrap(), RETURNED);
            let after = thread.frame().unwrap();
            assert_eq!(
                (after[4], after[16], after[18], after[19]),
                (frame[4], frame[16], frame[18], frame[19])
            );
            assert_eq!(word(data, LEFT as usize), 0);

            // One register alone, and an interrupt: the others are those of its own code. The thread
            // is behind the instruction that touches, and goes back to it first.
            frame[16] -= 3;
            thread.set_frame(&frame).unwrap();
            let frame = touching(thread);
            thread.set(&[(Reg::Rcx, Value::Word(5))]).unwrap();
            assert!(thread.takes_interrupts().unwrap());
            assert_eq!(thread.run().unwrap(), TOUCH);
            assert_eq!(word(data, LEFT as usize), 1 << 63);
            assert_eq!(word(data, STACK as usize - 5 * 8), frame[16]);
            assert_eq!(word(data, STACK as usize - 2 * 8), frame[4]);
            let after = thread.frame().unwrap();
            assert_eq!((after[1], after[4], after[16]), (5, frame[4], frame[16]));
        });
    }

    /// Only a write to a page that is not there goes to the kernel's code. The host is told of the others,
    /// and the thread goes on where it was once it has what it touched.
    #[test]
    fn x_fr33_every_other_touch_is_told_to_the_host_with_the_thread_as_it_was() {
        // mov rbx, [rax]; mov [rax], rbx; ud2
        const PROGRAM: &[u8] = &[0x48, 0x8B, 0x18, 0x48, 0x89, 0x18, 0x0F, 0x0B];
        let told = |write, execute| Exit::Memory {
            address: TOUCHED_AT + 8,
            write,
            execute,
        };
        with_door(
            &notes_the_touch(),
            PROGRAM,
            |compartment, thread, _, data| {
                let mut page = Pages::new(PAGE as usize);
                page.bytes_mut()[8] = 7;
                let memory = page.bytes_mut().as_mut_ptr();
                let give = |access| {
                    // SAFETY: the page is taken away again before it goes.
                    unsafe { compartment.attach(TOUCHED_AT, memory, PAGE as usize, access) }
                        .unwrap();
                };
                let mut before = thread.frame().unwrap();
                (before[0], before[3], before[17]) = (TOUCHED_AT + 8, 3, 0x4D7);
                thread.set_frame(&before).unwrap();
                thread.hears_touches(true);
                let as_it_was = |thread: &crate::Thread, ip, rbx| {
                    let mut after = thread.frame().unwrap();
                    after[17] &= !crate::x86_64::RESUME_FLAG;
                    let mut expected = before;
                    (expected[3], expected[16]) = (rbx, ip);
                    assert_eq!(after, expected);
                };
                assert_eq!(thread.run().unwrap(), told(false, false));
                as_it_was(thread, before[16], 3);
                give(Access::READ);
                // The page is there, and is not to be written.
                assert_eq!(thread.run().unwrap(), told(true, false));
                as_it_was(thread, before[16] + 3, 7);
                give(Access::READ_WRITE);
                assert_eq!(thread.run().unwrap(), RETURNED);
                as_it_was(thread, before[16] + 6, 7);
                compartment.detach(TOUCHED_AT, PAGE as usize).unwrap();
                // Code that is not there.
                let mut frame = before;
                frame[16] = TOUCHED_AT + 8;
                thread.set_frame(&frame).unwrap();
                assert_eq!(thread.run().unwrap(), told(false, true));
                as_it_was(thread, TOUCHED_AT + 8, 3);
                assert_eq!(word(data, LEFT as usize), 0);
                assert_eq!(word(data, STATE as usize) as u32, crate::door::USER);
            },
        );
    }

    /// The kernel's code hears of a touch with none of the flags that the program chose, and the program has
    /// them again after it.
    #[test]
    fn x_fr33_a_touch_begins_the_kernels_code_with_flags_of_its_own() {
        // pushfq; pop rax; mov rcx, there; mov [rcx], rax; ret
        let mut code = vec![0x9C, 0x58, 0x48, 0xB9];
        code.extend((0x12_3456_0000u64 + DATA + LEFT).to_le_bytes());
        code.extend([0x48, 0x89, 0x01, 0xC3]);
        // Traps, interrupts, the direction, nested tasks and the alignment check.
        const CHANGED: u64 = 1 << 8 | 1 << 9 | 1 << 10 | 1 << 14 | 1 << 18;
        with_door(&code, TOUCHES, |_, thread, _, data| {
            let mut frame = thread.frame().unwrap();
            (frame[0], frame[17]) = (TOUCHED_AT + 8, 0x4_04D7);
            thread.set_frame(&frame).unwrap();
            thread.hears_touches(true);
            assert_eq!(thread.run().unwrap(), Exit::Touched);
            assert_eq!(word(data, LEFT as usize) & (CHANGED | 2), 2);
            let after = thread.frame().unwrap()[17];
            assert_eq!(after & !crate::x86_64::RESUME_FLAG, 0x4_04D7);
        });
    }

    /// Another thread of the processor's may have the address of its own fault there by the time that one
    /// goes on which was stopped before it read it. So it touches again.
    #[test]
    fn x_fr33_a_thread_stopped_before_it_read_the_address_touches_again_with_its_registers() {
        with_door(&notes_the_touch(), TOUCHES, |_, thread, _, data| {
            let way = crate::door::Doorway::get();
            let slot = thread.slot_of_test();
            for at in [way.fault, way.seen] {
                let mut before = touching(thread);
                (before[3], before[17]) = (3, 0x4D7);
                // As the processor leaves it there: the address is read and rax put away, or neither.
                // SAFETY: the slot is there as long as the compartment, and the thread does not run.
                unsafe {
                    let mut held = slot.read_volatile();
                    held.code = 0b110;
                    (held.ip, held.flags, held.sp) = (before[16], before[17], before[4]);
                    held.address = if at == way.seen { before[0] } else { 5 };
                    slot.write_volatile(held);
                }
                let mut there = before;
                (there[0], there[4]) = (if at == way.seen { 0x77 } else { before[0] }, 0);
                thread.set_frame(&there).unwrap();
                let left = thread.at_fault(Left::Stopped { at, flags: 2 }).unwrap();
                let (ip, flags) = (before[16], before[17]);
                assert!(
                    matches!(left, Some(Left::Stopped { at, flags: held }) if at == ip && held == flags)
                );
                assert_eq!(thread.frame().unwrap(), before);
                thread.hears_touches(true);
                assert_eq!(thread.run().unwrap(), Exit::Touched);
                assert_eq!(word(data, LEFT as usize + 8), TOUCHED_AT + 8);
            }
        });
    }

    /// Neither what the way in is made of nor the kernel's memory is a program's to use, and no instruction
    /// of a program's begins the way of a page fault.
    #[test]
    fn x_fr33_a_program_reaches_nothing_of_the_way_in_for_a_touch() {
        use crate::x86_64::{ENTRY_PAGE, RING0_BASE};
        with_door(&notes_the_touch(), TOUCHES, |_, thread, kernel, data| {
            let start = thread.frame().unwrap();
            thread.hears_touches(true);
            let page = RING0_BASE + ENTRY_PAGE;
            let slots = crate::door::SLOTS_BASE;
            for address in [
                page,
                page + 0x40,
                page + 0x1E0,
                page + 0x200,
                slots,
                slots + 80,
            ] {
                let mut frame = start;
                frame[0] = address;
                thread.set_frame(&frame).unwrap();
                let refused = Exit::Memory {
                    address,
                    write: true,
                    execute: false,
                };
                assert_eq!(thread.run().unwrap(), refused);
            }
            assert_eq!(word(data, LEFT as usize), 0);
            // Its own tables have nothing there: the kernel's code hears of a touch like any other.
            let mut frame = start;
            frame[0] = kernel.base + DATA + LEFT;
            thread.set_frame(&frame).unwrap();
            assert_eq!(thread.run().unwrap(), Exit::Touched);
            assert_eq!(word(data, LEFT as usize), 0b110);
            assert_eq!(word(data, LEFT as usize + 8), frame[0]);
        });
        // int 14; ud2
        with_door(
            &notes_the_touch(),
            &[0xCD, 0x0E, 0x0F, 0x0B],
            |_, thread, _, data| {
                thread.hears_touches(true);
                assert_eq!(thread.run().unwrap(), Exit::Fault { vector: 13 });
                assert_eq!(word(data, LEFT as usize), 0);
            },
        );
    }

    /// A page fault of the kernel's own code is told with the registers it had, and the same again when
    /// nothing was done for it.
    #[test]
    fn x_nfr7_a_page_fault_in_the_kernels_code_is_told_with_its_registers() {
        // mov rbx, 0x55; mov rax, imm64 (nowhere); mov [rax], rbx; ret
        let nowhere = 0x12_3456_0000u64 - 8;
        let mut code = vec![0x48, 0xC7, 0xC3, 0x55, 0, 0, 0, 0x48, 0xB8];
        code.extend(nowhere.to_le_bytes());
        code.extend([0x48, 0x89, 0x18, 0xC3]);
        with_door(&code, CALLS, |_, thread, kernel, data| {
            assert_eq!(kernel.base - 8, nowhere);
            let fault = Exit::KernelFault {
                vector: 14,
                code: 0b10,
                address: nowhere,
            };
            let stack = kernel.base + DATA + STACK - crate::door::REGISTERS_LEN - 8;
            for _ in 0..2 {
                assert_eq!(thread.run().unwrap(), fault);
                let registers = thread.kernel_registers().unwrap();
                assert_eq!((registers[0], registers[3]), (nowhere, 0x55));
                assert_eq!((registers[16], registers[4]), (kernel.base + 17, stack));
                assert_eq!(word(data, STATE as usize) as u32, crate::door::INSIDE);
            }
            let words = thread.left_words(nowhere, 0b10).unwrap().unwrap();
            assert_eq!((words[16], words[4]), (kernel.base + 17, stack));
            assert_eq!(words[18..20], [nowhere, 0b10]);
            // Whoever took it over says how the thread goes on.
            let mut frame = [0; crate::x86_64::FRAME.len()];
            (frame[16], frame[17]) = (0x40_0002, 2);
            thread.set_frame(&frame).unwrap();
            assert_eq!(thread.run().unwrap(), RETURNED);
        });
    }

    /// Puts `words` at `at` of the kernel's addresses, in its data.
    fn puts(data: &Pages, kernel: &Kernel, at: u64, words: &[u64]) -> bool {
        let from = (at - kernel.base - DATA) as usize;
        assert!(from + words.len() * 8 <= STACK as usize);
        for (index, word) in words.iter().enumerate() {
            let to = data.bytes()[from + index * 8..].as_ptr().cast_mut();
            // SAFETY: inside the pages, which are the host's to be written, and no code runs.
            unsafe { to.cast::<u64>().write_volatile(*word) };
        }
        true
    }

    /// The kernel's code touches what is not there in each call, and whoever has its memory finishes the call.
    /// The program: mov rcx, [rbx]; syscall; mov rdx, [rbx]; ud2
    const LOOKS_TWICE: &[u8] = &[0x48, 0x8B, 0x0B, 0x0F, 0x05, 0x48, 0x8B, 0x13, 0x0F, 0x0B];

    fn faulting() -> Vec<u8> {
        // mov rax, imm64 (nowhere); mov [rax], rbx
        let mut code = vec![0x48, 0xB8];
        code.extend((0x12_3456_0000u64 - 8).to_le_bytes());
        code.extend([0x48, 0x89, 0x18]);
        code
    }

    /// A thread whose call somebody else finished goes on by itself, with every register it is given, and
    /// with the memory that its process has by then.
    #[test]
    fn nfr4_a_thread_goes_back_from_the_kernels_code_with_what_is_on_its_stack() {
        with_door(
            &faulting(),
            LOOKS_TWICE,
            |compartment, thread, kernel, data| {
                let mut pages = [Pages::new(PAGE as usize), Pages::new(PAGE as usize)];
                for (page, value) in pages.iter_mut().zip([55u64, 66]) {
                    page.bytes_mut()[..8].copy_from_slice(&value.to_le_bytes());
                }
                let mut attach = |which: usize| {
                    let memory = pages[which].bytes_mut().as_mut_ptr();
                    // SAFETY: the page is taken away again before it goes.
                    unsafe { compartment.attach(TOUCHED_AT, memory, PAGE as usize, Access::READ) }
                        .unwrap();
                };
                let mut start = thread.frame().unwrap();
                for (index, word) in start.iter_mut().enumerate() {
                    if ![4, 16, 17, 18, 19].contains(&index) {
                        *word = 0x1000 + index as u64;
                    }
                }
                (start[3], start[18], start[19]) = (TOUCHED_AT, 0x7000, 0x8000);
                // As a call that leaves the rest as it was, and with registers that only `iretq` gives.
                for whole in [false, true] {
                    attach(0);
                    thread.set_frame(&start).unwrap();
                    let fault = thread.run().unwrap();
                    assert!(matches!(fault, Exit::KernelFault { vector: 14, .. }));
                    let words = thread.left_words(5, 0b10).unwrap().unwrap();
                    assert_eq!(words[20..], [0x7000, 0x8000]);
                    let mut frame = start;
                    (frame[0], frame[16], frame[17]) = (0x99, start[16] + 5, 0x202);
                    (frame[1], frame[11]) = match whole {
                        false => (frame[16], frame[17]),
                        true => (0x77, 0x88),
                    };
                    attach(1);
                    compartment.settle().unwrap();
                    // The bases are the one thing that this way does not give it.
                    let mut based = frame;
                    based[19] += 8;
                    assert!(!thread.goes_back(&based, |_, _| panic!("nothing is written")));
                    assert!(!thread.goes_back(&frame, |_, _| false), "the stack is away");
                    assert!(thread.goes_back(&frame, |at, words| puts(data, kernel, at, words)));
                    assert_eq!(thread.frame().unwrap(), frame);

                    assert_eq!(thread.run().unwrap(), RETURNED);
                    let mut after = thread.frame().unwrap();
                    assert_eq!(after[2], 66, "it has the memory from before");
                    after[17] &= !crate::x86_64::RESUME_FLAG;
                    (frame[2], frame[16]) = (66, frame[16] + 3);
                    assert_eq!(after, frame);
                    assert_eq!(word(data, STATE as usize) as u32, crate::door::USER);
                }
                compartment.detach(TOUCHED_AT, PAGE as usize).unwrap();
            },
        );
    }

    /// What is done to a thread that is about to go back by itself is done as to any other.
    #[test]
    fn nfr4_a_thread_that_is_to_go_back_is_stopped_and_given_registers_as_any_other() {
        with_door(&faulting(), CALLS, |compartment, thread, kernel, data| {
            let start = thread.frame().unwrap();
            let leaves = |thread: &mut crate::Thread, rax| {
                thread.set_frame(&start).unwrap();
                let fault = thread.run().unwrap();
                assert!(matches!(fault, Exit::KernelFault { vector: 14, .. }));
                thread.left_words(5, 0b10).unwrap().unwrap();
                let mut frame = start;
                (frame[0], frame[16]) = (rax, start[16] + 2);
                assert!(thread.goes_back(&frame, |at, words| puts(data, kernel, at, words)));
                frame
            };
            // One register alone: the others are those it was to go back with.
            let mut frame = leaves(thread, 5);
            thread.set(&[(Reg::Rbx, Value::Word(9))]).unwrap();
            frame[3] = 9;
            assert_eq!(thread.frame().unwrap(), frame);
            assert_eq!(thread.run().unwrap(), RETURNED);
            let after = thread.frame().unwrap();
            assert_eq!((after[0], after[3], after[16]), (5, 9, frame[16]));

            // Another frame altogether, and nothing of the first is left for the next fault.
            leaves(thread, 6);
            thread.set_frame(&start).unwrap();
            for _ in 0..2 {
                let fault = thread.run().unwrap();
                assert!(matches!(fault, Exit::KernelFault { vector: 14, .. }));
            }

            // A stop is told once it is in its own code, with its registers.
            let frame = leaves(thread, 7);
            compartment.stop(thread.place()).unwrap();
            assert_eq!(thread.run().unwrap(), Exit::Stopped);
            let mut after = thread.frame().unwrap();
            after[17] = frame[17];
            assert_eq!(after, frame);
            assert_eq!(thread.run().unwrap(), RETURNED);
        });
    }

    /// The processor writes the selectors of the code that faulted where the way back has the
    /// thread's own. After a page fault of the kernel's code they are ring 0's.
    #[test]
    fn x_fr33_a_thread_goes_back_to_ring_3_after_a_page_fault_of_the_kernels_code() {
        // cmp qword ptr [rdi + 80], 0; jne 1f; mov rax, imm64 (nowhere); mov [rax], rbx
        let nowhere = 0x12_3456_0000u64 - 8;
        let mut code = vec![0x48, 0x83, 0x7F, 0x50, 0, 0x75, 13, 0x48, 0xB8];
        code.extend(nowhere.to_le_bytes());
        code.extend([0x48, 0x89, 0x18]);
        // 1: inc qword ptr [rdi + 88]; ret. With another rcx the way back takes `iretq`.
        code.extend([0x48, 0xFF, 0x47, 0x58, 0xC3]);
        with_door(&code, CALLS, |_, thread, _, _| {
            thread.set(&[(Reg::Rax, Value::Word(0))]).unwrap();
            let fault = thread.run().unwrap();
            assert!(matches!(fault, Exit::KernelFault { vector: 14, .. }));
            thread.left_words(nowhere, 0b10).unwrap().unwrap();
            // Whoever took it over has the thread go on, and it makes another call.
            let mut frame = [0; crate::x86_64::FRAME.len()];
            (frame[0], frame[16], frame[17]) = (1, 0x40_0000, 2);
            thread.set_frame(&frame).unwrap();
            assert_eq!(thread.run().unwrap(), RETURNED);
            assert_eq!(thread.frame().unwrap()[16], 0x40_0002);
        });
    }

    /// A call that comes back by `sysretq` leaves the thread the stack's selector it had, which a page
    /// fault of its own saves and `iretq` takes again.
    #[test]
    fn x_fr33_a_thread_keeps_its_selectors_over_a_call_and_a_page_fault_after_it() {
        // syscall; mov ecx, ss; mov rax, [rbx]; ud2, and a kernel that has nothing to do: ret
        const PROGRAM: &[u8] = &[0x0F, 0x05, 0x8C, 0xD1, 0x48, 0x8B, 0x03, 0x0F, 0x0B];
        with_door(&[0xC3], PROGRAM, |compartment, thread, _, _| {
            thread.set(&[(Reg::Rbx, Value::Word(TOUCHED_AT))]).unwrap();
            let touch = Exit::Memory {
                address: TOUCHED_AT,
                write: false,
                execute: false,
            };
            assert_eq!(thread.run().unwrap(), touch);
            let mut page = Pages::new(PAGE as usize);
            page.bytes_mut()[..8].copy_from_slice(&77u64.to_le_bytes());
            let memory = page.bytes_mut().as_mut_ptr();
            // SAFETY: the page is taken away again before it goes.
            unsafe { compartment.attach(TOUCHED_AT, memory, PAGE as usize, Access::READ) }.unwrap();
            // It goes on behind the page fault as it stands: nobody looks at its registers before.
            assert_eq!(thread.run().unwrap(), RETURNED);
            let after = thread.frame().unwrap();
            assert_eq!((after[0], after[1]), (77, crate::door::USER_SS));
            compartment.detach(TOUCHED_AT, PAGE as usize).unwrap();
        });
    }

    #[test]
    fn x_fr33_a_touch_is_heard_by_the_kernels_code_and_the_thread_goes_on_with_the_page() {
        with_door(
            &notes_the_touch(),
            TOUCHES,
            |compartment, thread, _, data| {
                let before = touching(thread);
                thread.hears_touches(true);
                assert_eq!(thread.run().unwrap(), Exit::Touched);
                // A write by a program's code to a page that is not there.
                assert_eq!(word(data, LEFT as usize), 0b110);
                assert_eq!(word(data, LEFT as usize + 8), TOUCHED_AT + 8);
                assert_eq!(word(data, STATE as usize) as u32, crate::door::USER);
                // It is no call.
                assert_eq!(word(data, STACK as usize - 6 * 8), u64::MAX);
                assert_eq!(word(data, STACK as usize - 5 * 8), before[16]);
                let resumed = crate::x86_64::RESUME_FLAG;
                let mut after = thread.frame().unwrap();
                let mut expected = before;
                after[17] &= !resumed;
                expected[17] &= !resumed;
                assert_eq!(after, expected);

                let mut page = Pages::new(PAGE as usize);
                let memory = page.bytes_mut().as_mut_ptr();
                // SAFETY: the page is taken away again before it goes.
                unsafe {
                    compartment.attach(TOUCHED_AT, memory, PAGE as usize, Access::READ_WRITE)
                }
                .unwrap();
                assert_eq!(thread.run().unwrap(), RETURNED);
                compartment.detach(TOUCHED_AT, PAGE as usize).unwrap();
                assert_eq!(word(&page, 8), before[3]);
            },
        );
    }

    #[test]
    fn x_fr33_a_thread_stopped_at_a_touch_is_told_as_stopped_at_its_own_code() {
        with_door(
            &notes_the_touch(),
            TOUCHES,
            |compartment, thread, _, data| {
                let before = touching(thread);
                compartment.stop(thread.place()).unwrap();
                assert_eq!(thread.run().unwrap(), Exit::Stopped);
                assert_eq!(thread.frame().unwrap(), before);
                // It touches as it goes on.
                thread.hears_touches(true);
                assert_eq!(thread.run().unwrap(), Exit::Touched);
                assert_eq!(word(data, LEFT as usize + 8), TOUCHED_AT + 8);
            },
        );
    }

    /// Stops come at any instruction of the way in, of the kernel's code and of the way back. Each is
    /// told once, and none costs the thread its touch or its registers.
    #[test]
    fn x_fr33_a_stop_anywhere_on_the_way_of_a_touch_leaves_the_thread_whole() {
        with_door(
            &notes_the_touch(),
            TOUCHES,
            |compartment, thread, _, data| {
                let mut before = touching(thread);
                before[17] &= !crate::x86_64::RESUME_FLAG;
                let place = thread.place();
                let (sender, receiver) = std::sync::mpsc::channel();
                std::thread::scope(|threads| {
                    threads.spawn(move || {
                        while receiver.recv().is_ok() {
                            compartment.stop(place).unwrap();
                        }
                    });
                    let (mut heard, mut stopped) = (0, 0);
                    // Where a stop lands is chance, and on a busy computer all of 500 may land elsewhere.
                    while heard < 500 || (stopped == 0 && heard < 50_000) {
                        sender.send(()).unwrap();
                        thread.hears_touches(true);
                        let exit = loop {
                            match thread.run().unwrap() {
                                // It goes on where it was.
                                Exit::KernelStopped => {}
                                exit => break exit,
                            }
                        };
                        match exit {
                            Exit::Touched => heard += 1,
                            // Before the touch or after it.
                            Exit::Stopped => stopped += 1,
                            exit => panic!("{exit:?}"),
                        }
                        let mut after = thread.frame().unwrap();
                        after[17] &= !crate::x86_64::RESUME_FLAG;
                        assert_eq!(after, before);
                        assert_eq!(word(data, STATE as usize) as u32, crate::door::USER);
                        // The host is told of the next one, whatever stops are still to come.
                        thread.hears_touches(false);
                        while match thread.run().unwrap() {
                            Exit::Stopped => true,
                            exit => {
                                assert_eq!(exit, TOUCH);
                                false
                            }
                        } {}
                    }
                    assert!(stopped > 0);
                    assert_eq!(word(data, LEFT as usize + 8), TOUCHED_AT + 8);
                    drop(sender);
                });
            },
        );
    }

    /// A thread that is stopped in its own code takes the interrupt in the kernel's, and its own goes on
    /// with every register as it was and no other way out of the compartment.
    #[test]
    fn x_fr33_an_interrupt_is_taken_by_the_kernels_code_and_the_thread_goes_on() {
        // mov rax, there; inc qword [rax]; and then as for a touch.
        let mut takes = vec![0x48, 0xB8];
        takes.extend((0x12_3456_0000u64 + DATA + LEFT + 16).to_le_bytes());
        takes.extend([0x48, 0xFF, 0x00]);
        takes.extend(notes_the_touch());
        // again: inc rbx; cmp dword [r12], 0; je again; ud2
        const COMPUTES: &[u8] = &[
            0x48, 0xFF, 0xC3, 0x41, 0x83, 0x3C, 0x24, 0x00, 0x74, 0xF6, 0x0F, 0x0B,
        ];
        with_door(&takes, COMPUTES, |compartment, thread, _, data| {
            let mut page = Pages::new(PAGE as usize);
            let memory = page.bytes_mut().as_mut_ptr();
            // SAFETY: the page is taken away again before it goes.
            unsafe { compartment.attach(TOUCHED_AT, memory, PAGE as usize, Access::READ_WRITE) }
                .unwrap();
            let mut before = thread.frame().unwrap();
            for (index, word) in before.iter_mut().enumerate() {
                if ![4, 16, 17, 18, 19].contains(&index) {
                    *word = 0x1000 + index as u64;
                }
            }
            (before[12], before[18], before[19]) = (TOUCHED_AT, 0x7000, 0x8000);
            thread.set_frame(&before).unwrap();
            let as_before = |frame: &[u64]| {
                for index in (0..20).filter(|it| ![3, 16, 17].contains(it)) {
                    assert_eq!(frame[index], before[index], "register {index}");
                }
                assert!(frame[3] >= before[3]);
            };
            compartment.stop(thread.place()).unwrap();
            assert_eq!(thread.run().unwrap(), Exit::Stopped);
            // Stops that come on the way in and in the kernel's code cost no register either.
            for _ in 0..200 {
                assert!(thread.takes_interrupts().unwrap());
                compartment.stop(thread.place()).unwrap();
                while thread.run().unwrap() != Exit::Stopped {}
                as_before(&thread.frame().unwrap());
            }
            assert_eq!(word(data, LEFT as usize + 16), 200);
            assert_eq!(word(data, LEFT as usize), 1 << 63);
            // It is no call.
            assert_eq!(word(data, STACK as usize - 6 * 8), u64::MAX);
            // SAFETY: the page is the test's, and the program does not run.
            unsafe { memory.cast::<u32>().write_volatile(1) };
            assert!(thread.takes_interrupts().unwrap());
            assert_eq!(thread.run().unwrap(), RETURNED);
            as_before(&thread.frame().unwrap());
            assert_eq!(word(data, LEFT as usize + 16), 201);
            assert_eq!(word(data, STATE as usize) as u32, crate::door::USER);
            compartment.detach(TOUCHED_AT, PAGE as usize).unwrap();
        });
    }

    /// The processor was on its way to the handler of a page fault as the thread was stopped. The fault
    /// is not made in the kernel's code, which the thread goes on in for the interrupt: it would be one on
    /// the way in, where nobody can take the work over.
    #[test]
    fn x_fr33_a_page_fault_on_its_way_as_the_thread_stops_is_not_the_kernels_codes() {
        with_door(
            &notes_the_touch(),
            TOUCHES,
            |compartment, thread, _, data| {
                let frame = touching(thread);
                {
                    let held = thread.host().sit().unwrap();
                    let hypervisor = &held.partition().hypervisor;
                    // There, a processor's exception with an error code, 14: a write to a page that is not there.
                    const WAITS: u64 = 1 | 3 << 1 | 1 << 4 | 14 << 16 | 0b110 << 32;
                    hypervisor
                        .set_word(held.index, WHvRegisterPendingInterruption, WAITS)
                        .unwrap();
                    partition::Hypervisor::cancel(hypervisor, held.index).unwrap();
                    let ran = partition::Hypervisor::run(hypervisor, held.index).unwrap();
                    assert!(matches!(ran, Ran::Canceled { .. }));
                }
                thread.set_frame(&frame).unwrap();
                compartment.stop(thread.place()).unwrap();
                assert_eq!(thread.run().unwrap(), Exit::Stopped);
                assert!(thread.takes_interrupts().unwrap());
                // The kernel's code is through with the interrupt, and the program touches again.
                assert_eq!(thread.run().unwrap(), TOUCH);
                assert_eq!(word(data, LEFT as usize), 1 << 63);
                assert_eq!(word(data, STATE as usize) as u32, crate::door::USER);
            },
        );
    }

    /// Has the platform hold a page fault for the thread: its code was to run an instruction at `address`,
    /// where no page is.
    fn wait_for_code(thread: &crate::Thread, address: u64) {
        // There, an exception, with an error code, 14.
        const WAITS: u32 = 1 | 1 << 8 | 14 << 16;
        // Ring 3's code, running an instruction.
        const RAN: u32 = 0x14;
        let mut event = WHV_REGISTER_VALUE::default();
        event.ExceptionEvent = WHV_X64_PENDING_EXCEPTION_EVENT {
            Anonymous: WHV_X64_PENDING_EXCEPTION_EVENT_0 {
                _bitfield: WAITS,
                ErrorCode: RAN,
                ExceptionParameter: address,
            },
        };
        let held = thread.host().sit().unwrap();
        (held.partition().hypervisor)
            .set_value(held.index, WHvRegisterPendingEvent, event)
            .unwrap();
    }

    const NO_CODE_AT: u64 = 0x20_3812;
    const NO_CODE: Exit = Exit::Memory {
        address: NO_CODE_AT,
        write: false,
        execute: true,
    };

    /// The program goes back to a page of its code that is not there, and an interrupt stops the thread
    /// just then: the fault waits with the platform and not in the processor. It is not made in the kernel's
    /// code, on whose way in nobody can take the work over, and the program makes it when it goes on.
    #[test]
    fn x_fr33_a_page_of_code_that_is_missing_as_the_thread_stops_is_not_the_kernels_codes() {
        with_door(
            &notes_the_touch(),
            TOUCHES,
            |compartment, thread, _, data| {
                let mut frame = touching(thread);
                frame[16] = NO_CODE_AT;
                thread.set_frame(&frame).unwrap();
                compartment.stop(thread.place()).unwrap();
                assert_eq!(thread.run().unwrap(), Exit::Stopped);
                wait_for_code(thread, NO_CODE_AT);
                assert!(thread.takes_interrupts().unwrap());
                assert_eq!(thread.run().unwrap(), NO_CODE);
                // The interrupt was taken, and with what the program had.
                assert_eq!(word(data, LEFT as usize), 1 << 63);
                assert_eq!(word(data, STACK as usize - 5 * 8), NO_CODE_AT);
                assert_eq!(word(data, STATE as usize) as u32, crate::door::USER);
            },
        );
    }

    /// As above, but the platform gives the fault to the processor all the same, once the thread was taken to
    /// the kernel's code. That it is one of ring 3's says that it is no fault of that code's.
    #[test]
    fn x_fr33_a_fault_of_the_programs_that_comes_late_is_not_the_kernels_codes() {
        with_door(
            &notes_the_touch(),
            TOUCHES,
            |compartment, thread, _, data| {
                let begins = thread.frame().unwrap();
                for round in 0..3 {
                    thread.set_frame(&begins).unwrap();
                    let mut frame = touching(thread);
                    frame[16] = NO_CODE_AT;
                    // Every register is as it was, also the ones that the processor wrote for the fault.
                    (frame[4], frame[5], frame[9]) = (0x60_0000 - 64, 0x1234, 0x5678 + round);
                    thread.set_frame(&frame).unwrap();
                    compartment.stop(thread.place()).unwrap();
                    assert_eq!(thread.run().unwrap(), Exit::Stopped);
                    assert!(thread.takes_interrupts().unwrap());
                    wait_for_code(thread, NO_CODE_AT);
                    assert_eq!(thread.run().unwrap(), NO_CODE);
                    assert_eq!(word(data, LEFT as usize), 1 << 63);
                    assert_eq!(word(data, STACK as usize - 5 * 8), NO_CODE_AT);
                    assert_eq!(word(data, STATE as usize) as u32, crate::door::USER);
                    let after = thread.frame().unwrap();
                    for index in [4, 5, 9, 16] {
                        assert_eq!(after[index], frame[index], "register {index}");
                    }
                }
            },
        );
    }

    /// The first exception of a new process is that of its first instruction, whose page is not there yet.
    /// The processor finds all that it goes to the handler by: the thread leaves the compartment for the
    /// tables that lead to its program, and not once with the exception half way.
    #[cfg(feature = "counts")]
    #[test]
    fn x_fr33_the_first_page_fault_of_a_process_is_not_held_up_on_its_way() {
        with_door(&notes_the_touch(), TOUCHES, |_, thread, _, _| {
            let mut frame = thread.frame().unwrap();
            frame[16] = NO_CODE_AT;
            thread.set_frame(&frame).unwrap();
            thread.left_for_host();
            assert_eq!(thread.run().unwrap(), NO_CODE);
            let left = thread.left_for_host();
            assert!(left <= 1, "it left {left} times on the way");
        });
    }

    /// The same with the program's own fault, and a stop at any time of it.
    #[test]
    fn x_fr33_a_thread_is_stopped_at_any_time_as_it_goes_to_code_that_is_missing() {
        for round in 0..100u32 {
            with_door(&notes_the_touch(), TOUCHES, |compartment, thread, _, _| {
                let mut frame = thread.frame().unwrap();
                frame[16] = NO_CODE_AT;
                thread.set_frame(&frame).unwrap();
                let place = thread.place();
                let begins = std::sync::Barrier::new(2);
                std::thread::scope(|threads| {
                    threads.spawn(|| {
                        begins.wait();
                        let began = std::time::Instant::now();
                        while began.elapsed() < std::time::Duration::from_micros(2) * round {
                            std::hint::spin_loop();
                        }
                        compartment.stop(place).unwrap();
                    });
                    begins.wait();
                    loop {
                        match thread.run().unwrap() {
                            Exit::Stopped => assert!(thread.takes_interrupts().unwrap()),
                            Exit::KernelStopped => {}
                            exit => {
                                assert_eq!(exit, NO_CODE, "round {round}");
                                break;
                            }
                        }
                    }
                });
            });
        }
    }

    /// As above, with a new thread whose first touch is the first that its processor goes to the handler
    /// for, and a stop at any time of that: the platform has none of the handler's pages yet.
    #[test]
    fn x_fr33_a_new_thread_is_stopped_at_any_time_of_its_first_touch() {
        for round in 0..100u32 {
            with_door(&notes_the_touch(), TOUCHES, |compartment, thread, _, _| {
                let mut frame = thread.frame().unwrap();
                frame[0] = TOUCHED_AT + 8;
                thread.set_frame(&frame).unwrap();
                thread.hears_touches(false);
                let place = thread.place();
                let begins = std::sync::Barrier::new(2);
                std::thread::scope(|threads| {
                    threads.spawn(|| {
                        begins.wait();
                        let began = std::time::Instant::now();
                        while began.elapsed() < std::time::Duration::from_micros(2) * round {
                            std::hint::spin_loop();
                        }
                        compartment.stop(place).unwrap();
                    });
                    begins.wait();
                    loop {
                        match thread.run().unwrap() {
                            Exit::Stopped => assert!(thread.takes_interrupts().unwrap()),
                            Exit::KernelStopped => {}
                            exit => {
                                assert_eq!(exit, TOUCH, "round {round}");
                                break;
                            }
                        }
                    }
                });
            });
        }
    }

    /// The kernel's code is stopped and then needs the kernel's process, which goes on with it. The
    /// thread hears of the stop on its next way back, also when that is one of a touch.
    #[test]
    fn x_fr33_a_stop_that_is_owed_is_told_after_the_next_touch() {
        // mov rax, there; inc qword [rax]; cmp dword [rax], 1; jne over; ud2; over: ret
        let mut fails_once = vec![0x48, 0xB8];
        fails_once.extend((0x12_3456_0000u64 + DATA + LEFT).to_le_bytes());
        fails_once.extend([
            0x48, 0xFF, 0x00, 0x83, 0x38, 0x01, 0x75, 0x02, 0x0F, 0x0B, 0xC3,
        ]);
        with_door(&fails_once, TOUCHES, |compartment, thread, _, data| {
            let frame = touching(thread);
            // A stop on the way in.
            assert!(thread.takes_interrupts().unwrap());
            compartment.stop(thread.place()).unwrap();
            let exit = loop {
                match thread.run().unwrap() {
                    Exit::KernelStopped => {}
                    exit => break exit,
                }
            };
            assert!(
                matches!(exit, Exit::KernelFault { vector: 6, .. }),
                "{exit:?}"
            );
            assert!(thread.left_words(0, 0).unwrap().is_some());
            thread.set_frame(&frame).unwrap();
            thread.hears_touches(true);
            assert_eq!(thread.run().unwrap(), Exit::Stopped);
            assert_eq!(word(data, LEFT as usize), 2);
        });
        // Also when it is one that the host is told of.
        with_door(&fails_once, TOUCHES, |compartment, thread, _, data| {
            let frame = touching(thread);
            assert!(thread.takes_interrupts().unwrap());
            compartment.stop(thread.place()).unwrap();
            while thread.run().unwrap() == Exit::KernelStopped {}
            assert!(thread.left_words(0, 0).unwrap().is_some());
            thread.set_frame(&frame).unwrap();
            assert_eq!(thread.run().unwrap(), TOUCH);
            assert_eq!(thread.run().unwrap(), Exit::Stopped);
            assert_eq!(thread.run().unwrap(), TOUCH);
            assert_eq!(word(data, LEFT as usize), 1);
        });
    }

    /// What is left of a touch when the kernel's process goes on with it is nothing of the thread's
    /// next call.
    #[test]
    fn x_nfr7_a_touch_that_the_kernels_process_took_over_is_none_of_the_compartments() {
        // test rsi, rsi; jz over; ud2; over: ret
        const FAILS: &[u8] = &[0x48, 0x85, 0xF6, 0x74, 0x02, 0x0F, 0x0B, 0xC3];
        with_door(FAILS, TOUCHES, |_, thread, kernel, _| {
            let mut frame = touching(thread);
            thread.hears_touches(true);
            let exit = thread.run().unwrap();
            assert!(
                matches!(exit, Exit::KernelFault { vector: 6, .. }),
                "{exit:?}"
            );
            let words = thread.left_words(0, 0).unwrap().unwrap();
            assert_eq!(words[16], kernel.base + 5);
            assert_eq!(words[20..], [0x7000, 0x8000]);
            // Behind the touch, at the program's end.
            frame[16] += 3;
            thread.set_frame(&frame).unwrap();
            assert_eq!(thread.run().unwrap(), RETURNED);
        });
    }

    #[test]
    fn x_fr1_a_thread_goes_on_with_registers_that_no_plain_return_gives() {
        // mov qword [rdi + 88], 7 (rcx, which is not where the thread goes on); ret
        const CHANGES: &[u8] = &[0x48, 0xC7, 0x47, 0x58, 7, 0, 0, 0, 0xC3];
        with_door(CHANGES, CALLS, |_, thread, _, _| {
            thread
                .set(&[
                    (Reg::GsBase, Value::Word(0x8000)),
                    (Reg::Rdi, Value::Word(5)),
                ])
                .unwrap();
            let start = thread.frame().unwrap();
            assert_eq!(thread.run().unwrap(), RETURNED);
            let after = thread.frame().unwrap();
            assert_eq!((after[1], after[7], after[19]), (7, 5, 0x8000));
            assert_eq!((after[16], after[4]), (start[16] + 2, start[4]));
            // The next call finds everything as the first did.
            thread.set_frame(&start).unwrap();
            assert_eq!(thread.run().unwrap(), RETURNED);
        });
    }

    /// A signal's handler is entered at another address, with another stack and flags, and none of
    /// the flags that are the kernel's to change comes from what the kernel's code wrote.
    #[test]
    fn x_fr1_a_thread_goes_on_where_the_kernel_says_with_its_stack_and_flags() {
        // mov qword [rdi + 128], 0x400010 (where it goes on); mov qword [rdi + 144], 0x36c5 (its
        // flags); mov qword [rdi + 152], 0x5008 (its stack); mov qword [rdi + 112], 11 (rdi); ret
        const DELIVERS: &[u8] = &[
            0x48, 0xC7, 0x87, 0x80, 0, 0, 0, 0x10, 0, 0x40, 0, 0x48, 0xC7, 0x87, 0x90, 0, 0, 0,
            0xC5, 0x36, 0, 0, 0x48, 0xC7, 0x87, 0x98, 0, 0, 0, 0x08, 0x50, 0, 0, 0x48, 0xC7, 0x47,
            0x70, 11, 0, 0, 0, 0xC3,
        ];
        let mut program = [0x90; 18];
        program[..2].copy_from_slice(&CALLS[..2]);
        program[16..].copy_from_slice(&CALLS[2..]);
        with_door(DELIVERS, &program, |_, thread, _, data| {
            let mut before = thread.frame().unwrap();
            (before[3], before[18], before[19]) = (0x3333, 0x7000, 0x8000);
            thread.set_frame(&before).unwrap();
            assert_eq!(thread.run().unwrap(), RETURNED);
            let after = thread.frame().unwrap();
            assert_eq!((after[16], after[4], after[7]), (0x40_0010, 0x5008, 11));
            assert_eq!(after[17] & !crate::x86_64::RESUME_FLAG, 0x6C7);
            assert_eq!((after[3], after[18], after[19]), (0x3333, 0x7000, 0x8000));
            assert_eq!(word(data, STATE as usize) as u32, crate::door::USER);
        });
    }

    /// A debugger's step: one instruction of the thread's own runs, and none of the way there.
    #[test]
    fn x_fr1_a_step_begins_with_the_threads_own_next_instruction() {
        // mov qword [rdi + 144], 0x102; ret
        const STEPS: &[u8] = &[0x48, 0xC7, 0x87, 0x90, 0, 0, 0, 0x02, 0x01, 0, 0, 0xC3];
        // syscall; nop; ud2
        const PROGRAM: &[u8] = &[0x0F, 0x05, 0x90, 0x0F, 0x0B];
        with_door(STEPS, PROGRAM, |_, thread, _, _| {
            assert_eq!(thread.run().unwrap(), Exit::Fault { vector: 1 });
            assert_eq!(thread.frame().unwrap()[16], 0x40_0003);
        });
    }

    #[test]
    fn x_nfr7_all_of_the_kernels_work_is_in_its_memory_once_it_leaves_in_the_middle() {
        // mov rbx, rdi; mov rdi, imm64; lea rsi, [rip + 12]; mov rax, imm64; jmp rax; ud2
        let kernel_base = 0x12_3456_0000u64;
        let mut leaves = vec![0x48, 0x89, 0xFB, 0x48, 0xBF];
        leaves.extend((kernel_base + DATA + LEFT).to_le_bytes());
        leaves.extend([0x48, 0x8D, 0x35, 12, 0, 0, 0, 0x48, 0xB8]);
        leaves.extend(crate::door::Doorway::get().out.to_le_bytes());
        leaves.extend([0xFF, 0xE0]);
        let behind = kernel_base + leaves.len() as u64;
        leaves.extend([0x0F, 0x0B]);
        with_door(&leaves, CALLS, |compartment, thread, kernel, data| {
            assert_eq!(kernel.base, kernel_base);
            let mut before = thread.frame().unwrap();
            (before[18], before[19]) = (0x7000, 0x7FFF_1234_8000);
            thread.set_frame(&before).unwrap();
            assert_eq!(thread.run().unwrap(), Exit::Outside);
            let left = |index: usize| word(data, LEFT as usize + index * 8);
            let registers = kernel.base + DATA + STACK - crate::door::REGISTERS_LEN;
            assert_eq!(left(3), registers);
            // On the kernel's stack, below the way back.
            assert_eq!((left(16), left(4)), (behind, registers - 8));
            assert_eq!([17, 18, 19].map(left), [2, 0, 0]);
            assert_eq!([left(20), left(21)], [before[18], before[19]]);
            assert_eq!(word(data, STATE as usize) as u32, crate::door::OUTSIDE);
            // Whoever took it over says how the thread goes on, which it does by itself, also after a register
            // of its was set meanwhile that says nothing of where it is.
            thread.set_debug([0; 5]).unwrap();
            let mut frame = before;
            (frame[0], frame[3], frame[16], frame[17]) = (0x99, 0x33, before[16] + 2, 0x202);
            let mut based = frame;
            based[18] += 8;
            assert!(!thread.goes_back(&based, |_, _| panic!("nothing is written")));
            assert!(thread.goes_back(&frame, |at, words| puts(data, kernel, at, words)));
            assert_eq!(thread.frame().unwrap(), frame);
            assert_eq!(thread.run().unwrap(), RETURNED);
            let mut after = thread.frame().unwrap();
            after[17] &= !crate::x86_64::RESUME_FLAG;
            assert_eq!(after, frame);
            assert_eq!(word(data, STATE as usize) as u32, crate::door::USER);

            // Or with other registers altogether, and a stop that came as it left is told first.
            thread.set_frame(&before).unwrap();
            assert_eq!(thread.run().unwrap(), Exit::Outside);
            let mut frame = [0; crate::x86_64::FRAME.len()];
            (frame[16], frame[17]) = (0x40_0002, 2);
            thread.set_frame(&frame).unwrap();
            assert!(!thread.goes_back(&frame, |_, _| panic!("it is there already")));
            compartment.stop(thread.place()).unwrap();
            assert_eq!(thread.run().unwrap(), Exit::Stopped);
            assert_eq!(thread.run().unwrap(), RETURNED);
        });
    }

    /// A thread that left goes on in the kernel's code of the compartment when nobody took its work over, with
    /// the registers that a function keeps. When somebody does, its own code goes on after that as ever.
    #[test]
    fn x_fr33_a_thread_that_left_goes_on_where_it_was() {
        // push rdi; mov rdi, imm64; mov rbx, 7; lea rax, [inside]; push rax; lea rsi, [outside];
        // mov rax, imm64; jmp rax; inside: pop rdi; mov [rdi + 80], rbx; ret; outside: nop; nop; ud2
        let kernel_base = 0x12_3456_0000u64;
        let mut code = vec![0x57, 0x48, 0xBF];
        code.extend((kernel_base + DATA + LEFT).to_le_bytes());
        code.extend([0x48, 0xC7, 0xC3, 7, 0, 0, 0]);
        // From behind each `lea`: what is between, and then the place.
        code.extend([0x48, 0x8D, 0x05, 20, 0, 0, 0, 0x50]);
        code.extend([0x48, 0x8D, 0x35, 18, 0, 0, 0]);
        code.extend([0x48, 0xB8]);
        code.extend(crate::door::Doorway::get().out.to_le_bytes());
        code.extend([0xFF, 0xE0]);
        let inside = code.len() as u64;
        code.extend([0x5F, 0x48, 0x89, 0x5F, 0x50, 0xC3]);
        let outside = code.len() as u64;
        code.extend([0x90, 0x90, 0x0F, 0x0B]);
        // The two places as the instructions have them.
        let named = |at: usize| {
            let from = i32::from_le_bytes(code[at..at + 4].try_into().unwrap()) as u64;
            at as u64 + 4 + from
        };
        assert_eq!((named(21), named(29)), (inside, outside));
        with_door(&code, CALLS, |compartment, thread, kernel, data| {
            assert_eq!(kernel.base, kernel_base);
            assert!(!thread.goes_on(), "it did not leave");
            assert_eq!(thread.run().unwrap(), Exit::Outside);
            assert_eq!(word(data, STATE as usize) as u32, crate::door::OUTSIDE);
            assert_eq!(word(data, LEFT as usize + 16 * 8), kernel_base + outside);
            // A stop that comes meanwhile is for the code that goes on.
            compartment.stop(thread.place()).unwrap();
            assert!(thread.goes_on());
            let mut left = thread.run().unwrap();
            if left == Exit::Stopped {
                left = thread.run().unwrap();
            }
            assert_eq!(left, RETURNED);
            assert_eq!(thread.frame().unwrap()[0], 7);
            assert_eq!(word(data, STATE as usize) as u32, crate::door::USER);

            // It left again, was to go on, and is somebody else's work after all.
            let mut frame = thread.frame().unwrap();
            frame[16] -= 2;
            thread.set_frame(&frame).unwrap();
            assert_eq!(thread.run().unwrap(), Exit::Outside);
            assert!(thread.goes_on());
            (frame[0], frame[16]) = (0x55, frame[16] + 2);
            thread.set_frame(&frame).unwrap();
            assert!(!thread.goes_on());
            assert_eq!(thread.run().unwrap(), RETURNED);
            assert_eq!(thread.frame().unwrap()[0], 0x55);
        });
    }

    /// Whoever ends the thread's host thread in the middle of the way out finds the kernel's work where that code
    /// was: nothing is lost with the words that were not all written.
    #[test]
    fn x_nfr5_a_thread_that_ends_on_its_way_out_is_at_the_kernels_work() {
        let way = crate::door::Doorway::get();
        let registers = super::super::left_registers();
        let mut values: Vec<u64> = (0..registers.len() as u64).map(|n| 0x100 + n).collect();
        let [resumes, apart, resumed] = way.resumes;
        for (at, expected, stack) in [
            (way.out, true, 0x104),
            (way.gone - 1, true, 0x104),
            // It waited and goes on, and its stack pointer is in rdi while the way uses the stack.
            (resumes, true, 0x104),
            (apart - 1, true, 0x104),
            (apart, true, 0x107),
            (resumed - 1, true, 0x107),
            (way.begin, false, 0),
        ] {
            values[crate::x86_64::FRAME_RIP] = at;
            let words = super::super::words_of(&values, 0, 0);
            assert_eq!(words.is_some(), expected, "{at:#x}");
            if let Some(words) = words {
                // Behind the way out, with the stack and the registers that a function keeps.
                assert_eq!(
                    [16, 4, 3, 5, 12].map(|n| words[n]),
                    [0x106, stack, 0x103, 0x105, 0x10C]
                );
            }
        }
    }

    /// A new thread is given all that it starts with at once, the last word on each register being what it
    /// has: each time costs a call of the platform's.
    #[test]
    fn nfr4_a_new_thread_is_given_its_registers_once() {
        // mov rax, [rdi + 80]; add rax, [rdi + 112]; mov [rdi + 80], rax; ret
        const ADDS: &[u8] = &[
            0x48, 0x8B, 0x47, 0x50, 0x48, 0x03, 0x47, 0x70, 0x48, 0x89, 0x47, 0x50, 0xC3,
        ];
        with_door(ADDS, CALLS, |compartment, first, kernel, _| {
            let mut area = first.extended().unwrap();
            // xmm0, and that the area has it, with MXCSR as it is at a processor's start.
            area[160..176].fill(0xA5);
            area[24..28].copy_from_slice(&0x1F80u32.to_le_bytes());
            area[512] |= 2;
            let door = Door {
                stack: kernel.base + DATA + STACK - 0x100,
                state: kernel.base + DATA + STATE + 0x100,
                enter: kernel.base,
            };
            let mut thread = compartment.thread(0x40_0000, 0x60_0000).unwrap();
            thread.open(door).unwrap();
            // It has a processor from here on, and to make one takes calls of its own.
            assert_eq!(thread.run().unwrap(), RETURNED);
            #[cfg(feature = "counts")]
            host_calls::taken();
            thread.begin(0x40_0000, 0x60_0000).unwrap();
            thread.open(door).unwrap();
            assert!(thread.set_extended(&area).unwrap());
            assert!(!thread.set_debug([1 << 47, 0, 0, 0, 0]).unwrap());
            let mut frame = [3; crate::x86_64::FRAME.len()];
            (frame[0], frame[7], frame[4]) = (40, 2, 0x60_0000);
            (frame[16], frame[17]) = (0x40_0000, crate::door::FLAGS_FIXED);
            thread.set_frame(&frame).unwrap();
            assert_eq!(thread.run().unwrap(), RETURNED);
            #[cfg(feature = "counts")]
            {
                let times = host_calls::taken().map(|[times, ..]| times);
                assert_eq!(times[Kind::Read as usize], 0);
                assert_eq!(times[Kind::Write as usize], 1);
                assert_eq!(times[Kind::State as usize], 1);
            }
            let left = thread.frame().unwrap();
            // The first argument was in rdi.
            assert_eq!((left[0], left[15], left[4]), (42, 3, 0x60_0000));
            assert_eq!(thread.extended().unwrap()[160..176], [0xA5; 16]);
        });
    }

    /// One that nobody gave more than its start has that, whatever the thread before it in its place left.
    #[test]
    fn x_nfr5_a_new_thread_has_nothing_of_the_one_before_it() {
        // pcmpeqd xmm3, xmm3; mov r14, 5; syscall
        const FILLS: &[u8] = &[
            0x66, 0x0F, 0x76, 0xDB, 0x49, 0xC7, 0xC6, 5, 0, 0, 0, 0x0F, 0x05,
        ];
        let Some(_turn) = hypervisor() else { return };
        let mut text = Pages::new(PAGE as usize);
        text.bytes_mut()[..FILLS.len()].copy_from_slice(FILLS);
        let compartment = crate::Compartment::new(SyscallTrap::Target).unwrap();
        let (memory, len) = (text.bytes_mut().as_mut_ptr(), text.len());
        // SAFETY: the pages outlive the threads' last run.
        unsafe { compartment.attach(0x40_0000, memory, len, Access::READ_EXECUTE) }.unwrap();
        let mut thread = compartment.thread(0x40_0000, 0x60_0000).unwrap();
        let xmm3 = |thread: &crate::Thread| thread.extended().unwrap()[208..224].to_vec();
        for _ in 0..2 {
            assert_eq!(thread.run().unwrap(), Exit::Syscall);
            assert_eq!(xmm3(&thread), [0xFF; 16]);
            assert_eq!(thread.get(&[Reg::R14]).unwrap(), [5]);
            // The same thread for another program, and a later thread of the same process.
            thread.begin(0x40_0000, 0x60_0000).unwrap();
            assert_eq!(thread.get(&[Reg::R14, Reg::Rcx]).unwrap(), [0, 0]);
            assert_eq!(xmm3(&thread), [0; 16]);
            assert_eq!(thread.run().unwrap(), Exit::Syscall);
            drop(thread);
            thread = compartment.thread(0x40_0000, 0x60_0000).unwrap();
            assert_eq!(xmm3(&thread), [0; 16]);
            assert_eq!(thread.get(&[Reg::R14, Reg::Rcx]).unwrap(), [0, 0]);
        }
    }

    /// Each processor has the controls that the kernel's code beside a program needs, from its first run on
    /// and after it left. What the program is told of the processor is what the host's programs are told.
    #[test]
    fn x_nfr5_each_processor_of_a_partition_keeps_the_controls_on() {
        const RETURNS: &[u8] = &[0xC3];
        assert_eq!(stays_on(0), 0);
        assert_eq!(stays_on(IBRS | STIBP), 2);
        assert_eq!(stays_on(CONTROLS), 3);
        with_door(RETURNS, CALLS, |_, thread, _, _| {
            let on = |thread: &crate::Thread| {
                let held = thread.host().sit().unwrap();
                let mut value = Aligned(WHV_REGISTER_VALUE::default());
                let (handle, name) = (held.partition().hypervisor.handle, WHvX64RegisterSpecCtrl);
                // SAFETY: one name and room for one value.
                let code = unsafe {
                    WHvGetVirtualProcessorRegisters(handle, held.index, &name, 1, &mut value.0)
                };
                // SAFETY: the register is a word.
                (code >= 0).then_some(unsafe { value.0.Reg64 })
            };
            let wanted = stays_on(controls());
            if controls() & (IBRS | STIBP) == 0 {
                eprintln!("this computer's hypervisor has none of the controls for a partition");
            } else {
                assert_eq!(on(thread), Some(wanted));
            }
            let before = on(thread);
            assert_eq!(thread.run().unwrap(), RETURNED);
            assert_eq!(on(thread), before);
        });
    }

    /// The next program's code runs on no processor that remembers where the last one's branched to.
    #[test]
    fn x_nfr5_a_processor_forgets_the_branches_of_the_program_before() {
        const RETURNS: &[u8] = &[0xC3];
        with_door(RETURNS, CALLS, |compartment, thread, _, _| {
            assert_eq!(thread.run().unwrap(), RETURNED);
            let told = |thread: &crate::Thread| {
                let held = thread.host().sit().unwrap();
                let partition = &held.partition().hypervisor;
                let forgot = partition.forgot_at.get(held.index as usize)?;
                Some([forgot, &partition.programs].map(|it| it.load(Ordering::Relaxed)))
            };
            let Some([forgot, programs]) = told(thread) else {
                eprintln!("this computer's hypervisor cannot have a processor forget them");
                return;
            };
            assert_eq!(forgot, programs);
            (compartment.host).where_it_stands(Partition::others_code_comes);
            assert_eq!(told(thread), Some([programs, programs + 1]));
            let start = [
                (Reg::Rip, Value::Word(0x40_0000)),
                (Reg::Rax, Value::Word(0)),
            ];
            thread.set(&start).unwrap();
            assert_eq!(thread.run().unwrap(), RETURNED);
            assert_eq!(told(thread), Some([programs + 1; 2]));
        });
    }

    /// The number is where the kernel's code put it, whatever its registers have, and nothing of the thread
    /// changes: it goes on behind the `hlt`.
    #[test]
    fn nfr4_the_kernels_code_has_a_processor_woken_with_no_register_asked_for() {
        // mov rcx, imm64; mov qword ptr gs:[0], 7; mov edi, 9; hlt; mov qword ptr [rcx], 5; ret
        let mut rings = vec![0x48, 0xB9];
        rings.extend((0x12_3456_0000u64 + DATA + LEFT).to_le_bytes());
        rings.extend([0x65, 0x48, 0xC7, 0x04, 0x25, 0, 0, 0, 0, 7, 0, 0, 0]);
        rings.extend([0xBF, 9, 0, 0, 0, 0xF4, 0x48, 0xC7, 0x01, 5, 0, 0, 0, 0xC3]);
        with_door(&rings, CALLS, |_, thread, _, data| {
            assert_eq!(thread.run().unwrap(), Exit::Rings { number: 7 });
            assert_eq!(word(data, LEFT as usize), 0);
            assert_eq!(thread.run().unwrap(), RETURNED);
            assert_eq!(word(data, LEFT as usize), 5);
        });
        // One of the program's own is no instruction that it may use.
        with_door(&rings, &[0xF4], |_, thread, _, _| {
            assert_eq!(thread.run().unwrap(), Exit::Fault { vector: 13 });
        });
    }

    #[test]
    fn x_nfr7_an_exception_in_the_kernels_code_is_not_the_programs() {
        // mov rbx, 0x55; ud2
        const FAILS: &[u8] = &[0x48, 0xC7, 0xC3, 0x55, 0, 0, 0, 0x0F, 0x0B];
        with_door(FAILS, CALLS, |_, thread, kernel, data| {
            let exit = thread.run().unwrap();
            assert!(
                matches!(exit, Exit::KernelFault { vector: 6, .. }),
                "{exit:?}"
            );
            let registers = thread.kernel_registers().unwrap();
            assert_eq!((registers[3], registers[16]), (0x55, kernel.base + 7));
            assert_eq!(word(data, STATE as usize) as u32, crate::door::INSIDE);
        });
    }

    // Goes on with registers that a thread left behind (rcx: where the words are), as the kernel's
    // process does: the address and the flags go right below the stack that the code had, and are
    // taken from there last. The code returns to `dsx_test_came_back`, on the stack that waits.
    core::arch::global_asm!(
        ".globl dsx_test_go_on",
        ".globl dsx_test_came_back",
        "dsx_test_go_on:",
        "push rbx",
        "push rbp",
        "push rsi",
        "push rdi",
        "push r12",
        "push r13",
        "push r14",
        "push r15",
        "mov [rip + dsx_test_waits], rsp",
        "mov r15, rcx",
        "mov rsp, [r15 + 4 * 8]",
        "push qword ptr [r15 + 16 * 8]",
        "push qword ptr [r15 + 17 * 8]",
        "mov rax, [r15]",
        "mov rcx, [r15 + 1 * 8]",
        "mov rdx, [r15 + 2 * 8]",
        "mov rbx, [r15 + 3 * 8]",
        "mov rbp, [r15 + 5 * 8]",
        "mov rsi, [r15 + 6 * 8]",
        "mov rdi, [r15 + 7 * 8]",
        "mov r8, [r15 + 8 * 8]",
        "mov r9, [r15 + 9 * 8]",
        "mov r10, [r15 + 10 * 8]",
        "mov r11, [r15 + 11 * 8]",
        "mov r12, [r15 + 12 * 8]",
        "mov r13, [r15 + 13 * 8]",
        "mov r14, [r15 + 14 * 8]",
        "mov r15, [r15 + 15 * 8]",
        "popfq",
        "ret",
        "dsx_test_came_back:",
        "mov rsp, [rip + dsx_test_waits]",
        "pop r15",
        "pop r14",
        "pop r13",
        "pop r12",
        "pop rdi",
        "pop rsi",
        "pop rbp",
        "pop rbx",
        "ret",
        ".data",
        ".balign 8",
        "dsx_test_waits:",
        ".quad 0",
        ".text",
    );
    extern "C" {
        fn dsx_test_go_on(words: *const u64) -> u64;
        fn dsx_test_came_back();
    }

    /// The thread is taken out of a function before each of its instructions in turn, and this
    /// process does the rest: on the same stack, at the same addresses, with the same registers.
    #[test]
    fn x_fr1_the_kernels_process_goes_on_from_any_instruction_the_thread_left_at() {
        use windows_sys::Win32::System::Memory::{VirtualProtect, PAGE_EXECUTE_READ};
        // push rbx; mov rbx, rdi; xor eax, eax; mov ecx, 3; again: add rax, [rbx];
        // inc qword [rbx + 8]; dec ecx; jnz again; pop rbx; ret
        const SMALL: &[u8] = &[
            0x53, 0x48, 0x89, 0xFB, 0x31, 0xC0, 0xB9, 3, 0, 0, 0, 0x48, 0x03, 0x03, 0x48, 0xFF,
            0x43, 0x08, 0xFF, 0xC9, 0x75, 0xF5, 0x5B, 0xC3,
        ];
        const STEPS: usize = 4 + 3 * 4 + 1;
        const STEPPING: u64 = 1 << 8;
        const ON: u64 = 2;
        let Some(_turn) = hypervisor() else {
            return;
        };
        let len = 3 * PIECE;
        // At a multiple of a piece, as the kernel's memory is.
        let mut memory = Pages::new((len + PIECE) as usize);
        let from = (memory.bytes_mut().as_mut_ptr() as u64).wrapping_neg() % PIECE;
        let memory = &mut memory.bytes_mut()[from as usize..];
        memory[..SMALL.len()].copy_from_slice(SMALL);
        let base = memory.as_mut_ptr();
        let mut before = 0;
        // SAFETY: the first piece is this test's own, and is only read and run from here on.
        let done =
            unsafe { VirtualProtect(base.cast(), PIECE as usize, PAGE_EXECUTE_READ, &mut before) };
        assert_ne!(done, 0);
        // The addresses are those this process has.
        let kernel = Kernel {
            base: base as u64,
            len,
            code: 0..PIECE,
            constants: PIECE..2 * PIECE,
            maps: None,
        };
        let compartment = crate::Compartment::resting_with(kernel.clone());
        let Some(compartment) = compartment.unwrap() else {
            eprintln!("skipped: this processor has too few addresses");
            return;
        };
        for from in (0..len).step_by(PIECE as usize) {
            // Each by itself: code is attached for reading alone.
            // SAFETY: the memory outlives the thread's last run.
            unsafe { compartment.attach_kernel(from, base.add(from as usize), PIECE as usize) }
                .unwrap();
        }
        let data = kernel.base + 2 * PIECE;
        let mut thread = compartment.thread(0x40_0000, 0x60_0000).unwrap();
        thread
            .open(Door {
                stack: data + STACK,
                state: data + STATE,
                enter: kernel.base,
            })
            .unwrap();
        let place = |at: u64| (data + at) as *mut u64;
        // SAFETY: both are of words of the third piece, which nothing else uses then.
        let write = |at: u64, word: u64| unsafe { place(at).write_volatile(word) };
        // SAFETY: as above.
        let read = |at: u64| unsafe { place(at).read_volatile() };
        for cut in 0..=STEPS {
            write(LEFT, 7);
            write(LEFT + 8, 0);
            write(STACK - 0x100, dsx_test_came_back as *const () as u64);
            enter_kernel(&thread, &kernel, 0x5555);
            thread
                .set(&[
                    (Reg::Rdi, Value::Word(data + LEFT)),
                    (Reg::Rsp, Value::Word(data + STACK - 0x100)),
                    (Reg::Rflags, Value::Word(ON | STEPPING)),
                ])
                .unwrap();
            for step in 0..cut {
                let exit = thread.run().unwrap();
                assert!(
                    matches!(exit, Exit::KernelFault { vector: 1, .. }),
                    "step {step} of {cut}: {exit:?}"
                );
            }
            let mut words = thread.left_words(0, 0).unwrap().unwrap();
            words[17] &= !(STEPPING | crate::x86_64::RESUME_FLAG);
            // SAFETY: the registers are those of a function of this memory between two of its
            // instructions, its stack is there, and it returns to where this goes on.
            let answer = unsafe { dsx_test_go_on(words.as_ptr()) };
            assert_eq!((answer, read(LEFT + 8)), (21, 3), "left before step {cut}");
        }
        drop(thread);
        drop(compartment);
        // The heap has the memory back as it gave it.
        // SAFETY: nothing runs there any more.
        let done = unsafe { VirtualProtect(base.cast(), PIECE as usize, before, &mut before) };
        assert_ne!(done, 0);
    }

    #[test]
    fn x_fr2_a_stopped_thread_finishes_the_kernels_work_first() {
        stopped_in_work(&[]);
    }

    #[test]
    fn x_fr2_a_thread_stopped_on_the_longer_way_back_is_as_the_kernel_says() {
        // mov qword [rdi + 88], 7 (rcx)
        stopped_in_work(&[0x48, 0xC7, 0x47, 0x58, 7, 0, 0, 0]);
    }

    /// Stops a thread again and again whose calls run `first` and then the two halves of a work.
    ///
    /// A stop that is asked for at once may come before the thread's code runs at all, and does so each
    /// time on a computer that is slow to begin a run. So half of the first stops wait for a half of the
    /// work. The later ones are all asked for at once: many of those come on the way back.
    fn stopped_in_work(first: &[u8]) {
        // mov rbx, there; inc qword [rbx]; mov ecx, 2000; again: pause; loop again;
        // inc qword [rbx]; ret
        let there = 0x12_3456_0000u64 + DATA + LEFT;
        let mut works = first.to_vec();
        works.extend([0x48, 0xBB]);
        works.extend(there.to_le_bytes());
        works.extend([
            0x48, 0xFF, 0x03, 0xB9, 0xD0, 0x07, 0, 0, 0xF3, 0x90, 0xE2, 0xFC, 0x48, 0xFF, 0x03,
            0xC3,
        ]);
        // again: syscall; mov ecx, 2000; own: pause; loop own; jmp again; then
        // short: syscall; jmp short
        const AGAIN: &[u8] = &[
            0x0F, 0x05, 0xB9, 0xD0, 0x07, 0, 0, 0xF3, 0x90, 0xE2, 0xFC, 0xEB, 0xF3, 0x0F, 0x05,
            0xEB, 0xFC,
        ];
        const SHORT: u64 = 0x40_000D;
        with_door(&works, AGAIN, |compartment, thread, _, data| {
            let place = thread.place();
            let halves = data.bytes()[LEFT as usize..].as_ptr().cast::<AtomicU64>();
            // SAFETY: the word is aligned, and is there for as long as the thread's code may run.
            let halves = unsafe { &*halves };
            let whole = |frame: &[u64], own: std::ops::RangeInclusive<u64>| {
                assert!(own.contains(&frame[16]), "{frame:x?}");
                assert_eq!(frame[4], 0x60_0000);
                // Both halves of the work, or neither.
                assert_eq!(word(data, LEFT as usize) % 2, 0);
                assert_eq!(word(data, STATE as usize) as u32, crate::door::USER);
            };
            let (sender, receiver) = std::sync::mpsc::channel();
            std::thread::scope(|threads| {
                threads.spawn(move || {
                    while let Ok(half) = receiver.recv() {
                        // Nobody waits for the stop any more once the sender is gone.
                        while halves.load(Ordering::SeqCst) < half
                            && receiver.try_recv() != Err(TryRecvError::Disconnected)
                        {
                            std::thread::yield_now();
                        }
                        compartment.stop(place).unwrap();
                    }
                });
                for mut more in [0, 1, 0, 2].into_iter().cycle().take(500) {
                    loop {
                        sender.send(halves.load(Ordering::SeqCst) + more).unwrap();
                        match thread.run().unwrap() {
                            Exit::Stopped => break,
                            // It goes on where it was. The next stop follows the work's next half.
                            exit => assert_eq!(exit, Exit::KernelStopped),
                        }
                        more = 1;
                    }
                    whole(&thread.frame().unwrap(), 0x40_0000..=SHORT - 2);
                }
                assert_ne!(halves.load(Ordering::SeqCst), 0);
                let mut frame = thread.frame().unwrap();
                frame[16] = SHORT;
                thread.set_frame(&frame).unwrap();
                for _ in 0..20000 {
                    sender.send(0).unwrap();
                    match thread.run().unwrap() {
                        Exit::Stopped => whole(&thread.frame().unwrap(), SHORT..=SHORT + 2),
                        // It goes on where it was, up to the next stop.
                        exit => assert_eq!(exit, Exit::KernelStopped),
                    }
                }
                drop(sender);
            });
        });
    }
}
