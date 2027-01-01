//! A compartment: the place one guest process's code runs, the memory attached to it, and the
//! threads that run in it.
//!
//! The compartment holds no kernel and no part of the guest's system. It is an address space
//! that starts empty; the host attaches the process's memory to it at the addresses the guest's
//! kernel chose, and a thread runs the process's own code there until something needs the
//! kernel: a system call, a touch of memory that is not attached, a fault. Then the thread
//! leaves the compartment and [`Thread::run`] returns what happened.
//!
//! This is the compartment of x86-64 processors. What it attaches and how its threads take
//! turns is the same on every processor ([`crate::partition`]).

use crate::channel::LEFT_WORDS;
use crate::door::{self, Door, Doorway, Slot};
use crate::extended::{self, Layout};
use crate::inside::{self, Cost, Inside, Kernel};
use crate::kernel_memory::{KernelMemory, NO_PLACE};
pub use crate::pages::Pages;
#[cfg(feature = "counts")]
pub use crate::partition::Settling;
pub use crate::partition::{Error, Takes};
use crate::partition::{Hypervisor, Ways};
use crate::x86_64::{self, Left, Reg, Value};
pub use dsx_memory::{Access, Memory};
use std::sync::OnceLock;

#[cfg(windows)]
#[path = "compartment.mingw.rs"]
mod host;
#[cfg(windows)]
pub use host::defences;
#[cfg(windows)]
pub(crate) use host::{name as register_name, Aligned, Partition, BASE_ATTRIBUTES};

/// The host's part of a compartment, and of a thread: what its hypervisor holds.
type HostCompartment = crate::partition::Compartment<host::Partition>;
type HostThread<'a> = crate::partition::Thread<'a, host::Partition>;

/// How many of a thread's registers are the first words of [`Thread::left_words`].
const LEFT_OWN: usize = x86_64::FRAME_RFLAGS + 1;

/// The registers [`words_of`] is made from.
fn left_registers() -> Vec<Reg> {
    let mut wanted = x86_64::FRAME[..LEFT_OWN].to_vec();
    wanted.extend([Reg::FsBase, Reg::KernelGsBase]);
    wanted
}

/// What [`Thread::left_words`] says of a thread with these registers.
fn words_of(registers: &[u64], address: u64, code: u64) -> Option<[u64; LEFT_WORDS]> {
    const RSP: usize = 4;
    const RSI: usize = 6;
    const RDI: usize = 7;
    const _: () = assert!(
        matches!(x86_64::FRAME[RSP], Reg::Rsp)
            && matches!(x86_64::FRAME[RSI], Reg::Rsi)
            && matches!(x86_64::FRAME[RDI], Reg::Rdi)
    );
    let (mut at, mut stack) = (registers[x86_64::FRAME_RIP], registers[RSP]);
    let way = Doorway::get();
    if way.is_going_out(at) {
        if way.has_stack_apart(at) {
            stack = registers[RDI];
        }
        at = registers[RSI];
    }
    if at >= x86_64::RING0_BASE {
        return None;
    }
    let mut words = [0; LEFT_WORDS];
    words[..LEFT_OWN].copy_from_slice(&registers[..LEFT_OWN]);
    words[x86_64::FRAME_RIP] = at;
    words[RSP] = stack;
    (words[LEFT_OWN], words[LEFT_OWN + 1]) = (address, code);
    // The bases that the thread's own code has, while it is in the kernel's.
    words[LEFT_OWN + 2..].copy_from_slice(&registers[LEFT_OWN..]);
    Some(words)
}

/// What a thread was at that the host ended ([`Compartment::left_by`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LeftBy {
    /// It ran no code of the compartment's as it ended, and nobody knows what of this process it had.
    Elsewhere,
    /// It stood on the way into the kernel's code or out of it, with nothing of that begun or left.
    OnTheWay,
    /// It ran code, in the kernel's or in its own: [`Thread::left_words`] of it.
    Code([u64; LEFT_WORDS]),
}

/// Keeps a compartment from resting ([`Compartment::awake`]).
pub struct Awake<'a>(#[allow(dead_code)] crate::partition::Awake<'a, host::Partition>);

/// The most threads a compartment has at a time: the places a line of stops has marks for.
pub(crate) const MAX_THREADS: usize = crate::stop::PLACES;

/// The values `cpuid` gives a host program on the processor this runs on: eax, ebx, ecx and
/// edx. A compartment's code gets these, as the host's own programs do.
pub(crate) fn host_cpuid(leaf: u32, subleaf: u32) -> [u32; 4] {
    let host = core::arch::x86_64::__cpuid_count(leaf, subleaf);
    [host.eax, host.ebx, host.ecx, host.edx]
}

/// The bits of DR7 a thread's breakpoints use: each one's local and global switch, the two
/// that make data breakpoints exact, and each one's kind and length.
const DR7_ALLOWED: u64 = 0xFFFF_03FF;

/// How a `syscall` instruction leaves the compartment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SyscallTrap {
    /// The processor takes the instruction and enters the two-instruction target in ring 0,
    /// whose `hlt` leaves the compartment. The thread returns through `sysretq`.
    Target,
    /// The instruction is left undefined, and the invalid opcode exception it raises leaves the
    /// compartment. The host steps over the instruction itself.
    Undefined,
    /// As [`SyscallTrap::Target`], in a compartment with a place for the guest's kernel
    /// ([`Compartment::resting_with`]): a thread there may be in the kernel's page tables.
    Inside,
}

impl SyscallTrap {
    /// Whether the processor takes the instruction, and enters ring 0.
    fn enters(self) -> bool {
        self != SyscallTrap::Undefined
    }
}

/// Why a thread left its compartment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Exit {
    /// The code made a system call. Its number and arguments are in the thread's registers.
    Syscall,
    /// The code touched an address in a way the memory attached there does not allow, or where
    /// nothing is attached.
    Memory {
        address: u64,
        write: bool,
        execute: bool,
    },
    /// The processor raised an exception: a division by zero, an instruction it does not have,
    /// a breakpoint (the thread then stands behind it, as a handler finds it). The compartment
    /// has no handlers of its own, so every exception leaves it and the guest's kernel decides
    /// what the process gets for it.
    Fault { vector: u8 },
    /// The host asked the thread to stop running, with [`Compartment::stop`].
    Stopped,
    /// The kernel's code in the compartment left it in the middle of its work, by
    /// [`Doorway::out`]: all that is left to do is in the kernel's memory. The thread's processor
    /// has nothing more of it.
    Outside,
    /// The kernel's code reached for its memory from byte `from` on, and that piece
    /// ([`inside::PIECE`]) is not attached. Once it is, the thread goes on by being run again.
    KernelMemory { from: u64 },
    /// The host asked the thread to stop while it runs the kernel's code. The registers it has
    /// there are [`Thread::kernel_registers`], and it stands between two instructions: it goes on
    /// by being run again, or whoever has the kernel's memory goes on instead.
    KernelStopped,
    /// The processor raised an exception in the kernel's code. The registers it had are
    /// [`Thread::kernel_registers`].
    KernelFault { vector: u8, code: u32, address: u64 },
    /// The kernel's code in the compartment halted: the host is to wake what has this number there, and to
    /// run the thread again, which goes on behind that.
    Rings { number: u64 },
    /// The kernel's code in the compartment is done with a touch ([`Thread::hears_touches`]). The thread
    /// is at its own code again, and what the kernel wants changed in the process's memory for that
    /// is to be there before it is run.
    Touched,
    /// The same at the end of a call that changed the process's memory: the thread is at its own code,
    /// and the changes that the kernel queued are to hold before it is run.
    Changed,
    /// The compartment cannot run any further, for a reason the host's hypervisor gives as its
    /// own code: the processor's state is not one it can run, or the code did something a
    /// compartment has no answer to.
    Broken { reason: i32 },
}

/// Where the room for the process's memory ends: what every processor of this computer can
/// address, and no more than 4 TiB.
fn end() -> u64 {
    // Leaf 0x8000_0008 says in its low byte how many bits a physical address has.
    let bits = core::arch::x86_64::__cpuid(0x8000_0008).eax & 0xFF;
    1 << bits.clamp(36, 42)
}

/// One guest process's isolation compartment.
pub struct Compartment {
    host: HostCompartment,
    trap: SyscallTrap,
    layout: Layout,
    // A thread's extended state with nothing in it, as the hypervisor lays it out: the same for
    // every thread. Its header has the parts the hypervisor keeps.
    blank: OnceLock<Vec<u8>>,
    // The memory of the guest's kernel, in a compartment that has a place for it.
    kernel: Option<KernelMemory>,
}

impl Compartment {
    /// Whether this computer can make compartments at all: its hypervisor is on and gives
    /// programs the interface.
    pub fn available() -> bool {
        host::Partition::available()
    }

    /// An empty compartment whose threads leave it at a `syscall` the way `trap` says.
    ///
    /// A host process holds one compartment at a time: each guest process is a host process
    /// of its own. Windows refuses memory for a second one in the same process (measured on
    /// Windows 11 build 26300: the first attach fails with 0xC0370008).
    pub fn new(trap: SyscallTrap) -> Result<Self, Error> {
        Self::around(HostCompartment::new(trap, Ways::new(end()))?, trap, None)
    }

    /// As [`Compartment::new`], with the hypervisor's partition made only when a thread first
    /// needs it ([`Compartment::awake`]). Making one takes the host milliseconds, which another
    /// thread can spend while this one does what needs no partition.
    pub fn resting(trap: SyscallTrap) -> Result<Self, Error> {
        let host = HostCompartment::resting(trap, Ways::new(end()));
        Self::around(host, trap, None)
    }

    /// A compartment that rests ([`Compartment::resting`]), with a place in it for the memory of
    /// the guest's kernel and the page tables that lead there. None of that memory is attached yet, and the process's code
    /// never reaches any of it. `None` where the processor has too few addresses for both: the
    /// kernel's code then runs in the kernel's process alone.
    pub fn resting_with(kernel: Kernel) -> Result<Option<Self>, Error> {
        let Some(inside) = Inside::new(kernel, end()) else {
            return Ok(None);
        };
        let trap = SyscallTrap::Inside;
        let host = HostCompartment::resting(trap, Ways::new(inside.at()));
        Self::around(host, trap, Some(inside)).map(Some)
    }

