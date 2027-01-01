//! A thread whose calls go to the kernel's code in its compartment, on an ARM64 processor: what each way
//! it leaves the compartment comes to, wherever on the way in or out it stood.
//!
//! A thread is at one of four places as the host has it. It is in its own code, or at an `eret` behind
//! which that goes on. It is in the kernel's code. Or it is on the way between the two
//! ([`crate::door`]), where nobody but the thread can go on: it is run to the end of that way before a
//! stop is told.
//!
//! What this needs of the processor is to run it and to read and set its registers ([`Processor`]), so the
//! tests have one of their own.

use super::Exit;
use crate::aarch64::{self, Left, Reg, FROM_EL0, FROM_EL1, GENERAL};
use crate::channel::LEFT_WORDS;
use crate::door::{self, Door, Doorway, Slot, ASKED_CHANGES, ASKED_STOP, ASKED_TOUCH};
use crate::inside::aarch64::KERNEL_SPACE;
use crate::partition::Error;

// Those that the way out writes, and the thread pointer that the thread's own code has.
const _: () = assert!(LEFT_WORDS == door::OUTSIDE_WORDS + 1);

/// What the host runs a thread with.
pub(super) trait Processor {
    fn run(&mut self) -> Result<Left, Error>;
    fn get(&self, registers: &[Reg]) -> Result<Vec<u64>, Error>;
    fn set(&mut self, registers: &[(Reg, u64)]) -> Result<(), Error>;
}

/// What a run came to.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Came {
    /// To what the kernel is told.
    To(Exit),
    /// To an exception of the thread's own code, which is told as for every other thread.
    Raised { syndrome: u64, address: u64 },
    /// To a page of the thread's own that the host has no memory for, or to nothing it can go on from.
    Other(Left),
}

/// Where a thread stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stands {
    /// In its own code.
    Own,
    /// At an `eret` that goes there.
    Returning,
    /// In the kernel's code.
    Kernel,
    /// At a vector that the kernel's code came to by a fault. ELR_EL1 and SPSR_EL1 say where that code was.
    Faulted,
    /// On the way in or out.
    OnTheWay,
}

/// Where a thread with these PC and PSTATE stands.
fn stands(at: u64, state: u64) -> Stands {
    const MODE: u64 = 0b1111;
    if state & MODE == aarch64::EL0 {
        return Stands::Own;
    }
    if at < aarch64::USER_END {
        return Stands::Kernel;
    }
    let behind = |entry: u8| aarch64::VECTORS + u64::from(entry) * aarch64::ENTRY + 4;
    if at == behind(FROM_EL0) || Doorway::get().is_return(at) {
        Stands::Returning
    } else if at == behind(FROM_EL1) {
        Stands::Faulted
    } else {
        Stands::OnTheWay
    }
}

/// The registers [`words_of`] is made from.
pub(super) fn left_registers() -> Vec<Reg> {
    let mut wanted = GENERAL.to_vec();
    wanted.extend([
        Reg::Sp,
        Reg::SpEl1,
        Reg::Pc,
        Reg::Pstate,
        Reg::ElrEl1,
        Reg::SpsrEl1,
        Reg::TpidrEl0,
    ]);
    wanted
}

/// The words that say where the kernel's work goes on for whoever has its memory ([`LEFT_WORDS`]), of a thread with these registers, for an exception of `syndrome` that was about
/// `address`. `None` when it stands on the way in or out, which only it can go.
pub(super) fn words_of(
    registers: &[u64],
    address: u64,
    syndrome: u64,
) -> Option<[u64; LEFT_WORDS]> {
    let &[own_sp, sp, at, state, elr, spsr, pointer] = &registers[GENERAL.len()..] else {
        unreachable!("the registers behind the general ones")
    };
    let (sp, at, state) = match stands(at, state) {
        Stands::Own => (own_sp, at, state),
        Stands::Returning => (own_sp, elr, spsr),
        Stands::Kernel => (sp, at, state),
        Stands::Faulted => (sp, elr, spsr),
        Stands::OnTheWay => return None,
    };
    let mut words = [0; LEFT_WORDS];
    words[..GENERAL.len()].copy_from_slice(&registers[..GENERAL.len()]);
    words[GENERAL.len()..].copy_from_slice(&[sp, at, state, syndrome, address, pointer]);
    Some(words)
}

