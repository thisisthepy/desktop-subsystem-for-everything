//! A compartment on Windows: a partition of the Windows Hypervisor Platform. What a partition
//! and its processors are for, and when they come and go, is the same on every host
//! ([`crate::partition`]); this file holds the platform's calls.

// The platform's constants keep the names its headers give them.
#![allow(non_upper_case_globals)]

use crate::counter::{host as counter, Counter, Unsure};
use crate::packed::{bytes_of, bytes_of_mut, Packed};
use crate::partition::{self, Ran};
use crate::steps::Steps;
use crate::x86_64::{Left, Reg, Value, TOP_TABLE, X64};
use crate::{Error, SyscallTrap};
use std::ffi::c_void;
use std::sync::atomic::{AtomicU32, Ordering};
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
/// The processor's exceptions, vectors 0 to 31, without the non-maskable interrupt (2).
const EXCEPTIONS: u64 = 0xFFFF_FFFB;
const E_NOTIMPL: i32 = 0x8000_4001u32 as i32;
const WHV_E_INSUFFICIENT_BUFFER: i32 = 0x8037_0301u32 as i32;

/// A partition of the Windows Hypervisor Platform.
pub struct Partition {
    handle: WHV_PARTITION_HANDLE,
    /// What the first processor whose counter could be told says of it, and the [`counter::epoch`] of
    /// then. The others say the same until the computer
    /// sleeps, since the processors of a partition have one offset. No word: that one's counter
    /// was written since, and each is looked at by itself.
    first: Mutex<Option<(u32, Option<u32>)>>,
    /// Whether a thread may be in the page tables of the guest's kernel, and not in the process's.
    inside: bool,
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
        check("WHvSetVirtualProcessorRegisters", unsafe {
            WHvSetVirtualProcessorRegisters(self.handle, 0, &WHvX64RegisterTsc, 1, &value.0)
        })?;
        // SAFETY: the call takes the partition's handle.
        check("WHvResumePartitionTime", unsafe {
            WHvResumePartitionTime(self.handle)
        })
    }

    /// Sets one register that is a word.
    fn set_word(&self, index: u32, name: WHV_REGISTER_NAME, word: u64) -> Result<(), Error> {
        self.set_value(index, name, WHV_REGISTER_VALUE { Reg64: word })
    }

    fn set_value(
        &self,
        index: u32,
        name: WHV_REGISTER_NAME,
        value: WHV_REGISTER_VALUE,
    ) -> Result<(), Error> {
        let value = Aligned(value);
        // SAFETY: one name and one value, as the call is told.
        check("WHvSetVirtualProcessorRegisters", unsafe {
            WHvSetVirtualProcessorRegisters(self.handle, index, &name, 1, &value.0)
        })
    }

    /// How many of [`REGISTERS`] make up a thread of this partition.
    fn kept(&self) -> u32 {
        REGISTERS.len() as u32 - if self.inside { 0 } else { ONLY_INSIDE }
    }

    /// The registers of processor `index` without its extended state.
    fn values(&self, index: u32) -> Result<Saved, Error> {
        let mut values = Saved([WHV_REGISTER_VALUE::default(); REGISTERS.len()]);
        // SAFETY: both arrays have as many entries as the call is told.
        check("WHvGetVirtualProcessorRegisters", unsafe {
            WHvGetVirtualProcessorRegisters(
                self.handle,
                index,
                REGISTERS.as_ptr(),
                self.kept(),
                values.0.as_mut_ptr(),
            )
        })?;
        Ok(values)
    }

    fn set_values(&self, index: u32, values: &Saved) -> Result<(), Error> {
        // SAFETY: both arrays have as many entries as the call is told.
        check("WHvSetVirtualProcessorRegisters", unsafe {
            WHvSetVirtualProcessorRegisters(
                self.handle,
                index,
                REGISTERS.as_ptr(),
                self.kept(),
                values.0.as_ptr(),
            )
        })
    }

    /// What the counter of processor `index` has more than the host's, as
    /// [`counter::difference`] finds out. The code for that runs on the processor in real mode,
    /// in a page at address 0, where a compartment has nothing: the thread whose registers are
    /// there finds them as they were, or, with the outer error, cannot go on.
    fn difference(
        &self,
        index: u32,
        host: &Counter,
    ) -> Result<Result<counter::Bounds, Unsure>, Error> {
        let kept = self.values(index)?;
        let line = counter::Line::new();
        let at = (&raw const *line).cast_mut().cast();
        let len = size_of::<counter::Line>() as u64;
        // SAFETY: the line outlives its place in the partition, which ends below. What both
        // sides write in it is atomic.
        unsafe { partition::Hypervisor::map(self, 0, at, len, true) }?;
        let found = counter::difference(host, &line, || self.halts(index));
        partition::Hypervisor::unmap(self, 0, len)?;
        self.set_values(index, &kept)?;
        Ok(found)
    }

    /// Has processor `index` say beside its counter by how much that is behind the host's, with
    /// `clock` as the epoch. What it says, and whether its counter was written for that: one that
    /// is further from the host's than can be said, as after a sleep, is given the host's anew. The
    /// outer error is of a thread that cannot go on.
    pub(crate) fn tells(
        &self,
        index: u32,
        clock: u32,
        host: &Counter,
    ) -> Result<Result<(u32, bool), Unsure>, Error> {
        (self.steps).time("comparing the counters", || {
            self.compared(index, clock, host)
        })
    }

    /// As [`Partition::tells`].
    fn compared(
        &self,
        index: u32,
        clock: u32,
        host: &Counter,
    ) -> Result<Result<(u32, bool), Unsure>, Error> {
        let mut written = false;
        let lag = loop {
            match self.difference(index, host)?.map(|bounds| bounds.lag()) {
                Err(why) => return Ok(Err(why)),
                Ok(Some(lag)) => break lag,
                Ok(None) if written => {
                    let why = "it is not near the host's once written";
                    return Ok(Err(Unsure::Failed(why.into())));
                }
                Ok(None) => {
                    self.set_word(index, WHvX64RegisterTsc, (host.now)())?;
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

    /// Runs the code at address 0 in real mode until it halts.
    fn halts(&self, index: u32) -> Result<(), Error> {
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
            (WHvX64RegisterRip, word(0)),
            (WHvX64RegisterRflags, word(2)),
            (WHvX64RegisterDr7, word(crate::x86_64::DR7_FIXED)),
        ];
        let mut values = Values::new();
        for (slot, (_, value)) in values.0.iter_mut().zip(&names) {
            *slot = *value;
        }
        let names = names.map(|(name, _)| name);
        // SAFETY: both arrays have as many entries as the call is told.
        check("WHvSetVirtualProcessorRegisters", unsafe {
            WHvSetVirtualProcessorRegisters(
                self.handle,
                index,
                names.as_ptr(),
                names.len() as u32,
                values.0.as_ptr(),
            )
        })?;
        loop {
            match partition::Hypervisor::run(self, index)? {
                Ran::Left(Left::Halted { .. }) => return Ok(()),
                // Whoever stops the thread left a mark, which is looked at before its code runs.
                Ran::Canceled { .. } | Ran::Again => {}
                _ => {
                    return Err(Error {
                        call: "reading the counter in the compartment",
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

/// The hypervisor's library reads and writes them as 16-byte aligned data, which the type's own
/// alignment (8) does not promise.
#[repr(C, align(16))]
struct Saved([WHV_REGISTER_VALUE; REGISTERS.len()]);

/// One value, aligned as [`Saved`].
#[repr(C, align(16))]
struct Aligned(WHV_REGISTER_VALUE);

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
            let made = Partition {
                handle,
                first: Mutex::new(None),
                inside: trap == SyscallTrap::Inside,
                steps,
            };
            made.steps.time("processor count", || {
                made.property(WHvPartitionPropertyCodeProcessorCount, &MOST)
            })?;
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

    /// Otherwise the hypervisor takes up each page when the code first touches it, which takes
    /// about 12 us a page; here it takes less than 1 us (measured on Windows 11 build 26300).
    ///
    /// Pages the host wrote to its disk are left for the code's touch: it may never come.
    fn populate(&self, ranges: &[(u64, u64)], write: bool) {
        const AVOID_HARD_FAULTS: u32 = 1 << 1;
        static ADVISE: OnceLock<Option<Advise>> = OnceLock::new();
        let advise = ADVISE.get_or_init(|| {
            let found = platform_call("WHvAdviseGpaRange\0").ok()?;
            // SAFETY: the call has this signature in the platform's header.
            Some(unsafe {
                std::mem::transmute::<unsafe extern "system" fn() -> isize, Advise>(found)
            })
        });
        let Some(advise) = advise else { return };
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
            self.steps.time("WHvAdviseGpaRange", || unsafe {
                advise(
                    self.handle,
                    ranges.as_ptr(),
                    ranges.len() as u32,
                    WHvAdviseGpaRangeCodePopulate,
                    (&how as *const WHV_ADVISE_GPA_RANGE_POPULATE).cast(),
                    size_of::<WHV_ADVISE_GPA_RANGE_POPULATE>() as u32,
                )
            })
        };
        // One page that is on the disk alone fails the call, and the ranges behind it are left.
        if ask(&ranges) < 0 && ranges.len() > 1 {
            for one in ranges.chunks(1) {
                ask(one);
            }
        }
    }

    fn make(&self, index: u32) -> Result<(), Error> {
        // SAFETY: the call takes plain values.
        self.steps.time("WHvCreateVirtualProcessor", || {
            check("WHvCreateVirtualProcessor", unsafe {
                WHvCreateVirtualProcessor(self.handle, index, 0)
            })
        })?;
        if index == 0 {
            (self.steps).time("time stamp", || self.set_time_stamp())?;
        }
        if self.inside {
            // The same for every thread, so they are the processor's and no thread's own.
            for (name, (base, limit)) in [
                (WHvX64RegisterGdtr, crate::door::SEGMENTS_REGISTER),
                (WHvX64RegisterIdtr, crate::door::GATES_REGISTER),
            ] {
                let mut value = WHV_REGISTER_VALUE::default();
                value.Table = WHV_X64_TABLE_REGISTER {
                    Base: base,
                    Limit: limit,
                    ..Default::default()
                };
                self.set_value(index, name, value)?;
            }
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
        // Before the area: they say which parts of it there are.
        self.set_values(index, &values)?;
        self.set_area(index, &area)
    }

    fn kept(saved: &Registers) -> usize {
        saved.0.bytes()
    }

    fn run(&self, index: u32) -> Result<Ran<Left>, Error> {
        let mut context = WHV_RUN_VP_EXIT_CONTEXT::default();
        // SAFETY: the buffer is the exit context the call fills, of the size given.
        self.steps.time("the first run, until the code left", || {
            check("WHvRunVirtualProcessor", unsafe {
                WHvRunVirtualProcessor(
                    self.handle,
                    index,
                    (&mut context as *mut WHV_RUN_VP_EXIT_CONTEXT).cast(),
                    size_of::<WHV_RUN_VP_EXIT_CONTEXT>() as u32,
                )
            })
        })?;
        self.steps.say();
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
                        unless: Left::Memory { at, reason },
                    }
                }
                WHvRunVpExitReasonCanceled => Ran::Canceled {
                    stopped: Left::Stopped { at, flags },
                },
                WHvRunVpExitReasonX64Halt => Ran::Left(Left::Halted { at }),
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

    /// Giving a processor its top table is what makes it forget, as on real hardware.
    fn forget(&self, index: u32) -> Result<Option<u64>, Error> {
        // A thread in the kernel's code goes on there, with the tables it has.
        let table = match self.inside {
            true => partition::Hypervisor::get(self, index, &[Reg::Cr3])?[0],
            false => TOP_TABLE,
        };
        partition::Hypervisor::set(self, index, &[(Reg::Cr3, Value::Word(table))])?;
        Ok(None)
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
        let Some(host) = counter::counter() else {
            return Ok(true);
        };
        let mut first = self.first.lock().unwrap_or_else(|held| held.into_inner());
        let said = match *first {
            Some((then, Some(said))) if then == clock => Some(said),
            Some(_) => {
                drop(first);
                let told = self.tells(index, clock, &host)?;
                told.ok().map(|(said, _)| said)
            }
            None => {
                let told = self.tells(index, clock, &host)?.ok();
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
        check("WHvGetVirtualProcessorRegisters", unsafe {
            WHvGetVirtualProcessorRegisters(
                self.handle,
                index,
                names.as_ptr(),
                registers.len() as u32,
                values.0.as_mut_ptr(),
            )
        })?;
        // SAFETY: a base is read from the segment register it is part of; the general, control
        // and model specific registers are 64-bit values.
        Ok(values.0[..registers.len()]
            .iter()
            .zip(registers)
            .map(|(value, register)| unsafe {
                if is_base(*register) {
                    value.Segment.Base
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
        // SAFETY: both arrays hold at least `count` entries.
        self.steps.time("registers", || {
            check("WHvSetVirtualProcessorRegisters", unsafe {
                WHvSetVirtualProcessorRegisters(
                    self.handle,
                    index,
                    names.as_ptr(),
                    count as u32,
                    values.0.as_ptr(),
                )
            })
        })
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
            let code = unsafe {
                call(
                    self.handle,
                    index,
                    area.as_mut_ptr().cast(),
                    len,
                    &mut written,
                )
            };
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
        check("WHvSetVirtualProcessorXsaveState", unsafe {
            call(self.handle, index, area.as_ptr().cast(), area.len() as u32)
        })
    }
}

fn name(register: Reg) -> WHV_REGISTER_NAME {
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
const BASE_ATTRIBUTES: u16 = 0xC0F3;
/// A state segment of 64 bits that a processor has loaded.
const STATE_SEGMENT: u16 = 0x008B;

/// The most registers one call reads or writes.
const MOST_AT_ONCE: usize = 40;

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
    /// is to have one: none, since an x86-64 processor says all that is needed itself.
    pub fn platform() -> Result<Vec<u64>, Error> {
        Ok(Vec::new())
    }

    /// Tells this process what [`Compartment::platform`](Self::platform) said in another one of
    /// this computer. `false` when the numbers are not that.
    pub fn know(platform: &[u64]) -> bool {
        platform.is_empty()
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
                    while heard < 500 {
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
        // mov rbx, rdi; mov rdi, imm64; mov rax, imm64; call rax; ud2
        let kernel_base = 0x12_3456_0000u64;
        let mut leaves = vec![0x48, 0x89, 0xFB, 0x48, 0xBF];
        leaves.extend((kernel_base + DATA + LEFT).to_le_bytes());
        leaves.extend([0x48, 0xB8]);
        leaves.extend(crate::door::Doorway::get().out.to_le_bytes());
        leaves.extend([0xFF, 0xD0]);
        let behind = kernel_base + leaves.len() as u64;
        leaves.extend([0x0F, 0x0B]);
        with_door(&leaves, CALLS, |_, thread, kernel, data| {
            assert_eq!(kernel.base, kernel_base);
            assert_eq!(thread.run().unwrap(), Exit::Outside);
            let left = |index: usize| word(data, LEFT as usize + index * 8);
            let registers = kernel.base + DATA + STACK - crate::door::REGISTERS_LEN;
            assert_eq!(left(3), registers);
            // On the kernel's stack, below the way back.
            assert_eq!((left(16), left(4)), (behind, registers - 8));
            assert_eq!(left(17) & 0x200, 0);
            assert_eq!(word(data, STATE as usize) as u32, crate::door::OUTSIDE);
            // Whoever took it over says how the thread goes on.
            let mut frame = [0; crate::x86_64::FRAME.len()];
            (frame[16], frame[17]) = (0x40_0002, 2);
            thread.set_frame(&frame).unwrap();
            assert_eq!(thread.run().unwrap(), RETURNED);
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
