//! The kernel's own compartment on a Linux host: a machine of KVM's with one processor.
//!
//! KVM keeps the processor's own interrupt controller and its timer, so a processor that waits
//! sleeps in the host until there is something for it.

use crate::bare::{described, Controller, Counts, Left, Standing, Start, Table, HYPERVISORS};
use crate::compartment::{
    asked, kvm, owned, supported, take_room, Msr, Page, Slot, State, Table as Held, CREATE_VCPU,
    CREATE_VM, EXIT_HLT, EXIT_IO, EXIT_SHUTDOWN, GET_SREGS, GET_TSC_KHZ, GET_VCPU_MMAP_SIZE,
    SET_CPUID2, SET_USER_MEMORY_REGION,
};
use crate::compartment::{set_msrs, Segment};
use crate::x86_64::{Reg, Value};
use dsx_memory::Pool;
use std::io::{Error, ErrorKind, Result};
use std::marker::PhantomData;
use std::os::fd::{AsRawFd, OwnedFd};
use std::sync::{Arc, Weak};

const ENABLE_CAP: u64 = 0x4068_AEA3;
const CHECK_EXTENSION: u64 = crate::compartment::CHECK_EXTENSION;
const CAP_SPLIT_IRQCHIP: u32 = 121;
const CAP_USER_SPACE_MSR: u32 = 188;
const SIGNAL_MSI: u64 = 0x4020_AEA5;
/// Registers that KVM does not know, and values it does not take.
const MSR_UNKNOWN_OR_INVALID: u64 = 3;

const EXIT_MMIO: u32 = 6;
const EXIT_FAIL_ENTRY: u32 = 9;
const EXIT_INTERNAL_ERROR: u32 = 17;
const EXIT_RDMSR: u32 = 29;
const EXIT_WRMSR: u32 = 30;

/// Where the shared page says what an exit was for.
const REASON: usize = 32;

#[repr(C)]
struct Capability {
    number: u32,
    flags: u32,
    with: [u64; 4],
    pad: [u8; 64],
}
const _: () = assert!(size_of::<Capability>() == 104);

/// An interrupt as a device tells of it: by a write of `data` to an address of the processors' controllers.
#[repr(C)]
struct Message {
    address: u64,
    data: u32,
    flags: u32,
    device: u32,
    pad: [u8; 12],
}
const _: () = assert!(size_of::<Message>() == 32);

/// The read that is to be answered.
enum Asked {
    Nothing,
    /// Where in the shared page the answer goes, and how long it is.
    Port(usize, usize),
    Register,
}

/// What KVM says of a processor of its own.
pub fn ticks() -> Result<u64> {
    let kvm = kvm()?;
    // SAFETY: each request takes a number.
    let thousands = unsafe {
        let vm = owned(asked(kvm.as_raw_fd(), CREATE_VM, 0)?);
        let vcpu = owned(asked(vm.as_raw_fd(), CREATE_VCPU, 0)?);
        asked(vcpu.as_raw_fd(), GET_TSC_KHZ, 0)?
    };
    Ok(thousands as u64 * 1000)
}

/// Never made.
#[derive(Clone)]
pub enum Stopper {}

impl Stopper {
    pub fn stop(&self) -> Result<()> {
        match *self {}
    }
}

/// The machine, for as long as there is one.
#[derive(Clone)]
pub struct Raiser(Weak<OwnedFd>);

impl Raiser {
    pub fn raise(&self, vector: u8) -> Result<()> {
        let Some(vm) = self.0.upgrade() else {
            return Ok(());
        };
        // A fixed one, at an edge, for the processor whose controller has the number 0.
        let message = Message {
            address: crate::bare::LOCAL_APIC,
            data: vector.into(),
            flags: 0,
            device: 0,
            pad: [0; 12],
        };
        // SAFETY: the request takes the structure, and any thread may make it.
        unsafe { asked(vm.as_raw_fd(), SIGNAL_MSI, &raw const message as u64) }.map(drop)
    }
}