    /// Where the memory of `kernel` begins in every compartment of this computer that has a place for
    /// it ([`Compartment::resting_with`]).
    pub fn place_for(kernel: Kernel) -> Result<Option<u64>, Error> {
        Ok(<Inside>::new(kernel, end()).map(|inside| inside.at()))
    }

    fn around(
        host: HostCompartment,
        trap: SyscallTrap,
        inside: Option<Inside>,
    ) -> Result<Self, Error> {
        // SAFETY: the fixed pages live as long as `tables`, which the drop order of the fields
        // releases after the compartment.
        unsafe {
            let tables = &mut host.ways().tables;
            let (at, len) = x86_64::TABLES;
            host.attach(at, tables.fixed(at), len as usize, true)?;
            let at = x86_64::ENTRY_PAGE;
            host.attach(at, tables.fixed(at), x86_64::PAGE as usize, false)?;
        }
        if let Some(inside) = &inside {
            let bytes = inside.tables();
            let mut pages = Pages::new(bytes.len());
            pages.bytes_mut().copy_from_slice(&bytes);
            // SAFETY: the compartment keeps the pages for longer than its host's part.
            unsafe { host.attach(inside::TOP, pages.start, pages.len(), true)? };
            let tables = &mut host.ways().tables;
            for (to, what) in Self::way_in(inside) {
                // SAFETY: both are within the fixed pages, which no thread uses yet.
                unsafe { tables.fixed(to).copy_from(what.as_ptr(), what.len()) };
            }
            // Kept with the fixed pages.
            tables.show_in(pages, inside::x86_64::shown(bytes.len()));
            // The table of the handlers and the handler, and the tables that lead there and to the slots.
            let (at, len) = x86_64::TABLES;
            host.on_way_to_handler(at, len, true);
            host.on_way_to_handler(x86_64::ENTRY_PAGE, x86_64::PAGE, false);
            host.on_way_to_handler(inside::TOP, bytes.len() as u64, true);
        }
        Ok(Compartment {
            host,
            trap,
            layout: Layout::of_this_processor(),
            blank: OnceLock::new(),
            kernel: inside.map(KernelMemory::new),
        })
    }

    /// What [`Compartment::around`] wrote into the fixed pages for the way of a thread to the kernel's code and
    /// back: where each part goes, and its bytes.
    fn way_in(inside: &Inside) -> Vec<(u64, Vec<u8>)> {
        let (at, code) = door::instructions(host::defences().way);
        let (segments_at, segments) = door::segments();
        let (gate_at, gate) = door::gate();
        let entry = inside::x86_64::slots_entry(inside.tables().len()).to_le_bytes();
        vec![
            (x86_64::ENTRY_PAGE + at as u64, code),
            (x86_64::ENTRY_PAGE + segments_at as u64, segments),
            (x86_64::ENTRY_PAGE + gate_at as u64, gate.to_vec()),
            (x86_64::RING0_TABLE + 8, entry.to_vec()),
        ]
    }

    /// Whether those bytes are there, and the entries that lead to them.
    fn way_is_whole(&self) -> bool {
        let Some(kernel) = &self.kernel else {
            return true;
        };
        let made = x86_64::fixed_pages();
        let entries = [x86_64::TOP_TABLE + 511 * 8, x86_64::RING0_TABLE]
            .map(|at| (at, made[at as usize..][..8].to_vec()));
        let tables = &mut self.host.ways().tables;
        (Self::way_in(&kernel.inside).into_iter().chain(entries)).all(|(at, bytes)| {
            let there = tables.fixed(at);
            // SAFETY: they are within the fixed pages, which are there as long as the tables.
            (0..bytes.len()).all(|byte| unsafe { there.add(byte).read_volatile() } == bytes[byte])
        })
    }

    /// Which entries of the kernel's page tables are not as they were made, with where each is in the
    /// compartment and what it says: the first few, and how many there are. Those that lead to the process's
    /// memory change with that, and are left out.
    fn tables_changed(&self) -> (usize, Vec<(u64, u64)>) {
        let Some(kernel) = &self.kernel else {
            return (0, Vec::new());
        };
        let made = kernel.inside.tables();
        let shown = inside::x86_64::shown(made.len());
        let shows = |at: usize| {
            (shown.first..shown.first + shown.parts as usize * 8).contains(&at)
                || (shown.last..shown.last + x86_64::PAGE as usize).contains(&at)
        };
        let tables = &self.host.ways().tables;
        let now = tables.kernels().unwrap_or_default();
        let changed: Vec<_> = (made.chunks_exact(8).zip(now.chunks_exact(8)).enumerate())
            .filter(|&(word, (made, now))| made != now && !shows(word * 8))
            .map(|(word, (_, now))| {
                let now = u64::from_le_bytes(now.try_into().expect("eight bytes"));
                (inside::TOP + word as u64 * 8, now)
            })
            .collect();
        (changed.len(), changed.into_iter().take(8).collect())
    }

    /// Attaches `len` bytes at `memory` as the kernel's own from byte `from` of its memory on, in
    /// whole pieces ([`inside::PIECE`]). They are the pages the kernel's process has, not a copy.
    /// What holds code or read-only data is given for reading alone.
    ///
    /// # Safety
    /// `memory` stays valid until it is detached ([`Compartment::detach_kernel`]) or the
    /// compartment is dropped. Code in the compartment reads and writes it at any time meanwhile.
    pub unsafe fn attach_kernel(
        &self,
        from: u64,
        memory: *mut u8,
        len: usize,
    ) -> Result<(), Error> {
        let kernel = self.kernel.as_ref().ok_or(NO_PLACE)?;
        // SAFETY: the caller's contract is this method's own.
        unsafe { kernel.attach(&self.host, from, memory, len) }
    }

    /// Attaches the piece from byte `from` of the kernel's memory, which this process has at `base`, and
    /// with it the addresses of the others near it that are data too. Of those the kernel's code reaches
    /// the ones that this process has memory at, from when it is there until it goes, with no other call:
    /// for the rest a thread leaves with [`Exit::KernelMemory`].
    ///
    /// The host's documentation says that the addresses are what is behind the compartment's memory, and
    /// not in so many words what becomes of memory that goes from them. Whoever relies on it finds out on
    /// the computer it runs on.
    ///
    /// # Safety
    /// The addresses of the kernel's memory from `base` on are reserved for it until the compartment is
    /// dropped: also while nothing is there, they are nobody else's. Code in the compartment reads and
    /// writes what is there at any time meanwhile.
    pub unsafe fn attach_kernel_around(&self, from: u64, base: *mut u8) -> Result<(), Error> {
        let kernel = self.kernel.as_ref().ok_or(NO_PLACE)?;
        // SAFETY: the caller's contract is this method's own.
        unsafe { kernel.attach_around(&self.host, from, base) }
    }

    /// Has the pages of the kernel's memory that the program is given ([`Attach::attach`]) be led to where
    /// that memory is in the compartment, with no place of their own there. This process has it from `base`
    /// on. A compartment without a place for the kernel does as before.
    ///
    /// # Safety
    /// The addresses of the kernel's memory from `base` on are reserved for it until the compartment is
    /// dropped: also while nothing is there, they are nobody else's.
    ///
    /// [`Attach::attach`]: dsx_memory::Attach::attach
    pub unsafe fn shares_kernel(&self, base: *mut u8) {
        if let Some(kernel) = &self.kernel {
            // SAFETY: the caller's contract is this method's own.
            unsafe { kernel.shares(base) };
        }
    }

    /// Counts at `visits` ([`dsx_memory::Changes::visits`]) who is in the compartment, for the kernel's code there.
    ///
    /// # Safety
    /// No thread runs its code now, and the words are there until this is called again or the compartment goes.
    #[cfg(windows)]
    pub unsafe fn count_visits(&self, visits: *const [std::sync::atomic::AtomicU64; 3]) {
        // SAFETY: the caller's contract is this method's own.
        unsafe { self.host.count_visits(visits) };
    }

    /// Has the hypervisor take up the pages of the kernel's memory that `pieces` name, before its code
    /// touches them: each piece by its first byte, with a bit for each page of it that is in memory, the
    /// first in the lowest. The first touch of a page costs about as much as taking up a whole piece. One
    /// that is not in memory must not be named, as it would come to be. A failure changes nothing.
    pub fn take_up_kernel(&self, pieces: &[(u64, u16)]) {
        if let Some(kernel) = &self.kernel {
            kernel.take_up(&self.host, pieces);
        }
    }

    /// Whether the compartment has a place for the kernel's memory
    /// ([`Compartment::resting_with`]).
    pub fn has_place_for_kernel(&self) -> bool {
        self.kernel.is_some()
    }

    /// Whether the piece of the kernel's memory from byte `from` on is attached, or its addresses are.
    pub fn has_kernel(&self, from: u64) -> bool {
        (self.kernel.as_ref()).is_some_and(|kernel| kernel.has(from))
    }

    /// Takes away what one [`Compartment::attach_kernel`] attached from byte `from` on.
    pub fn detach_kernel(&self, from: u64, len: usize) -> Result<(), Error> {
        let kernel = self.kernel.as_ref().ok_or(NO_PLACE)?;
        kernel.detach(&self.host, from, len)
    }

    /// What the kernel's memory costs this compartment now. `None` without a kernel inside.
    pub fn kernel_cost(&self) -> Option<Cost> {
        self.kernel.as_ref().map(|kernel| kernel.cost(&self.host))
    }

    /// Whether the kernel's memory has its place at `at` of the compartment.
    fn is_kernels(&self, at: u64) -> bool {
        (self.kernel.as_ref()).is_some_and(|kernel| kernel.inside.has(at))
    }

    /// Attaches `len` bytes of host memory at `guest`, for the code to use as `access` says.
    /// What was attached there is not any more.
    ///
    /// # Safety
    /// `memory` must be page aligned and stay valid until it is released
    /// ([`Compartment::release`]) or the compartment is dropped. Code in the compartment reads
    /// and writes it at any time while it is attached.
    pub unsafe fn attach(
        &self,
        guest: u64,
        memory: *mut u8,
        len: usize,
        access: Access,
    ) -> Result<(), Error> {
        let whole = Memory {
            base: memory,
            len: len as u64,
            write: true,
        };
        self.attach_part(guest, whole, 0, len as u64, access)?;
        self.settle()
    }