/// As [`words_of`], for a thread that is gone. What it had the host wake it may not have, but the host looks
/// for that itself where a process ended. So one that stood there goes on behind it, as any other in the
/// kernel's code.
pub(super) fn words_of_gone(registers: &[u64]) -> Option<[u64; LEFT_WORDS]> {
    const PC: usize = GENERAL.len() + 2;
    let mut registers = registers.to_vec();
    if Doorway::get().is_ringing(registers[PC]) {
        registers[PC] = registers[30];
    }
    words_of(&registers, 0, 0)
}

/// Where the code of a thread goes on that has these PC, PSTATE, ELR_EL1 and SPSR_EL1, and its state there.
pub(super) fn goes_on(at: u64, state: u64, elr: u64, spsr: u64) -> (u64, u64) {
    match stands(at, state) {
        Stands::Returning | Stands::Faulted => (elr, spsr),
        _ => (at, state),
    }
}

/// A thread's slot, and with it whether its calls go to the kernel's code. The page it is in lives as long
/// as the compartment, and code in the compartment writes to it too.
#[derive(Clone, Copy)]
pub(super) struct Visits {
    slot: *mut Slot,
    /// Where it is for EL1.
    address: u64,
}

impl Visits {
    /// The slot at `slot`, which is at `address` for EL1. It is there as long as this is used.
    pub(super) fn new(slot: *mut Slot, address: u64) -> Self {
        Visits { slot, address }
    }

    fn read(&self) -> Slot {
        // SAFETY: the slot is there, and the thread's code does not run while the host looks.
        unsafe { self.slot.read_volatile() }
    }

    fn write(&self, slot: Slot) {
        // SAFETY: as above, and it is this thread's alone.
        unsafe { self.slot.write_volatile(slot) }
    }

    /// The thread has no way in, and nothing is left of what it was at.
    pub(super) fn close(&self) {
        self.write(Slot::default());
    }

    /// The thread's calls go in as `door` says, whose addresses are of the kernel's memory. `kernel` is
    /// where the top table of the kernel's memory is in the compartment, and `upper` that of the upper
    /// half that goes with it.
    pub(super) fn open(&self, door: Door, kernel: u64, upper: u64) {
        assert_eq!(door.stack % 16, 0, "the processor needs it");
        assert_ne!(door.enter, 0, "it is what says that there is a way in");
        self.write(Slot {
            kernel_tables: [KERNEL_SPACE << 48 | kernel, upper],
            user_tables: [aarch64::TOP_TABLE, aarch64::EL1_TOP_TABLE],
            stack: door.stack,
            state: door.state,
            enter: door.enter,
            ring: Doorway::get().ring,
            ..Slot::default()
        });
    }

    pub(super) fn enters(&self) -> bool {
        self.read().enter != 0
    }

    /// Whether the kernel's code hears of the thread's writes to pages that are not there.
    pub(super) fn hears_touches(&self, hears: bool) {
        self.write(Slot {
            hears: hears.into(),
            ..self.read()
        });
    }

    /// What the processor has at EL1 while the thread's own code runs.
    pub(super) fn own(&self) -> [(Reg, u64); 4] {
        [
            (Reg::SpEl1, self.address),
            (Reg::TpidrEl1, self.address),
            (Reg::Ttbr0, aarch64::TOP_TABLE),
            (Reg::Ttbr1, aarch64::EL1_TOP_TABLE),
        ]
    }