pub struct Bare<'a> {
    // The page goes first: it is the processor's, and that is the machine's.
    page: Page,
    page_len: usize,
    vcpu: OwnedFd,
    vm: Arc<OwnedFd>,
    asked: Asked,
    counts: Counts,
    registers: Option<(u64, crate::bare::Registers<'a>)>,
    memory: u64,
    _memory: PhantomData<&'a Pool>,
}

impl Drop for Bare<'_> {
    fn drop(&mut self) {
        // SAFETY: the mapping is this value's own.
        unsafe { self.page.unmap(self.page_len) };
    }
}

impl<'a> Bare<'a> {
    /// KVM has no way to tell of a fault that the code handles itself, which `watch` asks for.
    pub fn new(pool: &'a Pool, watch: Option<bool>) -> Result<Self> {
        if watch.is_some() {
            return Err(Error::new(
                ErrorKind::Unsupported,
                "the host's KVM does not tell of the faults that the code handles itself",
            ));
        }
        let kvm = kvm()?;
        // SAFETY (each request below): it takes the number or the structure it is given.
        let vm = owned(unsafe { asked(kvm.as_raw_fd(), CREATE_VM, 0)? });
        take_room(&vm, pool.len())?;
        for (number, with) in [
            (CAP_SPLIT_IRQCHIP, 0),
            (CAP_USER_SPACE_MSR, MSR_UNKNOWN_OR_INVALID),
        ] {
            let has = unsafe { asked(kvm.as_raw_fd(), CHECK_EXTENSION, number.into())? };
            if has == 0 {
                return Err(Error::new(
                    ErrorKind::Unsupported,
                    format!("the host's KVM is too old: it has no capability {number}"),
                ));
            }
            let on = Capability {
                number,
                flags: 0,
                with: [with, 0, 0, 0],
                pad: [0; 64],
            };
            unsafe { asked(vm.as_raw_fd(), ENABLE_CAP, &raw const on as u64)? };
        }
        let slot = Slot {
            slot: 0,
            flags: 0,
            at: 0,
            len: pool.len(),
            host: pool.address(0) as u64,
        };
        unsafe {
            asked(
                vm.as_raw_fd(),
                SET_USER_MEMORY_REGION,
                &raw const slot as u64,
            )?
        };
        let vcpu = owned(unsafe { asked(vm.as_raw_fd(), CREATE_VCPU, 0)? });

        let mut leaves = supported(&kvm)?;
        describe(&mut leaves);
        unsafe { asked(vcpu.as_raw_fd(), SET_CPUID2, leaves.as_ptr() as u64)? };
        let page_len = unsafe { asked(kvm.as_raw_fd(), GET_VCPU_MMAP_SIZE, 0)? } as usize;
        let page = Page::map(vcpu.as_raw_fd(), page_len)?;
        page.keep();
        Ok(Self {
            page,
            page_len,
            vcpu,
            vm: Arc::new(vm),
            asked: Asked::Nothing,
            counts: Counts::default(),
            registers: None,
            memory: pool.len(),
            _memory: PhantomData,
        })
    }

    /// KVM ends a run for another thread only by a signal to the one that runs it, and this module takes
    /// none of the process's signals.
    pub fn stopper(&self) -> Result<Stopper> {
        Err(Error::new(
            ErrorKind::Unsupported,
            "a run of the host's KVM is not stopped from another thread",
        ))
    }

    pub fn memory(&self) -> u64 {
        self.memory
    }

    pub fn answers(&mut self, page: u64, registers: crate::bare::Registers<'a>) -> Result<()> {
        self.registers = Some((page, registers));
        Ok(())
    }