    /// Attaches the `len` bytes at `at` of `memory` at `guest`. What was attached there is not
    /// any more; a thread may reach it until [`Compartment::settle`].
    ///
    /// # Safety
    /// As [`Compartment::attach`], for the whole of `memory`.
    unsafe fn attach_part(
        &self,
        guest: u64,
        memory: Memory,
        at: u64,
        len: u64,
        access: Access,
    ) -> Result<(), Error> {
        let kernel = self.kernel.as_ref();
        if let Some(there) = kernel.and_then(|it| it.there(&self.host, memory, at, len)) {
            return self.host.attach_there(guest, there, len, access);
        }
        // SAFETY: the caller's contract is this method's own.
        unsafe { self.host.attach_part(guest, memory, at, len, access) }
    }

    /// Detaches what is attached in `len` bytes from `guest`.
    pub fn detach(&self, guest: u64, len: usize) -> Result<(), Error> {
        self.host.detach_part(guest, len as u64);
        self.settle()
    }

    /// Returns once no thread reaches what was detached or replaced before. One that runs its
    /// code is taken out for it, and goes on.
    fn settle(&self) -> Result<(), Error> {
        self.host.settle()
    }

    /// Lets go of host memory that nothing is attached from any more. It need not stay valid
    /// after this. The kernel's code in the compartment has it no more either, unless it came by
    /// [`Compartment::attach_kernel_around`]: this is the one place where a piece goes that both may have.
    pub fn release(&self, memory: Memory) -> Result<(), Error> {
        if let Some(kernel) = &self.kernel {
            kernel.let_go_of(&self.host, memory)?;
        }
        self.host.release(memory)
    }

    /// Gives the host back the page tables, once nothing is attached at any address of the process
    /// and what it was attached from is released. They are made again as something is attached.
    pub fn shed(&self) -> Result<(), Error> {
        self.host.shed()
    }

    /// Asks the thread in `place` (its [`Thread::place`]) to leave the compartment, from any
    /// host thread. If its code runs, [`Thread::run`] returns [`Exit::Stopped`] with the
    /// thread between two instructions, as it would stand before the next one. If the thread
    /// is outside the compartment, its next run returns that at once, so a stop is never
    /// lost; several asked before the thread is told count as one.
    ///
    /// A stop is for the thread that holds the place when it is asked. One asked of a thread
    /// that has ended is forgotten, and so is one for a place no thread ever held.
    pub fn stop(&self, place: usize) -> Result<(), Error> {
        self.host.stop(place)
    }

    /// What the thread in `place` was at, once its host thread was ended by somebody. Its registers stay
    /// in the compartment when that is gone.
    pub fn left_by(&self, place: usize) -> Result<LeftBy, Error> {
        let registers = self.host.left_running(place, &left_registers())?;
        Ok(match registers {
            None => LeftBy::Elsewhere,
            Some(registers) => words_of(&registers, 0, 0).map_or(LeftBy::OnTheWay, LeftBy::Code),
        })
    }

    /// The most threads a compartment has at a time. A guest process with more threads than
    /// this cannot give each of them a place of its own.
    pub const MAX_THREADS: usize = MAX_THREADS;

    /// Gives the host back what the hypervisor holds for the compartment and what the page
    /// tables have room for beside their entries, unless a thread used
    /// it within the last `quiet`. What is attached stays attached and every thread keeps its
    /// registers. The next thread that runs or is looked at has it all made again, which takes
    /// about 10 ms, so this is for a process that waits for long. Returns whether the
    /// compartment rests now and did not before.
    pub fn rest(&self, quiet: std::time::Duration) -> Result<bool, Error> {
        self.host.rest(quiet)
    }

    /// Rests although a thread used the compartment within the last `long`, when a handful of its virtual
    /// processors were not used for that long and none was within the last `still`. The hypervisor gives
    /// back their memory only with the partition, and the next one gets as many as are needed then. The
    /// thread that needs it first has it made, as after [`Compartment::rest`]. Returns whether the compartment
    /// rests now and did not before. Never where a processor answers only the host thread that made it: there
    /// each goes by itself.
    pub fn rest_with_many(
        &self,
        long: std::time::Duration,
        still: std::time::Duration,
    ) -> Result<bool, Error> {
        self.host.rest_with_many(long, still)
    }

    /// Gives the host back what the page tables have room for beside their entries, if the
    /// compartment still rests: attaching and detaching made that room again. One that a thread
    /// woke meanwhile is left as it is.
    pub fn fold(&self) {
        self.host.fold();
    }

    /// Keeps the compartment from resting until the result goes. One that rests is made again.
    pub fn awake(&self) -> Result<Awake<'_>, Error> {
        self.host.awake().map(Awake)
    }

    /// What the compartment takes of this process's memory.
    pub fn takes(&self) -> Takes {
        self.host.takes()
    }

    /// Whether the compartment rests ([`Compartment::rest`]).
    pub fn rests(&self) -> bool {
        self.host.rests()
    }

    /// Has the next settle take up no page that was attached until now, but leave each for the code's
    /// touch, to measure what taking them up saves.
    #[cfg(all(feature = "counts", target_arch = "x86_64"))]
    pub fn leave_to_touch(&self) {
        self.host.leave_to_touch();
    }

    /// What settling was made of since this was asked before.
    #[cfg(feature = "counts")]
    pub fn settling(&self) -> Settling {
        self.host.settling()
    }

    /// How many of the host's virtual processors the compartment has. Each holds memory of the
    /// host's, so there are as many as the threads whose code runs at once need, and not one
    /// for each thread.
    pub fn processors(&self) -> usize {
        self.host.processors()
    }

    /// A thread that starts at `entry` with its stack at `stack` and every other register its
    /// code sees at zero, the floating point and vector registers among them, whatever ran in
    /// its place before. It fails when the compartment already has
    /// [`Compartment::MAX_THREADS`].
    pub fn thread(&self, entry: u64, stack: u64) -> Result<Thread<'_>, Error> {
        self.seat()?.thread(entry, stack)
    }

    /// A place for a thread, which takes no processor and no partition: what a thread says of
    /// itself before its registers are set ([`Seat::thread`]). It fails when the compartment
    /// already has [`Compartment::MAX_THREADS`].
    pub fn seat(&self) -> Result<Seat<'_>, Error> {
        Ok(Seat {
            host: self.host.thread()?,
            compartment: self,
        })
    }

    fn ready<'a>(
        &'a self,
        host: HostThread<'a>,
        entry: u64,
        stack: u64,
    ) -> Result<Thread<'a>, Error> {
        let blank = self.blank(&host)?;
        let (_, held) = extended::header(blank).expect("an area has its header");
        // Where the kernel has a place each thread needs one: the processor writes there what a page
        // fault broke off, whether the thread's calls go to the kernel's code or not.
        let slot = match &self.kernel {
            Some(kernel) => Some(kernel.slot(&self.host, host.place())?),
            None => None,
        };
        let mut thread = Thread {
            host,
            compartment: self,
            features: held & extended::USER,
            trap: self.trap,
            in_target: false,
            stop_owed: false,
            debug_status: 0,
            slot,
            enters: false,
            stands: Default::default(),
            parked: Default::default(),
            returns: Default::default(),
            bases: Default::default(),
            gone: Default::default(),
            owed: Default::default(),
            taken_at: Default::default(),
            failed_by: Default::default(),
            missed: Default::default(),
            #[cfg(feature = "counts")]
            repeats: Default::default(),
        };
        thread.begin(entry, stack)?;
        Ok(thread)
    }

    /// A thread's area with nothing in it, as long as the hypervisor's own: that of `host`, the
    /// first thread, cleared. Every thread of the compartment has the same layout.
    fn blank(&self, host: &HostThread<'_>) -> Result<&[u8], Error> {
        if let Some(blank) = self.blank.get() {
            return Ok(blank);
        }
        let mut area = host.area()?;
        assert!(extended::clear(&mut area), "an area has its header");
        Ok(self.blank.get_or_init(|| area))
    }
}

/// A thread's place in its compartment, before the thread is put on a processor.
pub struct Seat<'a> {
    host: HostThread<'a>,
    compartment: &'a Compartment,
}

impl<'a> Seat<'a> {
    /// As [`Thread::place`].
    pub fn place(&self) -> usize {
        self.host.place()
    }

    /// The thread of this place, as [`Compartment::thread`] makes it. This puts it on a
    /// processor, which makes the compartment's partition if it rests.
    pub fn thread(self, entry: u64, stack: u64) -> Result<Thread<'a>, Error> {
        self.compartment.ready(self.host, entry, stack)
    }
}

/// A thread of a guest process, which runs in the process's compartment.
pub struct Thread<'a> {
    host: HostThread<'a>,
    compartment: &'a Compartment,
    // The parts of the extended state the thread's code may use: its XCR0.
    features: u64,
    trap: SyscallTrap,
    // The thread stands inside the system call target, in ring 0, with the caller's
    // instruction pointer in rcx and its flags in r11, as `syscall` left them.
    in_target: bool,
    // A stop took the thread out before the target's `hlt` did. The call was told first, and
    // the stop is told when the thread is run next.
    stop_owed: bool,
    // What the processor said of the thread's last debug exception, as the bits of DR6.
    debug_status: u64,
    // Its slot, where the compartment has a place for the kernel. The page it is in lives as long as the
    // compartment, and code in the compartment and the processor write to it too.
    slot: Option<*mut Slot>,
    // Whether its calls go to the kernel's code in the compartment.
    enters: bool,
    // Where its own code left it last and with which flags, as the hypervisor said it with the exit,
    // until something changes its registers: to ask for them costs a call of the hypervisor's.
    stands: std::cell::Cell<Option<(u64, u64)>>,
    // Where it was as it left behind a page fault, until it runs again or something changes its
    // registers: the processor has it in ring 0 then, and these are in its slot.
    parked: std::cell::Cell<Option<Parked>>,
    // The registers that it takes the way back with, until it runs or something changes them: the processor has
    // it behind a fault of the kernel's code, and these are on its kernel stack ([`Thread::goes_back`]).
    returns: std::cell::Cell<Option<[u64; x86_64::FRAME.len()]>>,
    // The bases of FS and GS that its own code has, as they were when it left the kernel's, until it runs.
    bases: std::cell::Cell<Option<[u64; 2]>>,
    // Whether it left the kernel's code by itself ([`Exit::Outside`]) and the processor has it behind that, until
    // it runs or is put elsewhere.
    gone: std::cell::Cell<bool>,
    // What a new thread is to have before anything of its processor's is used ([`Thread::settle`]): each call
    // of the hypervisor's takes as long for one register as for all, and a new thread is told of them in turns.
    owed: std::cell::RefCell<Option<Owed>>,
    // Where its own code was, and with which flags, as it was taken to the kernel's for an interrupt last.
    taken_at: std::cell::Cell<(u64, u64)>,
    // The number of the last exception of the kernel's code.
    failed_by: std::cell::Cell<u8>,
    // Where in the compartment it reached for what is not there, as it could go on no more.
    missed: std::cell::Cell<u64>,
    // What the instruction of its last touch repeats: see [`Thread::left_to_repeat`].
    #[cfg(feature = "counts")]
    repeats: std::cell::Cell<Option<Repeats>>,
}