    /// Forgets what the way back was asked for of these, and says which of them it was.
    fn take(&self, which: u64) -> u64 {
        let slot = self.read();
        let was = slot.asked | slot.touched;
        self.write(Slot {
            asked: slot.asked & !which,
            touched: slot.touched & !which,
            ..slot
        });
        was & which
    }

    fn ask_stop(&self) {
        let slot = self.read();
        self.write(Slot {
            asked: slot.asked | ASKED_STOP,
            ..slot
        });
    }

    /// The kernel's process goes on with what the thread was at, also with a touch and with what a call
    /// changed.
    pub(super) fn left(&self) {
        self.take(ASKED_TOUCH | ASKED_CHANGES);
    }

    /// Runs the thread until it leaves for something that is told. `kernels` says which piece of the
    /// kernel's memory is at an address of the compartment. `stop_owed` is set when a stop is still to be
    /// told once this was.
    pub(super) fn run(
        &self,
        on: &mut impl Processor,
        stop_owed: &mut bool,
        kernels: impl Fn(u64) -> Option<u64>,
    ) -> Result<Came, Error> {
        const ALL: u64 = u64::MAX;
        loop {
            return Ok(match on.run()? {
                Left::Called {
                    number: door::PARTING,
                } => match self.take(ALL) {
                    0 => continue,
                    ASKED_CHANGES => Came::To(Exit::Changed),
                    asked if asked & ASKED_STOP == 0 => Came::To(Exit::Touched),
                    // A stop has the kernel's process look at everything.
                    _ => Came::To(Exit::Stopped),
                },
                Left::Called { number: door::GONE } => {
                    *stop_owed = self.take(ALL) & ASKED_STOP != 0;
                    // Its next run is of its own code, wherever that is to go on.
                    on.set(&self.own())?;
                    Came::To(Exit::Outside)
                }
                Left::Called { number: door::RING } => Came::To(Exit::Rings {
                    number: self.read().rings,
                }),
                Left::Vector {
                    entry: FROM_EL0,
                    syndrome,
                    address,
                } => {
                    *stop_owed = self.take(ASKED_STOP) != 0;
                    Came::Raised { syndrome, address }
                }
                Left::Vector {
                    entry: FROM_EL1,
                    syndrome,
                    address,
                } => Came::To(Exit::KernelFault { syndrome, address }),
                Left::Memory {
                    at,
                    address,
                    syndrome,
                } => match kernels(at) {
                    // A page of the program's may be the kernel's memory too, and its own code reaches for
                    // that by an address of the program's.
                    Some(from) if !self.in_own(on)? => Came::To(Exit::KernelMemory { from }),
                    // A page of the program's that the kernel's code reached for: its process goes on.
                    _ if self.in_kernel(on)? => Came::To(Exit::KernelFault { syndrome, address }),
                    _ => Came::Other(Left::Memory {
                        at,
                        address,
                        syndrome,
                    }),
                },
                Left::Trapped { syndrome } if self.in_kernel(on)? => Came::To(Exit::KernelFault {
                    syndrome,
                    address: 0,
                }),
                Left::Stopped { at } => match self.stopped(on, at, stop_owed)? {
                    Some(came) => came,
                    None => continue,
                },
                left => Came::Other(left),
            });
        }
    }

    fn in_kernel(&self, on: &impl Processor) -> Result<bool, Error> {
        Ok(self.stands_in(on)? == Stands::Kernel)
    }

    /// Whether the thread is in its own code.
    fn in_own(&self, on: &impl Processor) -> Result<bool, Error> {
        Ok(self.stands_in(on)? == Stands::Own)
    }

    fn stands_in(&self, on: &impl Processor) -> Result<Stands, Error> {
        let [at, state] = on.get(&[Reg::Pc, Reg::Pstate])?[..] else {
            unreachable!("two registers")
        };
        Ok(stands(at, state))
    }