    /// Answers for a device's registers when that is what the code left for. KVM does the rest of the instruction as the
    /// code goes on.
    fn registers(&mut self) -> bool {
        let page = self.page;
        let at = u64::from_le_bytes(page.bytes(REASON));
        let Some((device, registers)) = &mut self.registers else {
            return false;
        };
        let Some(place) = at.checked_sub(*device).filter(|at| *at < dsx_memory::PAGE) else {
            return false;
        };
        let is_write = page.bytes::<1>(REASON + 20) != [0];
        if is_write {
            let value = u32::from_le_bytes(page.bytes(REASON + 8));
            registers(place, Some(value));
        } else {
            let value = u64::from(registers(place, None));
            page.write(REASON + 8, &value.to_le_bytes());
        }
        true
    }

    pub fn raiser(&self) -> Raiser {
        Raiser(Arc::downgrade(&self.vm))
    }

    /// Nothing is watched here.
    pub fn look_at(&mut self, _: &[(u64, u64)]) -> Result<()> {
        Err(Error::from(ErrorKind::Unsupported))
    }

    pub fn look_at_all(&mut self, _: bool) -> Result<()> {
        Err(Error::from(ErrorKind::Unsupported))
    }

    pub fn tell_steps(&mut self) -> Result<()> {
        Err(Error::from(ErrorKind::Unsupported))
    }

    pub fn counts(&self) -> Counts {
        self.counts
    }

    pub fn controller(&self) -> Option<Controller> {
        None
    }

    pub fn start(&mut self, start: &Start) -> Result<()> {
        let mut state = State::default();
        // SAFETY: room for what the request writes.
        unsafe {
            asked(
                self.vcpu.as_raw_fd(),
                GET_SREGS,
                &raw mut state.sregs as u64,
            )?
        };
        let mut msrs = Vec::new();
        for (reg, value) in &start.registers {
            if let Some(msr) = state.set(*reg, *value)? {
                msrs.push(msr);
            }
        }
        let held = |table: Table| Held::new(table.base, table.limit);
        state.sregs.gdt = held(start.segments);
        state.sregs.idt = held(start.gates);
        let (selector, task) = start.task;
        state.sregs.tr = Segment::task(selector, task.base, task.limit.into());
        for msr in msrs {
            set_msrs(&self.vcpu, [msr])?;
        }
        self.page.begin_with(&state);
        Ok(())
    }

    pub fn run(&mut self) -> Result<Left> {
        loop {
            if let Some(left) = self.run_once()? {
                return Ok(left);
            }
        }
    }

    /// `None` when the code left for something that was seen to here.
    fn run_once(&mut self) -> Result<Option<Left>> {
        self.asked = Asked::Nothing;
        // SAFETY: the request takes nothing.
        match unsafe { asked(self.vcpu.as_raw_fd(), crate::compartment::RUN, 0) } {
            Ok(_) => {}
            Err(why) if why.kind() == ErrorKind::Interrupted => return Ok(Some(Left::Interrupted)),
            Err(why) => {
                let why = format!("the host's KVM ended the run: {why}");
                return Ok(Some(Left::Broken(why)));
            }
        }
        let page = self.page;
        let reason = page.exit_reason();
        match reason {
            EXIT_IO => self.counts.ports += 1,
            EXIT_MMIO => self.counts.memory += 1,
            EXIT_RDMSR | EXIT_WRMSR => self.counts.registers += 1,
            _ => {}
        }
        if reason == EXIT_MMIO && self.registers() {
            return Ok(None);
        }
        Ok(Some(match reason {
            EXIT_HLT => Left::Halted,
            EXIT_IO => {
                let [is_write, len, port, port_high] = page.bytes::<4>(REASON);
                let port = u16::from_le_bytes([port, port_high]);
                let count = u32::from_le_bytes(page.bytes(REASON + 4));
                let at = u64::from_le_bytes(page.bytes(REASON + 8)) as usize;
                let whole = usize::from(len) * count as usize;
                if len > 4 || at.checked_add(whole).is_none_or(|end| end > self.page_len) {
                    let why = format!("a port of {len} bytes at {at}");
                    return Ok(Some(Left::Broken(why)));
                }
                if is_write == 0 {
                    // One that was never answered reads zeros. Of several at once the first is told, and
                    // all are answered with it.
                    page.fill(at, whole);
                    self.asked = Asked::Port(at, whole);
                    return Ok(Some(Left::PortRead { port, len }));
                }
                let mut value = [0; 4];
                page.read(at, &mut value[..len.into()]);
                let value = u32::from_le_bytes(value);
                Left::PortWrite { port, len, value }
            }
            EXIT_MMIO => Left::Missing {
                at: u64::from_le_bytes(page.bytes(REASON)),
                write: page.bytes::<1>(REASON + 20) != [0],
            },
            EXIT_RDMSR => {
                page.write(REASON + 16, &[0; 8]);
                self.asked = Asked::Register;
                Left::RegisterRead {
                    number: u32::from_le_bytes(page.bytes(REASON + 12)),
                }
            }
            EXIT_WRMSR => {
                self.asked = Asked::Register;
                Left::RegisterWrite {
                    number: u32::from_le_bytes(page.bytes(REASON + 12)),
                    value: u64::from_le_bytes(page.bytes(REASON + 16)),
                }
            }
            EXIT_SHUTDOWN => Left::Broken("a fault as the code went to a fault".into()),
            EXIT_FAIL_ENTRY => Left::Broken(format!(
                "the processor did not take the registers: {:#x}",
                u64::from_le_bytes(page.bytes(REASON))
            )),
            EXIT_INTERNAL_ERROR => Left::Broken(format!(
                "the host's KVM could not go on: {}",
                u32::from_le_bytes(page.bytes(REASON))
            )),
            other => Left::Broken(format!("the host's KVM says {other}")),
        }))
    }