/// All that a new thread is to have, whatever its processor has of another one.
struct Owed {
    /// Each register once.
    registers: Vec<(Reg, Value)>,
    /// Its extended state in the hypervisor's form, where it is not a blank one.
    area: Option<Vec<u8>>,
}

impl Owed {
    /// These are what the thread is to have of them.
    fn give(&mut self, registers: &[(Reg, Value)]) {
        for &(register, value) in registers {
            match self.registers.iter_mut().find(|(one, _)| *one == register) {
                Some((_, there)) => *there = value,
                None => self.registers.push((register, value)),
            }
        }
    }
}

/// What a thread's code had in the registers that the processor changes for a page fault.
#[derive(Debug, Clone, Copy)]
struct Parked {
    /// Whether it was the kernel's code.
    ring0: bool,
    /// Whether it is on the way back, in the kernel's page tables, and goes on to its own code by itself.
    leaving: bool,
    ip: u64,
    flags: u64,
    sp: u64,
}

impl Parked {
    /// All of them, as they are to be for that code to go on.
    fn registers(&self) -> [(Reg, Value); 5] {
        let segments = match self.ring0 {
            true => [x86_64::RING0_CODE, x86_64::RING0_DATA],
            false => x86_64::RING3,
        };
        [
            (Reg::Rip, Value::Word(self.ip)),
            (Reg::Rflags, Value::Word(self.flags)),
            (Reg::Rsp, Value::Word(self.sp)),
            (Reg::Cs, Value::Segment(segments[0])),
            (Reg::Ss, Value::Segment(segments[1])),
        ]
    }

    /// The value it has of `register`, where that is one of them.
    fn word(&self, register: Reg) -> Option<u64> {
        match register {
            Reg::Rip => Some(self.ip),
            Reg::Rflags => Some(self.flags),
            Reg::Rsp => Some(self.sp),
            _ => None,
        }
    }
}

/// Takes away what `cell` has, and what it had: `None` alone leaves the last value where it was.
fn wipes<T>(cell: &std::cell::Cell<Option<T>>, nothing: T) {
    cell.set(Some(nothing));
    std::hint::black_box(cell);
    cell.set(None);
}

/// What a `rep stos` or a `rep movs` does each time.
#[cfg(feature = "counts")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Repeats {
    copies: bool,
    bytes: u64,
}

/// What the instruction with these first bytes repeats. One of 2 bytes each time, which has another
/// prefix first, counts as none: nobody fills memory with it.
#[cfg(feature = "counts")]
fn repeats(instruction: [u8; 3]) -> Option<Repeats> {
    let (bytes, what) = match instruction {
        [0xF3, what @ (0xAA | 0xA4), _] => (1, what),
        [0xF3, what @ (0xAB | 0xA5), _] => (4, what),
        [0xF3, 0x48..=0x4F, what @ (0xAB | 0xA5)] => (8, what),
        [0xF3, 0x40..=0x4F, what @ (0xAA | 0xA4)] => (1, what),
        _ => return None,
    };
    Some(Repeats {
        copies: what < 0xAA,
        bytes,
    })
}