    /// A stop took the thread out at `at`. `None` when it is on the way in or out, from where it goes on:
    /// the stop is told at the end of that.
    fn stopped(
        &self,
        on: &mut impl Processor,
        at: u64,
        stop_owed: &mut bool,
    ) -> Result<Option<Came>, Error> {
        let state = on.get(&[Reg::Pstate])?[0];
        match stands(at, state) {
            Stands::Own | Stands::Returning => return Ok(Some(Came::To(Exit::Stopped))),
            Stands::Kernel | Stands::Faulted => return Ok(Some(Came::To(Exit::KernelStopped))),
            Stands::OnTheWay => {}
        }
        let way = Doorway::get();
        if at == way.parting {
            // The `hvc` would have had this done.
            on.set(&[(Reg::Pc, way.left)])?;
            self.take(u64::MAX);
            return Ok(Some(Came::To(Exit::Stopped)));
        }
        if at == way.tell {
            // The exception is told now, as the `hvc` would have, and the stop next.
            let [syndrome, address] = on.get(&[Reg::EsrEl1, Reg::FarEl1])?[..] else {
                unreachable!("two registers")
            };
            on.set(&[(Reg::Pc, way.told)])?;
            self.take(ASKED_STOP);
            *stop_owed = true;
            return Ok(Some(Came::Raised { syndrome, address }));
        }
        self.ask_stop();
        if way.is_leaving(at) {
            // It may be past where it looks for that.
            let slot = self.read();
            on.set(&[
                (Reg::Pc, way.leave),
                (Reg::SpEl1, slot.stack - door::REGISTERS_LEN),
                (Reg::Ttbr0, slot.kernel_tables[0]),
                (Reg::Ttbr1, slot.kernel_tables[1]),
            ])?;
        }
        Ok(None)
    }

    /// The thread left its own code for [`Exit::Stopped`], as an interrupt waits for the kernel's processor
    /// that runs it. Its next run is the kernel's code, which takes the interrupt, and then its own.
    pub(super) fn takes_interrupts(&self, on: &mut impl Processor) -> Result<(), Error> {
        const WANTED: [Reg; 5] = [
            Reg::Pc,
            Reg::Pstate,
            Reg::ElrEl1,
            Reg::SpsrEl1,
            Reg::SctlrEl1,
        ];
        let [at, state, elr, spsr, sctlr] = on.get(&WANTED)?[..] else {
            unreachable!("five registers")
        };
        let (at, state) = goes_on(at, state, elr, spsr);
        on.set(&[
            (Reg::ElrEl1, at),
            (Reg::SpsrEl1, state),
            (Reg::FarEl1, 0),
            (Reg::Pc, Doorway::get().interrupt),
            (Reg::Pstate, aarch64::el1_state(sctlr)),
        ])
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::door::tests::{self as way, Cpu, Left as Step};
    use crate::door::{INTERRUPTED, USER};

    const RESULT: u64 = 1234;

    /// What the kernel's function does.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum Kernel {
        Returns,
        /// It has the host wake this number first.
        Rings(u64),
        /// It leaves in the middle.
        Leaves,
        /// It touches what is not there.
        Faults,
    }

    /// The processor of the door's tests, with a kernel and a program that runs until it is stopped.
    struct Thread {
        cpu: Cpu,
        slot: Box<Slot>,
        kernel: Kernel,
        /// Whether the processor is at EL1.
        el1: bool,
        /// After how many more instructions the host stops it.
        stop_in: Option<usize>,
        /// How often the program's own code went on.
        own_runs: usize,
    }

    impl Thread {
        /// A thread whose code just raised an exception with this syndrome, and its slot.
        fn raised(syndrome: u64, kernel: Kernel) -> (Self, Visits) {
            let cpu = Cpu::raised(syndrome);
            let mut slot = Box::new(Slot::default());
            let visits = Visits::new(&raw mut *slot, cpu.sp);
            let door = Door {
                stack: way::STACK,
                state: way::STATE,
                enter: way::ENTER,
            };
            visits.open(door, way::KERNEL[0] & 0xFFFF_FFFF, way::KERNEL[1]);
            let thread = Thread {
                cpu,
                slot,
                kernel,
                el1: true,
                stop_in: None,
                own_runs: 0,
            };
            (thread, visits)
        }