    pub fn give(&mut self, value: u64) -> Result<()> {
        match self.asked {
            Asked::Port(at, len) => {
                let value = value.to_le_bytes();
                let all: Vec<u8> = value[..4].iter().copied().cycle().take(len).collect();
                self.page.write(at, &all);
            }
            Asked::Register => self.page.write(REASON + 16, &value.to_le_bytes()),
            Asked::Nothing => return Err(nothing_asked()),
        }
        Ok(())
    }

    pub fn refuse(&mut self) -> Result<()> {
        match self.asked {
            Asked::Register => self.page.write(REASON, &[1]),
            _ => return Err(nothing_asked()),
        }
        Ok(())
    }

    pub fn standing(&self) -> Result<Standing> {
        let state = self.page.state();
        Ok(Standing {
            at: state.regs.rip,
            stack: state.regs.rsp,
            flags: state.regs.rflags,
            result: state.regs.rax,
            given: [
                state.regs.rcx,
                state.regs.rdx,
                state.regs.r[0],
                state.regs.r[1],
            ],
            kept: [
                state.regs.rbx,
                state.regs.rbp,
                state.regs.rsi,
                state.regs.rdi,
                state.regs.r[4],
                state.regs.r[5],
                state.regs.r[6],
                state.regs.r[7],
            ],
            tables: state.sregs.cr3,
            modes: state.sregs.efer,
            fault: state.sregs.cr2,
            program: !state.in_kernel(),
        })
    }
}

fn nothing_asked() -> Error {
    Error::other("the code asked for nothing that could be answered so")
}

/// Changes what KVM says of a processor to what it says of the one here, but for what the code turns on,
/// which KVM adds itself: a count, a gap, and entries of ten words, the leaf, the one below it, flags,
/// four values, and room. KVM's own leaves are taken out, and it answers for one that is not there as a
/// processor does.
fn describe(leaves: &mut Vec<u32>) {
    let count = leaves[0] as usize;
    let mut own = Vec::with_capacity(count * 10);
    for entry in leaves[2..][..count * 10].chunks_exact(10) {
        if HYPERVISORS.contains(&entry[0]) {
            continue;
        }
        let values = [entry[3], entry[4], entry[5], entry[6]];
        let values = described(entry[0], entry[1], values, 0);
        own.extend_from_slice(&entry[..3]);
        own.extend(values);
        own.extend_from_slice(&entry[7..]);
    }
    leaves.truncate(2);
    leaves[0] = (own.len() / 10) as u32;
    leaves.extend(own);
}