impl Thread<'_> {
    /// Has this thread and `other` have a processor each, as two that run at once do.
    #[cfg(all(test, windows, target_arch = "x86_64"))]
    pub(crate) fn sits_beside(&self, other: &Thread<'_>) {
        let used = self.host.sit().unwrap();
        drop((other.host.sit().unwrap(), used));
    }

    /// After [`Exit::Memory`] and [`Exit::Touched`]: how many bytes the instruction that touched is
    /// still to write, and whether it copies them, where it is one that repeats.
    #[cfg(feature = "counts")]
    pub fn left_to_repeat(&self) -> Result<Option<(bool, u64)>, Error> {
        let Some(it) = self.repeats.take() else {
            return Ok(None);
        };
        let times = self.get(&[Reg::Rcx])?[0];
        Ok(Some((it.copies, times.saturating_mul(it.bytes))))
    }

    /// The host's part of the thread, for this package's own tests of a hypervisor.
    #[cfg(test)]
    pub(crate) fn host(&self) -> &HostThread<'_> {
        self.settle().unwrap();
        &self.host
    }

    /// Where in its compartment the thread runs: a number below
    /// [`Compartment::MAX_THREADS`] that no other thread of the compartment has while this
    /// one exists. It is what [`Compartment::stop`] takes.
    pub fn place(&self) -> usize {
        self.host.place()
    }

    /// The thread is as a new one from here on, with nothing left of what it ran before: it starts
    /// at `entry` as [`Compartment::thread`] says. Its processor has that when it is next needed.
    pub fn begin(&mut self, entry: u64, stack: u64) -> Result<(), Error> {
        (self.in_target, self.stop_owed, self.debug_status) = (false, false, 0);
        // Nothing of where it was before counts any more.
        self.parked.set(None);
        self.stays();
        self.gone.set(false);
        self.stands.set(None);
        let mut start = x86_64::user_start(entry, stack, self.trap.enters(), self.features);
        if self.slot.is_some() {
            let segment = door::state_segment(self.slot_address());
            start.push((Reg::Tr, Value::Word(segment)));
        }
        if let (Some(slot), false) = (self.slot, self.enters) {
            // SAFETY: the slot is this thread's alone, and its code does not run.
            unsafe { slot.write_volatile(self.blank_slot()) };
        }
        // No breakpoint either: whatever the processor held is another thread's.
        let cleared: Vec<(Reg, Value)> = x86_64::FRAME
            .iter()
            .chain(&x86_64::DEBUG)
            .filter(|register| !start.iter().any(|(set, _)| set == *register))
            .map(|&register| {
                let value = if register == Reg::Dr7 {
                    x86_64::DR7_FIXED
                } else {
                    0
                };
                (register, Value::Word(value))
            })
            .collect();
        start.extend(cleared);
        self.owed.replace(Some(Owed {
            registers: start,
            area: None,
        }));
        self.arm()
    }

    /// Gives the processor what the thread is owed since it began.
    fn settle(&self) -> Result<(), Error> {
        let Some(owed) = self.owed.take() else {
            return Ok(());
        };
        // Before the area: they say which parts of it there are.
        self.host.set(&owed.registers)?;
        match &owed.area {
            Some(area) => self.give_area(area),
            None => self.give_area(self.compartment.blank(&self.host)?),
        }
    }

    /// Replaces the thread's extended state with one in the hypervisor's form.
    fn give_area(&self, area: &[u8]) -> Result<(), Error> {
        self.host.set_area(area).inspect_err(|_| {
            // What a hypervisor takes differs between processors, and the error alone does
            // not say which part of the area it refused.
            eprintln!(
                "the hypervisor refused a thread's extended state: {}",
                extended::described(area)
            );
        })
    }

    /// As [`Thread::begin`], for a thread that is another process's next: its calls leave the
    /// compartment again too ([`Thread::open`]), and nothing that only the kernel sees is left either.
    pub fn begin_anew(&mut self, entry: u64, stack: u64) -> Result<(), Error> {
        self.enters = false;
        // The way back is taken out of the slot first, which knows of these.
        self.stays();
        wipes(&self.returns, [0; x86_64::FRAME.len()]);
        wipes(&self.bases, [0; 2]);
        wipes(&self.stands, (0, 0));
        let nowhere = Parked {
            ring0: false,
            leaving: false,
            ip: 0,
            flags: 0,
            sp: 0,
        };
        wipes(&self.parked, nowhere);
        self.taken_at.set((0, 0));
        self.missed.set(0);
        #[cfg(feature = "counts")]
        self.repeats.set(None);
        (self.compartment.host).where_it_stands(host::Partition::others_code_comes);
        self.begin(entry, stack)?;
        self.set(&[
            (Reg::KernelGsBase, Value::Word(0)),
            (Reg::Dr6, Value::Word(x86_64::DR6_FIXED)),
        ])?;
        // What the program before it left on the processor goes now, and not when the next one runs.
        self.settle()
    }

    /// Nothing is left in the compartment of the threads that ended there, whatever processor they were on.
    /// This one began anew ([`Thread::begin_anew`]) and is the only one.
    #[cfg_attr(not(windows), allow(dead_code))]
    pub fn blanks_others(&self) -> Result<(), Error> {
        if let Some(kernel) = &self.compartment.kernel {
            kernel.blank_slots(self.place());
        }
        self.host.blanks_others()
    }

    /// From here on a `syscall` of the thread's code enters the kernel's own code in the
    /// compartment, as `door` says, and does not leave the compartment. The thread is in its own
    /// code. Everything `door` names is in the kernel's memory.
    ///
    /// Panics when the kernel has no place in the compartment, or when the stack is not aligned as
    /// its functions need.
    pub fn open(&mut self, door: Door) -> Result<(), Error> {
        assert!(self.compartment.kernel.is_some(), "a kernel is inside");
        assert_eq!(door.stack % 16, 8, "the kernel's functions need it");
        let slot = self.slot.expect("a thread has a slot there");
        let filled = Slot {
            kernel_tables: inside::TOP,
            user_tables: x86_64::TOP_TABLE,
            stack: door.stack,
            state: door.state,
            enter: door.enter,
            ..self.blank_slot()
        };
        // What the slot may still say of a fault goes into the registers first.
        if self.parked.get().is_some() {
            self.set(&[])?;
        }
        // SAFETY: the slot is this thread's alone, and its code does not run.
        unsafe { slot.write_volatile(filled) };
        const {
            assert!(
                std::mem::offset_of!(Slot, kernel_tables) + 8
                    == std::mem::offset_of!(Slot, user_tables)
            )
        };
        // SAFETY: a field of the slot, which is there as long as the compartment. The way in and out only
        // reads them, and nobody else writes them while the thread is there.
        unsafe {
            let tables = (&raw mut (*slot).kernel_tables).cast();
            (self.host).goes_by(std::ptr::NonNull::new_unchecked(tables));
        }
        self.enters = true;
        self.arm()
    }

    /// The slot of a thread whose calls do not go to the kernel's code.
    fn blank_slot(&self) -> Slot {
        let at = self.slot_address();
        Slot {
            cs: door::USER_CS,
            ss: door::USER_SS,
            here: at + door::HERE,
            ist: at + door::FRAME_END,
            ..Slot::default()
        }
    }

    /// Whether the kernel's code in the compartment hears of the thread's writes to pages that are not
    /// there, from its next run on. The thread does not leave for such a touch then: its run ends with
    /// [`Exit::Touched`] once that code is done with it. Without it, and for every other touch, the run
    /// ends with [`Exit::Memory`], as it always does for a thread whose calls do not go there.
    pub fn hears_touches(&mut self, hears: bool) {
        if let (Some(slot), true) = (self.slot, self.enters) {
            // SAFETY: the slot is there as long as the compartment, and the thread's code does not run.
            unsafe { (&raw mut (*slot).hears).write_volatile(hears.into()) };
        }
    }

    /// Gives the processor what the way into the kernel needs, if the thread has one.
    fn arm(&self) -> Result<(), Error> {
        if !self.enters {
            return Ok(());
        }
        // Nothing changes it but this.
        let cr4 = x86_64::CR4 | door::guards();
        self.set(&[
            (Reg::Lstar, Value::Word(Doorway::get().begin)),
            (Reg::Sfmask, Value::Word(door::FLAGS_OFF)),
            (Reg::Cr4, Value::Word(cr4)),
            (Reg::KernelGsBase, Value::Word(self.slot_address())),
        ])
    }

    /// Its slot, in a compartment that has a place for the kernel.
    #[cfg(all(test, windows, target_arch = "x86_64"))]
    pub(crate) fn slot_of_test(&self) -> *mut Slot {
        self.slot.expect("the compartment has a place for a kernel")
    }

    /// Where the thread's slot is for ring 0.
    fn slot_address(&self) -> u64 {
        door::SLOTS_BASE + self.place() as u64 * door::SLOT
    }

    /// The registers the kernel's code had when it left the compartment for
    /// [`Exit::KernelFault`], as the first words of what [`Doorway::out`] writes: in the order of
    /// [`x86_64::FRAME`] up to the flags.
    pub fn kernel_registers(&self) -> Result<Vec<u64>, Error> {
        self.get(&x86_64::FRAME[..=x86_64::FRAME_RFLAGS])
    }

    /// Where the kernel's work goes on for whoever has its memory, after the thread left it in the
    /// middle ([`Exit::KernelMemory`], [`Exit::KernelStopped`], [`Exit::KernelFault`]): its
    /// registers, the `address` and the error `code` of a fault, and the bases of FS and GS of the
    /// thread's own code. `None` when the thread stands on the way in or out, which only it can go.
    pub fn left_words(&self, address: u64, code: u64) -> Result<Option<[u64; LEFT_WORDS]>, Error> {
        // One call of the hypervisor's for them all: every call that leaves in the middle comes here.
        let registers = self.get(&left_registers())?;
        let Some(words) = words_of(&registers, address, code) else {
            #[cfg(feature = "counts")]
            eprint!(
                "the last ways of a thread that cannot leave, the oldest first:\n{}",
                host::trace::said()
            );
            return Ok(None);
        };
        self.bases
            .set(Some([registers[LEFT_OWN], registers[LEFT_OWN + 1]]));
        if let Some(slot) = self.slot {
            // What it was at is the kernel's process's from here on, a touch too, and so is what a call
            // changed.
            // SAFETY: the slot is there as long as the compartment, and the code does not run.
            unsafe {
                let asked = &raw mut (*slot).asked;
                let over = door::ASKED_TOUCH | door::ASKED_CHANGES;
                asked.write_volatile(asked.read_volatile() & !over);
            }
        }
        Ok(Some(words))
    }

    /// What there is to say of a thread that cannot leave ([`Thread::left_words`]): the last exception of the
    /// kernel's code, the processor's registers, what the thread's slot says, and whether the pages by which
    /// it comes and goes are as they were made, as this process has them. An exception in code that is as
    /// it was made says that the processor had something else there.
    pub fn stuck(&self) -> String {
        const WANTED: [Reg; 7] = [
            Reg::Rip,
            Reg::Rflags,
            Reg::Rsp,
            Reg::Cr3,
            Reg::GsBase,
            Reg::KernelGsBase,
            Reg::Tr,
        ];
        let registers = self.host.get(&WANTED);
        // SAFETY: the slot is there as long as the compartment, and the thread's code does not run.
        let slot = self.slot.map(|slot| unsafe { slot.read_volatile() });
        format!(
            "exception {}; rip, flags, rsp, cr3, gs, the other gs and tr: {registers:x?}; {slot:x?}; the \
             pages of the way in are as they were made: {}; entries of the kernel's page tables that are not: \
             {:x?}; the memory it missed last: {:#x}",
            self.failed_by.get(),
            self.compartment.way_is_whole(),
            self.compartment.tables_changed(),
            self.missed.get(),
        )
    }

    /// As [`Thread::run`], for a thread whose calls go to the kernel's code in the compartment.
    ///
    /// A stop on the way in or out is told where the thread's own code would go on, by its slot. One
    /// in the kernel's code is [`Exit::KernelStopped`]: that code may wait for what only an interrupt
    /// of its processor brings.
    fn run_inside(&mut self, slot: *mut Slot) -> Result<Exit, Error> {
        let way = Doorway::get();
        // SAFETY: the slot is there as long as the compartment. The thread's code does not run
        // while this looks.
        let asked = unsafe { &raw mut (*slot).asked };
        // SAFETY: as above.
        let took = || unsafe {
            let was = asked.read_volatile();
            asked.write_volatile(0);
            was
        };
        let took_stop = || took() & door::ASKED_STOP != 0;
        loop {
            match self.run_code()? {
                Left::Halted { at, .. } if at == way.left => {
                    self.leaves_by_itself(slot)?;
                    // A stop has the kernel's process look at everything, also at the touch.
                    match took() {
                        0 => {}
                        door::ASKED_CHANGES => return Ok(Exit::Changed),
                        asked if asked & door::ASKED_STOP == 0 => {
                            #[cfg(feature = "counts")]
                            {
                                // SAFETY: as above.
                                let ip = unsafe { (&raw const (*slot).ip).read_volatile() };
                                let code = self.compartment.host.code_at(ip);
                                self.repeats.set(code.and_then(repeats));
                            }
                            return Ok(Exit::Touched);
                        }
                        _ => return Ok(Exit::Stopped),
                    }
                }
                Left::Halted { at, .. } if at == way.gone => {
                    self.stop_owed = took_stop();
                    // SAFETY: as above.
                    let held = unsafe { slot.read_volatile() };
                    self.bases.set(Some([held.code, held.address]));
                    self.gone.set(true);
                    return Ok(Exit::Outside);
                }
                // The number is in the slot, and not in a register alone: to ask for one is a call of the
                // hypervisor's, and most of what wakes a sleeping thread comes this way.
                Left::Halted { at, ring0: true } if at < x86_64::RING0_BASE => {
                    // SAFETY: as above.
                    let number = unsafe { (&raw const (*slot).code).read_volatile() };
                    return Ok(Exit::Rings { number });
                }
                Left::Stopped { at, flags } => {
                    let table = self.get(&[Reg::Cr3])?[0];
                    if at < x86_64::RING0_BASE && table != inside::TOP {
                        self.stands.set(Some((at, flags)));
                        return Ok(Exit::Stopped);
                    }
                    if at == way.last {
                        // What `sysretq` would have done.
                        let frame = self.get(&[Reg::Rcx, Reg::R11])?;
                        let place = [
                            (Reg::Rip, Value::Word(frame[0])),
                            (Reg::Rflags, Value::Word(frame[1])),
                        ];
                        let registers: Vec<_> =
                            place.into_iter().chain(self.user_segments()).collect();
                        self.set(&registers)?;
                        return Ok(Exit::Stopped);
                    }
                    if at == way.last_whole {
                        // What `iretq` would have done.
                        let place = Self::own_place(slot).into_iter();
                        let registers: Vec<_> = place.chain(self.user_segments()).collect();
                        self.set(&registers)?;
                        return Ok(Exit::Stopped);
                    }
                    if at == way.parting || at == way.left {
                        // The `hlt` would have had this done, or it is about to do it itself. The stop has the kernel's process look
                        // at everything, also at what the way back was asked for.
                        self.finish_leaving(slot)?;
                        took();
                        return Ok(Exit::Stopped);
                    }
                    if at < x86_64::RING0_BASE {
                        return Ok(Exit::KernelStopped);
                    }
                    // SAFETY: as above.
                    unsafe { asked.write_volatile(asked.read_volatile() | door::ASKED_STOP) };
                    if way.is_leaving(at) {
                        // It may be past where it looks for that.
                        // SAFETY: as above.
                        let stack = unsafe { (&raw const (*slot).stack).read_volatile() };
                        self.set(&[
                            (Reg::Rip, Value::Word(way.leave)),
                            (Reg::Rsp, Value::Word(stack - door::REGISTERS_LEN)),
                            (Reg::Cr3, Value::Word(inside::TOP)),
                        ])?;
                    }
                }
                Left::Exception {
                    vector,
                    ring0: true,
                    code,
                    address,
                    ..
                } => {
                    self.failed_by.set(vector);
                    return Ok(Exit::KernelFault {
                        vector,
                        code,
                        address,
                    });
                }
                Left::Memory { at, ring0, .. } if ring0 && self.compartment.is_kernels(at) => {
                    let kernel = self.compartment.kernel.as_ref();
                    let from = kernel.and_then(|kernel| kernel.piece_at(at));
                    return Ok(Exit::KernelMemory {
                        from: from.expect("it is the kernel's"),
                    });
                }
                left => return self.told(left),
            }
        }
    }

    /// The thread left its own code for [`Exit::Stopped`], as an interrupt waits for the kernel's
    /// processor that runs it, and goes on in the kernel's code in the compartment, which takes the
    /// interrupt there. Its next run is that code's, and then its own code's. False, with nothing
    /// changed, for a thread whose calls do not go there.
    pub fn takes_interrupts(&mut self) -> Result<bool, Error> {
        let (Some(slot), true) = (self.slot, self.enters) else {
            return Ok(false);
        };
        // The first instructions of ring 0 put the stack pointer there themselves.
        let (ip, flags) = match self.stands.take() {
            Some(stands) => stands,
            None => {
                let was = self.get(&[Reg::Rip, Reg::Rflags])?;
                (was[0], was[1])
            }
        };
        self.taken_at.set((ip, flags));
        self.begins_interrupt(slot)?;
        Ok(true)
    }

    /// Has the thread begin with an interrupt in the kernel's code, from where [`Thread::taken_at`] says.
    fn begins_interrupt(&self, slot: *mut Slot) -> Result<(), Error> {
        let (ip, flags) = self.taken_at.get();
        // SAFETY: the slot is there as long as the compartment, and the thread's code does not run.
        unsafe {
            (&raw mut (*slot).ip).write_volatile(ip);
            (&raw mut (*slot).flags).write_volatile(flags);
            (&raw mut (*slot).address).write_volatile(0);
            (&raw mut (*slot).code).write_volatile(door::INTERRUPTED);
        }
        self.set(&[
            (Reg::Rip, Value::Word(Doorway::get().interrupt)),
            (Reg::Rflags, Value::Word(door::FLAGS_FIXED)),
            (Reg::Cs, Value::Segment(x86_64::RING0_CODE)),
            (Reg::Ss, Value::Segment(x86_64::RING0_DATA)),
        ])
    }

    /// Whether a page fault that the processor says ring 0's code made is one of the thread's own code from
    /// before it was taken there. The processor says in the error code which ring's access it was, and no
    /// access of ring 0's code is ring 3's: the two disagree only for an exception that the platform kept
    /// as the thread was stopped and gave the processor at its next run. The thread is then as if it had not
    /// come, and its own code makes the fault again when it goes on.
    ///
    /// On the way in from an interrupt the processor wrote over what the slot said of where the thread was,
    /// so that begins again: nothing of it had run. In the kernel's own code nothing is lost.
    fn came_late(&self, slot: *mut Slot) -> Result<bool, Error> {
        // SAFETY: the slot is there as long as the compartment, and the thread's code does not run.
        let held = unsafe { slot.read_volatile() };
        if held.code as u32 & door::FAULT_RING3 == 0 {
            return Ok(false);
        }
        #[cfg(feature = "counts")]
        eprint!(
            "a page fault of a program's came late, at {:#x} for {:#x} with error code {:#x}, and is \
             dropped; the thread's last ways, the oldest first:\n{}",
            held.ip,
            held.address,
            held.code,
            host::trace::said()
        );
        if held.ip == Doorway::get().interrupt {
            // The stack pointer is the thread's own there.
            self.park(slot, true);
            self.begins_interrupt(slot)?;
            return Ok(true);
        }
        Ok(held.ip < x86_64::RING0_BASE)
    }

    /// Takes the thread back to its own code as the way out of the kernel's left it in its slot.
    fn finish_leaving(&mut self, slot: *mut Slot) -> Result<(), Error> {
        // One call of the hypervisor's for them all: each has a cost of its own, and a program's
        // first touch of every new page ends here. GS is the thread's own again by then.
        let mut registers = vec![(Reg::Cr3, Value::Word(x86_64::TOP_TABLE))];
        registers.extend(Self::own_place(slot));
        registers.extend(self.user_segments());
        self.set(&registers)
    }

    /// The thread stands at the end of the way out of the kernel's code and goes on to its own by itself, as
    /// its slot says: what is asked of it until then is as its own code has it.
    fn leaves_by_itself(&mut self, slot: *mut Slot) -> Result<(), Error> {
        // SAFETY: the slot is there as long as the compartment, and the code does not run.
        let held = unsafe { slot.read_volatile() };
        // The processor would refuse such an address in ring 0. In ring 3 it is the code's own fault.
        if held.ip >= x86_64::USER_END {
            return self.finish_leaving(slot);
        }
        // Those that `iretq` finds in the slot are none but these, as the way out made them.
        let flags = held.flags & door::USER_FLAGS | door::FLAGS_FIXED;
        self.parked.set(Some(Parked {
            ring0: false,
            leaving: true,
            ip: held.ip,
            flags,
            sp: held.sp,
        }));
        self.stands.set(Some((held.ip, flags)));
        self.host.forgets_itself();
        Ok(())
    }

    /// As [`Thread::set_frame`], for a thread that left the kernel's code at a fault ([`Thread::left_words`])
    /// or by itself ([`Exit::Outside`]) and whose work there is over: it takes the way back itself, and the hypervisor is asked for nothing.
    /// `write` puts the words it is given at the address it is given, on the thread's kernel stack, and says
    /// whether it could. `false`, with the thread as it was, where it is not so.
    pub fn goes_back(
        &mut self,
        frame: &[u64; x86_64::FRAME.len()],
        write: impl FnOnce(u64, &[u64]) -> bool,
    ) -> bool {
        let Some(slot) = self.slot else {
            return false;
        };
        let behind = self.gone.get() || self.parked.get().is_some_and(|parked| parked.ring0);
        // The way back leaves the bases as they are.
        let bases = self
            .bases
            .get()
            .is_some_and(|bases| bases[..] == frame[LEFT_OWN..]);
        if !self.enters || !behind || !bases {
            return false;
        }
        // SAFETY: the slot is there as long as the compartment, and the code does not run.
        let stack = unsafe { (&raw const (*slot).stack).read_volatile() };
        if !write(stack - door::REGISTERS_LEN, &door::on_stack(frame)) {
            return false;
        }
        // SAFETY: as above.
        unsafe { (&raw mut (*slot).back).write_volatile(1) };
        self.parked.set(None);
        self.stands.set(None);
        self.returns.set(Some(*frame));
        self.host.forgets_itself();
        self.in_target = false;
        true
    }

    /// After [`Exit::Outside`], where nobody took the work over: the thread goes on with it in the compartment as
    /// it runs next, at the address on top of its stack. `false`, with nothing done, for one that did not leave so,
    /// or was put elsewhere since.
    ///
    /// A stop that came as it left is not told. Whoever stops a thread for an interrupt wrote that before, and
    /// the kernel's code that waited looks for it now.
    pub fn goes_on(&mut self) -> bool {
        let Some(slot) = self.slot.filter(|_| self.gone.get()) else {
            return false;
        };
        // SAFETY: the slot is there as long as the compartment, and the code does not run.
        unsafe { (&raw mut (*slot).back).write_volatile(door::GOES_ON) };
        self.stop_owed = false;
        true
    }

    /// The thread takes the way back no more by itself ([`Thread::goes_back`]). Returns what it had for that.
    fn stays(&self) -> Option<[u64; x86_64::FRAME.len()]> {
        let frame = self.returns.take()?;
        let slot = self.slot.expect("it has a way back");
        // SAFETY: the slot is there as long as the compartment, and the code does not run.
        unsafe { (&raw mut (*slot).back).write_volatile(0) };
        Some(frame)
    }

    /// Where the thread's slot says that its own code goes on, with the flags and the stack that are
    /// there.
    fn own_place(slot: *mut Slot) -> [(Reg, Value); 3] {
        // SAFETY: the slot is there as long as the compartment, and the code does not run.
        let slot = unsafe { slot.read_volatile() };
        // The code in the compartment may have written it since.
        let flags = slot.flags & door::USER_FLAGS | door::FLAGS_FIXED;
        [
            (Reg::Rip, Value::Word(slot.ip)),
            (Reg::Rflags, Value::Word(flags)),
            (Reg::Rsp, Value::Word(slot.sp)),
        ]
    }

    /// What has the thread in ring 3.
    fn user_segments(&self) -> impl Iterator<Item = (Reg, Value)> {
        x86_64::user_start(0, 0, self.trap.enters(), self.features)
            .into_iter()
            .filter(|(register, _)| matches!(register, Reg::Cs | Reg::Ss))
    }

    /// The code asked its kernel for the time. A program does that while the processor says nothing
    /// of its counter, as [`crate::counter`] describes: from its next run on it says it, if the
    /// host can tell. It is found out only now since it takes the host longer than most other parts
    /// of a process's start, and many programs never ask.
    pub fn wants_clock(&self) {
        self.host.wants_clock();
    }

    /// The kernel's code left the compartment in the middle of its work, to read the counter that the
    /// processor says nothing of. Once that happened often enough the processor says it, as after
    /// [`Thread::wants_clock`].
    pub fn misses_clock(&self) {
        self.host.misses_clock();
    }

    /// Runs the thread until it leaves the compartment, and says why it left.
    ///
    /// After [`Exit::Syscall`] the thread stands just behind the call: running it again
    /// continues the code, with whatever [`Thread::set`] put in its registers as the result.
    ///
    /// A stop can take the thread out inside the system call target, where it stands in
    /// ring 0 for two instructions. The thread is then where the call put it: behind the
    /// call, for [`Thread::frame`] and for the next run alike. If the target's first
    /// instruction had not run yet, the call itself is not told yet, so it is told first
    /// ([`Exit::Syscall`]) and the stop on the next run, before any more code runs.
    pub fn run(&mut self) -> Result<Exit, Error> {
        if self.stop_owed {
            self.stop_owed = false;
            return Ok(Exit::Stopped);
        }
        self.in_target = false;
        self.stands.set(None);
        if let (Some(slot), true) = (self.slot, self.enters) {
            return self.run_inside(slot);
        }
        let left = self.run_code()?;
        self.told(left)
    }

    /// What `left` is for the thread's kernel.
    fn told(&mut self, left: Left) -> Result<Exit, Error> {
        match left {
            Left::Halted { at, .. } if self.trap.enters() && at == x86_64::SYSCALL_RETURN => {
                self.in_target = true;
                Ok(Exit::Syscall)
            }
            Left::Halted { .. } => Ok(Exit::Fault { vector: 13 }),
            Left::Exception {
                vector: 6,
                at,
                instruction,
                ..
            } if self.trap == SyscallTrap::Undefined
                && instruction[..2] == x86_64::SYSCALL_INSTRUCTION =>
            {
                // The processor did not take the instruction, so the host does what it would
                // have done to the registers the kernel reads and steps over it. The resume
                // flag is the exception's, which the code never sees.
                let flags = self.get(&[Reg::Rflags])?[0] & !x86_64::RESUME_FLAG;
                let next = at + x86_64::SYSCALL_INSTRUCTION.len() as u64;
                self.set(&[
                    (Reg::Rcx, Value::Word(next)),
                    (Reg::R11, Value::Word(flags)),
                    (Reg::Rflags, Value::Word(flags)),
                    (Reg::Rip, Value::Word(next)),
                ])?;
                Ok(Exit::Syscall)
            }
            // A page fault: no entry for the address allows it. The error code says what the
            // code was doing.
            Left::Exception {
                vector: 14,
                at,
                flags,
                code,
                address,
                #[cfg(feature = "counts")]
                instruction,
                ..
            } => {
                self.stands.set(Some((at, flags)));
                #[cfg(feature = "counts")]
                self.repeats.set(repeats(instruction));
                Ok(Exit::Memory {
                    address,
                    write: code & 0x2 != 0,
                    execute: code & 0x10 != 0,
                })
            }
            // The hypervisor leaves the thread at a breakpoint's instruction, where running it
            // again would only meet it again. The processor puts a handler behind it.
            Left::Exception {
                vector: 3,
                at,
                instruction,
                ..
            } => {
                let length = if instruction[0] == x86_64::BREAKPOINT {
                    1
                } else {
                    2
                };
                self.set(&[(Reg::Rip, Value::Word(at + length))])?;
                Ok(Exit::Fault { vector: 3 })
            }
            // A debug exception: the hypervisor says why in DR6's form, which the thread's
            // kernel needs to tell a breakpoint from a step.
            Left::Exception {
                vector: 1, address, ..
            } => {
                self.debug_status = self.debug_cause(address)?;
                Ok(Exit::Fault { vector: 1 })
            }
            Left::Exception { vector, .. } => Ok(Exit::Fault { vector }),
            Left::Stopped { at, .. } if self.trap.enters() && at == x86_64::SYSCALL_RETURN => {
                self.in_target = true;
                Ok(Exit::Stopped)
            }
            Left::Stopped { at, .. } if self.trap.enters() && at == x86_64::SYSCALL_ENTRY => {
                // What the `hlt` would have done: the thread stands behind it.
                self.set(&[(Reg::Rip, Value::Word(x86_64::SYSCALL_RETURN))])?;
                self.in_target = true;
                self.stop_owed = true;
                Ok(Exit::Syscall)
            }
            Left::Stopped { .. } => Ok(Exit::Stopped),
            // The tables themselves are not there.
            Left::Memory { at, reason, .. } => {
                self.missed.set(at);
                Ok(Exit::Broken { reason })
            }
            Left::Broken { reason } => Ok(Exit::Broken { reason }),
        }
    }

    /// Runs the thread until it leaves for a reason the kernel can be told.
    ///
    /// Where the host has no memory for a page the code reached for, the kernel is to know
    /// which address of the process's that was. More than one may lead to the page, and AMD's
    /// processors do not say which the code used. So the instruction runs again with no entry
    /// that leads to the page, for which every processor says the address.
    fn run_code(&mut self) -> Result<Left, Error> {
        // Whether there are hidden entries, and what the slot said of touches before.
        let mut hid = None;
        self.settle()?;
        // It goes on from there, unless something changed its registers.
        self.parked.set(None);
        self.returns.set(None);
        self.bases.set(None);
        self.gone.set(false);
        let left = loop {
            let left = match self.host.run() {
                Ok(left) => self.at_fault(left),
                Err(error) => Err(error),
            };
            match left {
                Err(error) => break Err(error),
                Ok(None) => {}
                // A page of the program's may be the kernel's memory too ([`Compartment::shares_kernel`]).
                Ok(Some(Left::Memory { at, ring0, .. }))
                    if at >= x86_64::TABLES_END && !(ring0 && self.compartment.is_kernels(at)) =>
                {
                    // This one is for the host.
                    hid.get_or_insert(self.replace_hears(0));
                    self.compartment.host.hide(at)?;
                }
                Ok(Some(left)) => break Ok(left),
            }
        };
        if let Some(heard) = hid {
            self.replace_hears(heard);
            self.compartment.host.show_all();
        }
        left
    }

    /// Has the slot say `hears` ([`Slot::hears`]), and returns what it said.
    fn replace_hears(&self, hears: u32) -> u32 {
        let Some(slot) = self.slot else {
            return 0;
        };
        // SAFETY: the slot is there as long as the compartment, and the thread's code does not run.
        unsafe {
            let there = &raw mut (*slot).hears;
            let was = there.read_volatile();
            there.write_volatile(hears);
            was
        }
    }

    /// What `left` is where the compartment has a handler for page faults: one that it leaves to the host
    /// is as if it had left the compartment itself. `None` for a stop on the way there, which the slot
    /// says from then on: the thread is to go on.
    pub(crate) fn at_fault(&mut self, left: Left) -> Result<Option<Left>, Error> {
        let Some(slot) = self.slot else {
            return Ok(Some(left));
        };
        let way = Doorway::get();
        // SAFETY: the slot is there as long as the compartment, and the thread's code does not run.
        let asked = unsafe { &raw mut (*slot).asked };
        Ok(match left {
            // The next run may be on another processor, which does not know the address. So the fault is
            // taken back, and comes again as the instruction does.
            Left::Stopped { at, .. } if (way.fault..way.heard).contains(&at) => {
                // SAFETY: as above.
                let held = unsafe { slot.read_volatile() };
                self.park(slot, held.cs & 3 == 0);
                let rax = [(Reg::Rax, Value::Word(held.address))];
                self.set(if at == way.seen { &rax } else { &[] })?;
                if held.cs & 3 == 0 {
                    // One that came late has the way in begin again, and there is nothing else to undo.
                    self.came_late(slot)?;
                }
                Some(Left::Stopped {
                    at: held.ip,
                    flags: held.flags,
                })
            }
            Left::Halted { at, .. } if at == way.failed && self.came_late(slot)? => None,
            Left::Halted { at, .. } if at == way.told || at == way.failed => {
                let ring0 = at == way.failed;
                let held = self.park(slot, ring0);
                // SAFETY: as above.
                let said = unsafe { asked.read_volatile() };
                if !ring0 && said & door::ASKED_STOP != 0 {
                    // SAFETY: as above.
                    unsafe { asked.write_volatile(said & !door::ASKED_STOP) };
                    self.stop_owed = true;
                }
                Some(Left::Exception {
                    vector: door::PAGE_FAULT,
                    at: held.ip,
                    flags: held.flags,
                    ring0,
                    #[cfg(feature = "counts")]
                    instruction: self.compartment.host.code_at(held.ip).unwrap_or_default(),
                    #[cfg(not(feature = "counts"))]
                    instruction: [0; 3],
                    code: held.code as u32,
                    address: held.address,
                })
            }
            // Only its own code is left to go on.
            Left::Stopped { at, .. } if way.is_told(at) => {
                let held = self.park(slot, false);
                Some(Left::Stopped {
                    at: held.ip,
                    flags: held.flags,
                })
            }
            Left::Stopped { at, .. } if way.is_faulting(at) => {
                // SAFETY: as above.
                unsafe { asked.write_volatile(asked.read_volatile() | door::ASKED_STOP) };
                None
            }
            left => {
                #[cfg(feature = "counts")]
                self.say_refused(slot, &left);
                Some(left)
            }
        })
    }

    /// Says what an instruction of the way in or out had when the processor refused it, for a build that
    /// counts: that is no fault of the thread's own code, and only the slot tells what it was given.
    #[cfg(feature = "counts")]
    fn say_refused(&self, slot: *mut Slot, left: &Left) {
        let way = Doorway::get();
        let Left::Exception {
            vector,
            at,
            flags,
            ring0,
            code,
            address,
            ..
        } = *left
        else {
            return;
        };
        if !(way.out..way.end).contains(&at) {
            return;
        }
        // SAFETY: the slot is there as long as the compartment, and the thread's code does not run.
        let held = unsafe { slot.read_volatile() };
        let tables = self.get(&[Reg::Cr3]);
        eprintln!(
            "the way in or out was refused at {:#x} of its code, exception {vector:#x} ({code:#x}, {address:#x}), \
             ring 0 {ring0}, flags {flags:#x}: place {}, \
             enters {}, tables {tables:x?}, {held:x?}",
            at - way.out,
            self.place(),
            self.enters,
        );
    }

    /// The thread stands behind a page fault, whose place is in the slot. Returns what that says.
    fn park(&self, slot: *mut Slot, ring0: bool) -> Slot {
        // SAFETY: the slot is there as long as the compartment, and the thread's code does not run.
        let held = unsafe { slot.read_volatile() };
        self.parked.set(Some(Parked {
            ring0,
            leaving: false,
            ip: held.ip,
            flags: held.flags,
            sp: held.sp,
        }));
        held
    }

    /// How often the code left the compartment since this was asked before, for something that is
    /// answered here and that [`Thread::run`] does not tell.
    #[cfg(feature = "counts")]
    pub fn left_for_host(&self) -> u64 {
        self.host.left_for_host()
    }

    /// How often since this was asked before the code had to ask its kernel for the time, how often
    /// it was then told how the processor's counter goes with the host's, and how often that could not be
    /// told.
    #[cfg(feature = "counts")]
    pub fn clock_asked(&self) -> [u64; 3] {
        self.host.clock_asked()
    }

    /// What the hypervisor counted for the processors that the thread ran on since this was asked before, in
    /// nanoseconds: how long they ran, how much of that was the hypervisor's own code, how often code touched a
    /// page that the hypervisor had yet to take up, and how long that took. All 0 where it counts nothing.
    #[cfg(feature = "counts")]
    pub fn hypervisor_counted(&self) -> [u64; 4] {
        self.host.hypervisor_counted()
    }

    /// How many runs that is of, since this was asked before.
    #[cfg(feature = "counts")]
    pub fn runs_looked(&self) -> u64 {
        self.host.runs_looked()
    }

    /// The values of `registers`, in their order.
    pub fn get(&self, registers: &[Reg]) -> Result<Vec<u64>, Error> {
        self.settle()?;
        let mut values = self.host.get(registers)?;
        if let Some(parked) = self.parked.get() {
            for (value, &register) in values.iter_mut().zip(registers) {
                *value = parked.word(register).unwrap_or(*value);
            }
        }
        if let Some(frame) = self.returns.get() {
            for (value, register) in values.iter_mut().zip(registers) {
                if let Some(at) = x86_64::FRAME.iter().position(|one| one == register) {
                    *value = frame[at];
                }
            }
        }
        Ok(values)
    }

    /// Sets each register to its value.
    pub fn set(&self, registers: &[(Reg, Value)]) -> Result<(), Error> {
        if let Some(owed) = self.owed.borrow_mut().as_mut() {
            owed.give(registers);
            return Ok(());
        }
        self.stands.set(None);
        // The processor's own are of the way that the fault took, or of the way back: what is not set here is as
        // the thread has it.
        let mut others = Vec::new();
        if let Some(parked) = self.parked.take() {
            others.extend(parked.registers());
            if parked.leaving {
                others.push((Reg::Cr3, Value::Word(x86_64::TOP_TABLE)));
            }
        }
        if let Some(frame) = self.stays() {
            others.extend(self.whole(&frame));
        }
        let elsewhere =
            |registers: &[(Reg, Value)]| registers.iter().any(|(set, _)| *set == Reg::Rip);
        if (elsewhere(registers) || elsewhere(&others)) && self.gone.replace(false) {
            if let Some(slot) = self.slot {
                // SAFETY: the slot is there as long as the compartment, and the code does not run.
                unsafe { (&raw mut (*slot).back).write_volatile(0) };
            }
        }
        if others.is_empty() {
            return self.host.set(registers);
        }
        let mut all = registers.to_vec();
        all.extend(
            (others.into_iter())
                .filter(|(register, _)| !registers.iter().any(|(set, _)| set == register)),
        );
        self.host.set(&all)
    }

    /// What the processor said of the thread's last debug exception ([`Exit::Fault`] with
    /// vector 1), as the bits of DR6 among [`x86_64::DR6_CAUSES`]: B0 to B3 for the breakpoint
    /// the code met, BS for one instruction run with the trap flag.
    pub fn debug_status(&self) -> u64 {
        self.debug_status
    }

    /// Gives the thread the debug registers DR0 to DR3 and DR7, in the order of
    /// [`x86_64::DEBUG`], from its next run on. `false`, with the thread as it was, when they are
    /// not ones a thread of a process may have: an address outside the process's, or a bit of
    /// DR7 that is not a breakpoint's.
    pub fn set_debug(&self, registers: [u64; 5]) -> Result<bool, Error> {
        let [addresses @ .., control] = registers;
        if addresses.iter().any(|&at| at >= x86_64::USER_END) || control & !DR7_ALLOWED != 0 {
            return Ok(false);
        }
        let [dr0, dr1, dr2, dr3] = addresses;
        let words = [dr0, dr1, dr2, dr3, control | x86_64::DR7_FIXED];
        let values: Vec<(Reg, Value)> = x86_64::DEBUG
            .iter()
            .zip(words)
            .map(|(&register, value)| (register, Value::Word(value)))
            .collect();
        self.set(&values)?;
        Ok(true)
    }

    /// Why the debug exception came, from what the hypervisor said of it. A hypervisor that
    /// said nothing has it in DR6 itself, which is then made ready for the next one.
    fn debug_cause(&self, said: u64) -> Result<u64, Error> {
        if said & x86_64::DR6_CAUSES != 0 {
            return Ok(said & x86_64::DR6_CAUSES);
        }
        let status = self.get(&[Reg::Dr6])?[0];
        self.set(&[(Reg::Dr6, Value::Word(x86_64::DR6_FIXED))])?;
        Ok(status & x86_64::DR6_CAUSES)
    }

    /// The parts of the extended state the thread's code may use, as the bits of XCR0: the
    /// ones among [`extended::USER`] that the host's hypervisor keeps for a thread.
    pub fn features(&self) -> u64 {
        self.features
    }

    /// The thread's extended state: its floating point and vector registers, as an XSAVE area
    /// in the standard form with the parts [`Thread::features`] names. It is what the kernel
    /// puts in a signal's frame and shows a debugger.
    pub fn extended(&self) -> Result<Vec<u8>, Error> {
        self.settle()?;
        let area = self.host.area()?;
        Ok(self
            .compartment
            .layout
            .to_standard(&area, self.features)
            .expect("the hypervisor's area is a whole compacted one"))
    }

    /// Replaces the thread's extended state with a standard XSAVE area, as when a signal's
    /// handler returns. A part the area says holds no values becomes what a processor starts
    /// with.
    ///
    /// `false`, with the thread as it was, when the area is not one the thread can take. The
    /// area comes from the guest process's own memory, so that is the process's error and not
    /// the host's: the area is too short, it names a part outside [`Thread::features`], or it
    /// sets a bit of MXCSR the processor does not know.
    pub fn set_extended(&self, standard: &[u8]) -> Result<bool, Error> {
        // Every part that user code can name is replaced, and it cannot have changed another since the
        // thread was made ready. So nothing of what the thread has now is needed: the hypervisor is
        // not asked for it, which takes as long as giving it the new one.
        let mut area = (self.compartment.blank.get())
            .expect("every thread is made ready with a blank area")
            .clone();
        // The processor's own word for the bits of MXCSR it knows, beside MXCSR.
        let mxcsr_mask = u32::from_le_bytes(area[28..32].try_into().expect("four bytes"));
        if !self
            .compartment
            .layout
            .into_compacted(standard, self.features, mxcsr_mask, &mut area)
        {
            return Ok(false);
        }
        if let Some(owed) = self.owed.borrow_mut().as_mut() {
            owed.area = Some(area);
            return Ok(true);
        }
        self.give_area(&area)?;
        Ok(true)
    }

    /// The thread's frame: the registers its code sees, in the order of [`x86_64::FRAME`], as
    /// they are for the code at the point it left the compartment.
    pub fn frame(&self) -> Result<[u64; x86_64::FRAME.len()], Error> {
        let mut frame = [0; x86_64::FRAME.len()];
        frame.copy_from_slice(&self.get(&x86_64::FRAME)?);
        if self.in_target {
            // `syscall` moved the caller's instruction pointer to rcx and its flags to r11.
            frame[x86_64::FRAME_RIP] = frame[1];
            frame[x86_64::FRAME_RFLAGS] = frame[11];
        }
        Ok(frame)
    }

    /// Makes the thread continue in user code with exactly this frame, wherever it stands.
    /// This is how the kernel starts a thread, returns from a signal handler, or resumes a
    /// thread with registers that a plain return from a system call cannot give (`sysretq`
    /// always overwrites rcx and r11).
    pub fn set_frame(&mut self, frame: &[u64; x86_64::FRAME.len()]) -> Result<(), Error> {
        let registers = self.whole(frame);
        self.set(&registers)?;
        self.in_target = false;
        Ok(())
    }

    /// Every register that is to be set for the thread to go on in user code with `frame`.
    fn whole(&self, frame: &[u64; x86_64::FRAME.len()]) -> Vec<(Reg, Value)> {
        let mut registers: Vec<(Reg, Value)> = x86_64::FRAME
            .iter()
            .zip(frame)
            .map(|(&register, &value)| (register, Value::Word(value)))
            .collect();
        // The thread may stand in the target, in ring 0: the user selectors take it out.
        registers.extend(
            x86_64::user_start(0, 0, self.trap.enters(), self.features)
                .into_iter()
                .filter(|(register, _)| matches!(register, Reg::Cs | Reg::Ss)),
        );
        if self.enters {
            // It may stand in the kernel's code, in its page tables and with its GS.
            registers.push((Reg::Cr3, Value::Word(x86_64::TOP_TABLE)));
            registers.push((Reg::KernelGsBase, Value::Word(self.slot_address())));
        }
        registers
    }
}