        /// The words of the slot, by where each is.
        fn slot_words(&mut self) -> &mut [u64; 16] {
            const _: () = assert!(size_of::<Slot>() == 16 * 8);
            // SAFETY: a slot is that many words, and any value is one.
            unsafe { &mut *(&raw mut *self.slot).cast() }
        }

        fn code(&mut self) -> Left {
            let door = Doorway::get();
            loop {
                if self.stop_in == Some(0) {
                    self.stop_in = None;
                    return Left::Stopped { at: self.cpu.pc };
                }
                if !self.el1 {
                    self.own_runs += 1;
                    self.stop_in = None;
                    return Left::Stopped { at: self.cpu.pc };
                }
                self.stop_in = self.stop_in.map(|left| left - 1);
                if self.cpu.pc == way::ENTER {
                    let leave = self.cpu.x[30];
                    match self.kernel {
                        Kernel::Returns => {
                            self.cpu.memory.insert(way::REGISTERS, RESULT);
                            self.cpu.pc = leave;
                        }
                        Kernel::Rings(number) => {
                            self.cpu.x[0] = number;
                            self.cpu.pc = door.ring;
                        }
                        Kernel::Leaves => {
                            self.cpu.x[0] = way::STATE + 8;
                            self.cpu.pc = door.out;
                        }
                        Kernel::Faults => {
                            self.cpu.system.insert(way::ELR, way::ENTER);
                            self.cpu.system.insert(way::SPSR, aarch64::EL1_MASKED);
                            self.cpu.pc = aarch64::VECTORS + 4 * aarch64::ENTRY + 4;
                            return Left::Vector {
                                entry: FROM_EL1,
                                syndrome: way::WRITE,
                                address: 5,
                            };
                        }
                    }
                    continue;
                }
                match self.cpu.step() {
                    None | Some(Step::Enters) => {}
                    Some(Step::Returns) => {
                        self.cpu.pc = self.cpu.system[&way::ELR];
                        self.el1 = false;
                    }
                    Some(Step::Tells(number)) => {
                        self.cpu.pc += 4;
                        let system = |one: u32| self.cpu.system[&one];
                        return match number {
                            8 => Left::Vector {
                                entry: FROM_EL0,
                                syndrome: system(way::ESR),
                                address: system(way::FAR),
                            },
                            number => Left::Called { number },
                        };
                    }
                }
            }
        }

        /// The registers that the thread's own code goes on with: the general ones, its stack, where it
        /// goes on and in which state.
        fn own(&self) -> ([u64; 31], [u64; 3]) {
            let words =
                words_of(&self.get(&left_registers()).unwrap(), 0, 0).expect("it can go on");
            (
                std::array::from_fn(|n| words[n]),
                std::array::from_fn(|n| words[31 + n]),
            )
        }

        fn is_at_rest(&mut self) {
            assert_eq!(self.cpu.sp, self.cpu.system[&way::TPIDR]);
            let tables = [way::TTBR0, way::TTBR1].map(|one| self.cpu.system[&one]);
            assert_eq!(tables, way::PROGRAM);
            assert_eq!((self.slot.asked, self.slot.touched), (0, 0));
        }
    }

    impl Processor for Thread {
        fn run(&mut self) -> Result<Left, Error> {
            // The processor finds the slot in its memory, and the host in this process's.
            let at = self.cpu.system[&way::TPIDR];
            let words = *self.slot_words();
            for (n, word) in (0..).zip(words) {
                self.cpu.memory.insert(at + n * 8, word);
            }
            let left = self.code();
            for n in 0..16 {
                self.slot_words()[n] = self.cpu.memory[&(at + n as u64 * 8)];
            }
            Ok(left)
        }

        fn get(&self, registers: &[Reg]) -> Result<Vec<u64>, Error> {
            Ok(registers
                .iter()
                .map(|&register| self.one(register))
                .collect())
        }