impl State {
    /// Puts `value` into `reg`; what the registers here have no place for comes back.
    fn set(&mut self, reg: Reg, value: Value) -> Result<Option<Msr>> {
        let word = match value {
            Value::Segment(segment) => {
                let segment = Segment::from(segment);
                match reg {
                    Reg::Cs => self.sregs.cs = segment,
                    Reg::Ss => self.set_data(segment),
                    _ => return Err(no_place(reg)),
                }
                return Ok(None);
            }
            Value::Word(word) => word,
        };
        let regs = &mut self.regs;
        let into = match reg {
            Reg::Rax => &mut regs.rax,
            Reg::Rbx => &mut regs.rbx,
            Reg::Rcx => &mut regs.rcx,
            Reg::Rdx => &mut regs.rdx,
            Reg::Rsi => &mut regs.rsi,
            Reg::Rdi => &mut regs.rdi,
            Reg::Rsp => &mut regs.rsp,
            Reg::Rbp => &mut regs.rbp,
            Reg::R8 => &mut regs.r[0],
            Reg::R9 => &mut regs.r[1],
            Reg::Rip => &mut regs.rip,
            Reg::Rflags => &mut regs.rflags,
            Reg::Cr0 => &mut self.sregs.cr0,
            Reg::Cr3 => &mut self.sregs.cr3,
            Reg::Cr4 => &mut self.sregs.cr4,
            Reg::Efer => &mut self.sregs.efer,
            Reg::FsBase => &mut self.sregs.fs.base,
            Reg::GsBase => &mut self.sregs.gs.base,
            Reg::KernelGsBase => {
                return Ok(Some(Msr::new(crate::compartment::MSR_KERNEL_GS_BASE, word)))
            }
            other => return Err(no_place(other)),
        };
        *into = word;
        Ok(None)
    }

    /// The segments of data are all the stack's, and FS and GS keep where they begin.
    fn set_data(&mut self, segment: Segment) {
        let (fs, gs) = (self.sregs.fs.base, self.sregs.gs.base);
        self.sregs.ss = segment;
        self.sregs.ds = segment;
        self.sregs.es = segment;
        (self.sregs.fs, self.sregs.gs) = (segment, segment);
        (self.sregs.fs.base, self.sregs.gs.base) = (fs, gs);
    }
}

fn no_place(reg: Reg) -> Error {
    Error::other(format!("a kernel's start says nothing of {reg:?}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn x_fr24_every_leaf_the_host_has_is_said_but_the_hypervisors() {
        let mut leaves = vec![3, 0];
        leaves.extend([1, 0, 0, 5, 6, 1 << 31, 8, 0, 0, 0]);
        leaves.extend([0x4000_0000, 0, 0, 1, 2, 3, 4, 0, 0, 0]);
        leaves.extend([7, 0, 1, 1, 2, 3, 4, 0, 0, 0]);
        // Room that KVM left empty.
        leaves.extend([0; 20]);
        describe(&mut leaves);
        assert_eq!((leaves[0], leaves.len()), (2, 22));
        assert_eq!(leaves[2..9], [1, 0, 0, 5, 6 | 1 << 16, 0, 8]);
        assert_eq!(leaves[12..19], [7, 0, 1, 1, 2, 3, 4]);
    }

    #[test]
    fn x_fr24_a_segment_register_keeps_where_it_begins() {
        let mut state = State::default();
        let data = Value::Segment(crate::x86_64::RING3[1]);
        state.set(Reg::GsBase, Value::Word(0x1000)).unwrap();
        state.set(Reg::Ss, data).unwrap();
        assert_eq!(state.sregs.gs.base, 0x1000);
        assert!(state.set(Reg::Dr0, Value::Word(0)).is_err());
    }
}