impl dsx_memory::Attach for Compartment {
    type Error = Error;

    unsafe fn attach(
        &self,
        guest: u64,
        memory: Memory,
        at: u64,
        len: u64,
        access: Access,
    ) -> Result<(), Error> {
        // SAFETY: the caller's contract is this method's own.
        unsafe { self.attach_part(guest, memory, at, len, access) }
    }

    fn detach(&self, guest: u64, len: u64) -> Result<(), Error> {
        self.host.detach_all_of(guest, len);
        Ok(())
    }

    fn settle(&self) -> Result<(), Error> {
        Compartment::settle(self)
    }

    fn settle_after(&self, asked: &dyn Fn()) -> Result<(), Error> {
        self.host.settle_after(asked)
    }

    fn noted(&self, guest: u64, len: u64) {
        self.host.noted(guest, len);
    }

    fn taken(&self, guest: u64, len: u64) {
        self.host.taken(guest, len);
    }

    fn tidy(&self) {
        self.host.tidy();
    }

    fn has_room(&self, guest: u64, fill: bool) {
        self.host.has_room(guest, fill);
    }

    fn release(&self, memory: Memory) -> Result<(), Error> {
        Compartment::release(self, memory)
    }

    fn empties(&self, memory: Memory) -> Result<(), Error> {
        self.host.empties(memory)
    }
}