        fn set(&mut self, registers: &[(Reg, u64)]) -> Result<(), Error> {
            for &(register, value) in registers {
                match (register, system(register)) {
                    (_, Some(number)) => _ = self.cpu.system.insert(number, value),
                    (Reg::Pc, _) => self.cpu.pc = value,
                    (Reg::SpEl1, _) => self.cpu.sp = value,
                    (Reg::Pstate, _) => self.el1 = value & 0xF != 0,
                    other => panic!("{other:?} is not set here"),
                }
            }
            Ok(())
        }
    }

    impl Thread {
        fn one(&self, register: Reg) -> u64 {
            if let Some(n) = GENERAL.iter().position(|&one| one == register) {
                return self.cpu.x[n];
            }
            match (register, system(register)) {
                (_, Some(number)) => self.cpu.system[&number],
                (Reg::Pc, _) => self.cpu.pc,
                (Reg::SpEl1, _) => self.cpu.sp,
                (Reg::Pstate, _) if self.el1 => aarch64::EL1_MASKED,
                (Reg::Pstate, _) => self.cpu.system[&way::SPSR],
                (Reg::TpidrEl0, _) => 0,
                (Reg::SctlrEl1, _) => aarch64::SCTLR,
                other => panic!("{other:?} is not read here"),
            }
        }
    }

    fn system(register: Reg) -> Option<u32> {
        Some(match register {
            Reg::Sp => way::SP_EL0,
            Reg::TpidrEl1 => way::TPIDR,
            Reg::Ttbr0 => way::TTBR0,
            Reg::Ttbr1 => way::TTBR1,
            Reg::ElrEl1 => way::ELR,
            Reg::SpsrEl1 => way::SPSR,
            Reg::EsrEl1 => way::ESR,
            Reg::FarEl1 => way::FAR,
            _ => return None,
        })
    }

    const NOTHING: fn(u64) -> Option<u64> = |_| None;

    /// Has `check` look at a thread that raised `syndrome` and is stopped after every number of
    /// instructions there is before its own code goes on again.
    fn stopped_anywhere(syndrome: u64, hears: bool, check: impl Fn(&mut Thread, Came, bool, bool)) {
        for after in 0..1000 {
            let (mut thread, visits) = Thread::raised(syndrome, Kernel::Returns);
            visits.hears_touches(hears);
            thread.stop_in = Some(after);
            let mut owed = false;
            let came = visits.run(&mut thread, &mut owed, NOTHING).unwrap();
            // The program ran, or a thing was told, before the stop came.
            let early = thread.own_runs > 0 || thread.stop_in.is_some();
            check(&mut thread, came, owed, early);
            if early {
                assert!(after > 5, "the way is longer than that");
                return;
            }
        }
        panic!("the way has an end");
    }

    #[test]
    fn x_fr33_a_stop_anywhere_on_a_calls_way_is_told_behind_the_call() {
        let before = Cpu::raised(way::CALL);
        stopped_anywhere(way::CALL, false, |thread, came, owed, _| {
            assert!(!owed);
            if came == Came::To(Exit::KernelStopped) {
                assert_eq!(thread.cpu.pc, way::ENTER);
                return;
            }
            assert_eq!(came, Came::To(Exit::Stopped));
            let (x, rest) = thread.own();
            assert_eq!((x[0], &x[1..]), (RESULT, &before.x[1..]));
            assert_eq!(rest, [0x7F_0000, 0x40_1000, 0x6000_0000]);
            assert_eq!(thread.cpu.memory[&way::STATE], u64::from(USER));
            thread.is_at_rest();
        });
    }

    #[test]
    fn x_fr33_a_stop_anywhere_on_a_touchs_way_is_told_behind_the_touch() {
        let before = Cpu::raised(way::WRITE);
        stopped_anywhere(way::WRITE, true, |thread, came, owed, early| {
            assert!(!owed);
            match came {
                Came::To(Exit::KernelStopped) => return,
                Came::To(Exit::Touched) => assert!(early, "the stop is lost"),
                came => assert_eq!(came, Came::To(Exit::Stopped)),
            }
            let (x, rest) = thread.own();
            assert_eq!(&x[1..], &before.x[1..]);
            assert_eq!(rest[1], 0x40_1000, "it touches again");
            thread.is_at_rest();
        });
    }

    #[test]
    fn x_nfr5_an_exception_is_told_before_a_stop_that_met_it() {
        let before = Cpu::raised(way::WRITE);
        stopped_anywhere(way::WRITE, false, |thread, came, owed, early| {
            let raised = Came::Raised {
                syndrome: way::WRITE,
                address: 0x70_0008,
            };
            assert_eq!((came, owed), (raised, !early));
            assert_eq!(
                thread.own(),
                (before.x, [0x7F_0000, 0x40_1000, 0x6000_0000])
            );
            thread.is_at_rest();
        });
    }

    #[test]
    fn x_fr33_a_touch_and_what_a_call_changed_are_told_at_the_threads_own_code() {
        let (mut thread, visits) = Thread::raised(way::WRITE, Kernel::Returns);
        visits.hears_touches(true);
        let run = |thread: &mut Thread| visits.run(thread, &mut false, NOTHING).unwrap();
        assert_eq!(run(&mut thread), Came::To(Exit::Touched));
        thread.is_at_rest();
        assert_eq!(thread.own_runs, 0);

        let (mut thread, visits) = Thread::raised(way::CALL, Kernel::Returns);
        thread.slot.asked = ASKED_CHANGES;
        let run = |thread: &mut Thread| visits.run(thread, &mut false, NOTHING).unwrap();
        assert_eq!(run(&mut thread), Came::To(Exit::Changed));
        thread.is_at_rest();
        // Its next run is its own code.
        assert_eq!(run(&mut thread), Came::To(Exit::Stopped));
        assert_eq!(thread.own_runs, 1);
    }

    #[test]
    fn x_fr33_the_kernels_code_leaves_and_the_host_has_the_thread_as_its_own_code_does() {
        let (mut thread, visits) = Thread::raised(way::CALL, Kernel::Leaves);
        let came = visits.run(&mut thread, &mut false, NOTHING).unwrap();
        assert_eq!(came, Came::To(Exit::Outside));
        thread.is_at_rest();
        // Nobody goes on from there by the thread's registers.
        let registers = thread.get(&left_registers()).unwrap();
        assert_eq!(words_of(&registers, 0, 0), None);
    }

    #[test]
    fn x_fr33_the_kernels_code_goes_on_behind_what_it_has_the_host_wake() {
        let (mut thread, visits) = Thread::raised(way::CALL, Kernel::Rings(7));
        let came = visits.run(&mut thread, &mut false, NOTHING).unwrap();
        assert_eq!(came, Came::To(Exit::Rings { number: 7 }));
        assert_eq!(thread.cpu.pc, Doorway::get().ring + 12);
    }

    #[test]
    fn x_fr33_a_fault_of_the_kernels_code_is_told_with_the_registers_it_had() {
        let (mut thread, visits) = Thread::raised(way::CALL, Kernel::Faults);
        let came = visits.run(&mut thread, &mut false, NOTHING).unwrap();
        let (syndrome, address) = (way::WRITE, 5);
        assert_eq!(came, Came::To(Exit::KernelFault { syndrome, address }));
        let registers = thread.get(&left_registers()).unwrap();
        let words = words_of(&registers, address, syndrome).expect("the kernel's code");
        let rest = [
            way::REGISTERS,
            way::ENTER,
            aarch64::EL1_MASKED,
            syndrome,
            address,
            0,
        ];
        assert_eq!(words[31..], rest);
        assert_eq!(words[0], way::REGISTERS);
    }

    #[test]
    fn x_fr33_an_interrupt_is_taken_wherever_the_threads_own_code_is_to_go_on() {
        // Behind an exception that was told, and in its own code.
        for returning in [true, false] {
            let (mut thread, visits) = Thread::raised(way::WRITE, Kernel::Returns);
            let before = thread.cpu.clone();
            visits.run(&mut thread, &mut false, NOTHING).unwrap();
            if !returning {
                thread.cpu.pc = 0x40_1000;
                thread.el1 = false;
                thread.cpu.system.insert(way::ELR, 99);
            }
            visits.takes_interrupts(&mut thread).unwrap();
            // It stops in the kernel's function.
            while thread.cpu.pc != way::ENTER {
                assert!(thread.cpu.step().is_none_or(|left| left == Step::Enters));
            }
            assert_eq!((thread.cpu.x[1], thread.cpu.x[2]), (INTERRUPTED, 0));
            let came = visits.run(&mut thread, &mut false, NOTHING).unwrap();
            assert_eq!(came, Came::To(Exit::Stopped));
            assert_eq!(thread.own_runs, 1);
            let (x, rest) = thread.own();
            assert_eq!(&x[1..], &before.x[1..]);
            assert_eq!(rest, [0x7F_0000, 0x40_1000, 0x6000_0000]);
        }
    }

    #[test]
    fn x_fr33_memory_that_is_not_there_is_the_kernels_or_the_threads_own() {
        struct Reaches(Thread, u64);
        impl Processor for Reaches {
            fn run(&mut self) -> Result<Left, Error> {
                Ok(Left::Memory {
                    at: self.1,
                    address: 6,
                    syndrome: way::WRITE,
                })
            }
            fn get(&self, registers: &[Reg]) -> Result<Vec<u64>, Error> {
                self.0.get(registers)
            }
            fn set(&mut self, _: &[(Reg, u64)]) -> Result<(), Error> {
                Ok(())
            }
        }
        let kernels = |at: u64| (at == 0x9000).then_some(0x1_0000);
        for (at, in_kernel, expected) in [
            (0x9000, true, Some(Exit::KernelMemory { from: 0x1_0000 })),
            (
                0x5000,
                true,
                Some(Exit::KernelFault {
                    syndrome: way::WRITE,
                    address: 6,
                }),
            ),
            (0x5000, false, None),
            // The program's own page, which is in the kernel's memory.
            (0x9000, false, None),
        ] {
            let (mut thread, visits) = Thread::raised(way::CALL, Kernel::Returns);
            (thread.cpu.pc, thread.el1) = (way::ENTER, in_kernel);
            let came = visits.run(&mut Reaches(thread, at), &mut false, kernels);
            let other = Came::Other(Left::Memory {
                at,
                address: 6,
                syndrome: way::WRITE,
            });
            assert_eq!(came.unwrap(), expected.map_or(other, Came::To));
        }
    }

    #[test]
    fn x_nfr5_a_thread_that_ends_as_it_rings_is_at_the_kernels_work() {
        let way = Doorway::get();
        let (mut thread, visits) = Thread::raised(way::CALL, Kernel::Rings(3));
        let came = visits.run(&mut thread, &mut false, |_| None).unwrap();
        assert_eq!(came, Came::To(Exit::Rings { number: 3 }));
        thread.cpu.x[30] = way::ENTER + 0x40;
        // Before the host had it leave, and after.
        for at in [0, 4, 8, 12].map(|n| way.ring + n) {
            thread.cpu.pc = at;
            let registers = thread.get(&left_registers()).unwrap();
            assert_eq!(words_of(&registers, 0, 0), None, "it can go on by itself");
            let words = words_of_gone(&registers).expect("the kernel's process goes on with it");
            assert_eq!(words[32], way::ENTER + 0x40);
            assert_eq!(words[31], thread.cpu.sp);
        }
        // One on the way in or out is not.
        thread.cpu.pc = way.begin;
        assert_eq!(words_of_gone(&thread.get(&left_registers()).unwrap()), None);
    }
}
