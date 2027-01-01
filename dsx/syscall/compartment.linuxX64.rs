//! The compartment of a guest process on a Linux host with an x86-64 processor, as KVM holds it.
//!
//! The guests whose kernel is Linux need none there: the host's own kernel carries out what theirs
//! allowed ([`crate::pass`]). A guest whose kernel is another one does, since only a compartment lets
//! that kernel run with the rights it was built for. So this is built with the feature
//! `compartment-on-linux` alone, which such a guest's programs turn on.
//!
//! The guest's kernel lies in the compartment itself, writes the page tables, and says where a thread
//! goes on. What `partition` does for the other hosts (tables for a kernel that sends its changes from
//! another process, and threads that take turns on fewer processors) is that kernel's own work here:
//! the compartment has its memory in one piece, and one processor of the guest.
//!
//! KVM answers the calls on a virtual processor for whoever has the memory that its machine was made
//! in, whichever process or thread that is. And every end of a run leaves the registers in a page that
//! whoever has the processor's file can map, also when it was a signal that ended the process. So a
//! run that broke off in the kernel's code can be finished by another process
//! (`dsx/process/stand_in.linuxX64.rs`).

use crate::x86_64::{user_start, Reg, Segment as Loaded, Value};
use std::io::{Error, Result};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};

pub(crate) const CHECK_EXTENSION: u64 = 0xAE03;
pub(crate) const CREATE_VM: u64 = 0xAE01;
pub(crate) const GET_VCPU_MMAP_SIZE: u64 = 0xAE04;
const GET_SUPPORTED_CPUID: u64 = 0xC008_AE05;
pub(crate) const CREATE_VCPU: u64 = 0xAE41;
pub(crate) const SET_USER_MEMORY_REGION: u64 = 0x4020_AE46;
const SET_TSS_ADDR: u64 = 0xAE47;
pub(crate) const RUN: u64 = 0xAE80;
pub(crate) const GET_SREGS: u64 = 0x8138_AE83;
const SET_MSRS: u64 = 0x4008_AE89;
pub(crate) const SET_CPUID2: u64 = 0x4008_AE90;
pub(crate) const GET_TSC_KHZ: u64 = 0xAEA3;

const CAP_SYNC_REGS: u64 = 74;
const CAP_LEAVE_AT_ONCE: u64 = 136;
/// The registers, the system registers and the events KVM can leave in the shared page.
const SYNC_ALL: u64 = 7;

pub(crate) const EXIT_IO: u32 = 2;
pub(crate) const EXIT_HLT: u32 = 5;
pub const EXIT_SHUTDOWN: u32 = 8;

const MSR_STAR: u32 = 0xC000_0081;
const MSR_LSTAR: u32 = 0xC000_0082;
const MSR_SFMASK: u32 = 0xC000_0084;
pub(crate) const MSR_KERNEL_GS_BASE: u32 = 0xC000_0102;

#[repr(C)]
#[derive(Clone, Copy, Default, Debug)]
pub struct Regs {
    pub rax: u64,
    pub rbx: u64,
    pub rcx: u64,
    pub rdx: u64,
    pub rsi: u64,
    pub rdi: u64,
    pub rsp: u64,
    pub rbp: u64,
    pub r: [u64; 8],
    pub rip: u64,
    pub rflags: u64,
}

#[repr(C)]
#[derive(Clone, Copy, Default, Debug)]
pub struct Segment {
    pub base: u64,
    limit: u32,
    pub selector: u16,
    kind: u8,
    present: u8,
    pub dpl: u8,
    db: u8,
    s: u8,
    l: u8,
    g: u8,
    avl: u8,
    unusable: u8,
    padding: u8,
}

impl Segment {
    /// The task whose stack a fault goes to: its selector, its address and its last byte.
    pub(crate) fn task(selector: u16, base: u64, limit: u32) -> Self {
        Self {
            base,
            limit,
            selector,
            kind: 11,
            present: 1,
            ..Self::default()
        }
    }
}

impl Segment {
    /// A table of a program's own segments that has none.
    fn no_table() -> Self {
        Self {
            kind: 2,
            present: 1,
            ..Self::default()
        }
    }
}

impl From<Loaded> for Segment {
    fn from(from: Loaded) -> Self {
        let bit = |at: u32| ((from.attributes >> at) & 1) as u8;
        Self {
            base: 0,
            limit: u32::MAX,
            selector: from.selector,
            kind: (from.attributes & 15) as u8,
            present: bit(7),
            dpl: ((from.attributes >> 5) & 3) as u8,
            db: bit(14),
            s: bit(4),
            l: bit(13),
            g: bit(15),
            avl: bit(12),
            ..Self::default()
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Default, Debug)]
pub struct Table {
    pub base: u64,
    limit: u16,
    padding: [u16; 3],
}

#[repr(C)]
#[derive(Clone, Copy, Default, Debug)]
pub struct Sregs {
    pub cs: Segment,
    pub(crate) ds: Segment,
    pub(crate) es: Segment,
    pub(crate) fs: Segment,
    pub gs: Segment,
    pub(crate) ss: Segment,
    pub tr: Segment,
    ldt: Segment,
    pub gdt: Table,
    pub idt: Table,
    pub(crate) cr0: u64,
    pub cr2: u64,
    pub cr3: u64,
    pub(crate) cr4: u64,
    cr8: u64,
    pub(crate) efer: u64,
    apic_base: u64,
    interrupts: [u64; 4],
}

impl Table {
    /// The one at `base` whose last byte is `limit`.
    pub(crate) fn new(base: u64, limit: u16) -> Self {
        Self {
            base,
            limit,
            padding: [0; 3],
        }
    }
}

/// Where the guest's processor finds what it needs to tell of a fault.
#[derive(Clone, Copy)]
pub struct Faults {
    pub segments: u64,
    pub gates: u64,
    pub task: u64,
}

/// `struct kvm_vcpu_events`: what was about to be told to the thread. It is only carried.
pub type Events = [u64; 8];

/// What KVM leaves in the shared page when a run ends.
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct State {
    pub regs: Regs,
    pub sregs: Sregs,
    pub events: Events,
}

impl State {
    /// Whether the thread was in the kernel's code.
    pub fn in_kernel(&self) -> bool {
        // A processor's privilege is that of its stack segment. AMD's keep no other.
        self.sregs.ss.dpl == 0
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct Msr {
    index: u32,
    reserved: u32,
    data: u64,
}

impl Msr {
    pub(crate) fn new(index: u32, data: u64) -> Self {
        Self {
            index,
            reserved: 0,
            data,
        }
    }
}

#[repr(C)]
struct Msrs<const N: usize> {
    count: u32,
    pad: u32,
    entries: [Msr; N],
}

#[repr(C)]
pub(crate) struct Slot {
    pub slot: u32,
    pub flags: u32,
    pub at: u64,
    pub len: u64,
    pub host: u64,
}

const _: () = {
    assert!(size_of::<Regs>() == 144);
    assert!(size_of::<Sregs>() == 312);
    assert!(size_of::<State>() == 144 + 312 + 64);
    assert!(size_of::<Slot>() == 32);
    assert!(size_of::<Msr>() == 16);
};

// Where the fields of `struct kvm_run` are.
const LEAVE_AT_ONCE: usize = 1;
const EXIT_REASON: usize = 8;
const VALID_REGS: usize = 288;
const DIRTY_REGS: usize = 296;
const STATE: usize = 304;

/// The page KVM shares with whoever maps the file of a virtual processor.
#[derive(Clone, Copy)]
pub(crate) struct Page(*mut u8);

impl Page {
    pub(crate) fn map(vcpu: RawFd, len: usize) -> Result<Self> {
        // SAFETY: a new mapping anywhere the host chooses.
        let at = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                len,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED,
                vcpu,
                0,
            )
        };
        if at == libc::MAP_FAILED {
            return Err(Error::last_os_error());
        }
        Ok(Self(at.cast()))
    }

    /// # Safety
    ///
    /// Nobody uses the page afterwards, and it is `len` bytes long, as it was mapped.
    pub(crate) unsafe fn unmap(self, len: usize) {
        // SAFETY: the caller's contract.
        unsafe { libc::munmap(self.0.cast(), len) };
    }

    /// The bytes at `at` of the page, which the caller knows to be in it.
    pub(crate) fn read(self, at: usize, into: &mut [u8]) {
        for (index, byte) in into.iter_mut().enumerate() {
            // SAFETY: a byte of the page.
            *byte = unsafe { self.0.add(at + index).read_volatile() };
        }
    }

    pub(crate) fn bytes<const N: usize>(self, at: usize) -> [u8; N] {
        let mut bytes = [0; N];
        self.read(at, &mut bytes);
        bytes
    }

    pub(crate) fn write(self, at: usize, from: &[u8]) {
        for (index, byte) in from.iter().enumerate() {
            // SAFETY: a byte of the page.
            unsafe { self.0.add(at + index).write_volatile(*byte) };
        }
    }

    /// Writes `len` zeros.
    pub(crate) fn fill(self, at: usize, len: usize) {
        self.write(at, &vec![0; len]);
    }

    pub(crate) fn exit_reason(self) -> u32 {
        // SAFETY: a field of the page.
        unsafe { self.0.add(EXIT_REASON).cast::<u32>().read_volatile() }
    }

    /// Has the next run end as with a signal before it begins, or not.
    fn leave_at_once(self, leave: bool) {
        // SAFETY: a field of the page.
        unsafe { self.0.add(LEAVE_AT_ONCE).write_volatile(leave.into()) };
    }

    pub(crate) fn state(self) -> State {
        // SAFETY: a field of the page, plain numbers.
        unsafe { self.0.add(STATE).cast::<State>().read_volatile() }
    }

    /// Has every end of a run leave the registers here.
    pub(crate) fn keep(self) {
        // SAFETY: a field of the page.
        unsafe {
            self.0
                .add(VALID_REGS)
                .cast::<u64>()
                .write_volatile(SYNC_ALL)
        };
    }

    /// Has the next run begin with `state`.
    pub(crate) fn begin_with(self, state: &State) {
        // SAFETY: fields of the page.
        unsafe {
            self.0.add(STATE).cast::<State>().write_volatile(*state);
            self.0
                .add(DIRTY_REGS)
                .cast::<u64>()
                .write_volatile(SYNC_ALL);
        }
    }
}

/// One call of the host's kernel and nothing else: a value, or the negative number of an error. It
/// touches no memory of the C library, so a process that shares another's memory can make it.
///
/// # Safety
///
/// As the call `number` says of its arguments.
pub unsafe fn raw(number: libc::c_long, with: [u64; 5]) -> i64 {
    let answer: i64;
    // SAFETY: the caller's contract; the instruction changes only these registers and what the call
    // itself is for.
    unsafe {
        std::arch::asm!(
            "syscall",
            inlateout("rax") number => answer,
            in("rdi") with[0],
            in("rsi") with[1],
            in("rdx") with[2],
            in("r10") with[3],
            in("r8") with[4],
            // No call here takes a sixth.
            in("r9") 0u64,
            lateout("rcx") _,
            lateout("r11") _,
            options(nostack),
        );
    }
    answer
}

/// One request of KVM's.
///
/// # Safety
///
/// `with` is what the request `what` takes.
unsafe fn ioctl(file: RawFd, what: u64, with: u64) -> i64 {
    // SAFETY: the caller's contract.
    unsafe { raw(libc::SYS_ioctl, [file as u64, what, with, 0, 0]) }
}

/// # Safety
///
/// As [`ioctl`].
pub(crate) unsafe fn asked(file: RawFd, what: u64, with: u64) -> Result<i64> {
    // SAFETY: the caller's contract.
    match unsafe { ioctl(file, what, with) } {
        answer if answer < 0 => Err(Error::from_raw_os_error(-answer as i32)),
        answer => Ok(answer),
    }
}

/// Why a run ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum End {
    /// The kernel's code said `hlt`.
    Halted,
    /// The guest wrote to a port or read one.
    Port,
    /// A signal for the thread that ran it.
    Signal,
    /// The guest reached for memory that this process does not have there, or may not use so.
    /// Nothing of the instruction was done.
    Missing,
    /// What KVM says of any other end, or the number of its error behind 1000.
    Other(u32),
}

/// Memory of this process that is to be out of its compartments' reach for a while.
#[derive(Debug, Clone, Copy)]
#[repr(C)]
pub struct Range {
    at: u64,
    len: u64,
}

impl Range {
    /// The `len` bytes at `at`, a mapping's whole pages.
    ///
    /// The host is told that they are not to be in a dump of the process. That is true of a guest's
    /// memory anyway, and it keeps them a mapping of their own: taking them away and giving them back
    /// then needs no memory of the host, which may have none left just when it is done.
    ///
    /// # Safety
    ///
    /// The pages are mapped for reading and writing for as long as the value or a copy of it is used,
    /// and only code of the guest's uses them.
    pub unsafe fn new(at: *mut u8, len: u64) -> Result<Self> {
        // SAFETY: the caller's contract; what is in the pages stays.
        if unsafe { libc::madvise(at.cast(), len as usize, libc::MADV_DONTDUMP) } != 0 {
            return Err(Error::last_os_error());
        }
        Ok(Self { at: at as u64, len })
    }

    fn reach(self, access: i32) -> i64 {
        // SAFETY: the range is the guest's, as `new` was promised; its contents stay.
        unsafe { raw(libc::SYS_mprotect, [self.at, self.len, access as u64, 0, 0]) }
    }
}

/// A virtual processor as any process has it that shares the memory of the one that made it. What it
/// does asks for no memory and nothing of the C library.
#[derive(Clone, Copy)]
pub struct Processor {
    vcpu: RawFd,
    page: Page,
}

impl Processor {
    /// Runs the thread until it leaves the compartment.
    pub fn run(&self) -> End {
        // SAFETY: the request takes nothing.
        let answer = unsafe { ioctl(self.vcpu, RUN, 0) };
        match -answer as i32 {
            0 => match self.page.exit_reason() {
                EXIT_HLT => End::Halted,
                EXIT_IO => End::Port,
                other => End::Other(other),
            },
            libc::EINTR => {
                self.page.leave_at_once(false);
                End::Signal
            }
            libc::EFAULT => End::Missing,
            error => End::Other(1000 + error as u32),
        }
    }

    /// Runs what the thread has to do in the kernel's code, and stops where it would be back in its
    /// own, whose memory is `own`. At once when it is in its own code. The thread goes on from there
    /// when it is run again. `End::Missing` is the end that is meant, and any other is one that the
    /// kernel's code came to.
    pub fn finish(&self, own: Range) -> End {
        if !self.state().in_kernel() {
            return End::Missing;
        }
        // Without its code the first instruction of its own ends the run, and nothing of it is done.
        let away = own.reach(libc::PROT_NONE);
        if away < 0 {
            return End::Other(1000 - away as u32);
        }
        let end = loop {
            match self.run() {
                End::Signal => {}
                End::Missing if self.state().in_kernel() => break End::Other(1000),
                end => break end,
            }
        };
        match own.reach(libc::PROT_READ | libc::PROT_WRITE) {
            0 => end,
            error => End::Other(1000 - error as u32),
        }
    }

    /// The registers as the last run left them.
    pub fn state(&self) -> State {
        self.page.state()
    }

    /// Has the next run begin with `state`.
    pub fn begin_with(&self, state: &State) {
        self.page.begin_with(state);
    }

    /// Why KVM ended the last run, as it numbers it.
    pub fn exit_reason(&self) -> u32 {
        self.page.exit_reason()
    }
}

/// What a processor left in the page it shares, as another process keeps it: it stays when the process
/// that ran the processor has ended.
pub struct Kept {
    page: Page,
    len: usize,
}

impl Kept {
    /// Maps the page of the processor whose file is `vcpu`, `len` bytes long
    /// ([`Compartment::page_len`]). The mapping keeps the processor, so the file may be closed.
    pub fn of(vcpu: OwnedFd, len: usize) -> Result<Self> {
        let page = Page::map(vcpu.as_raw_fd(), len)?;
        // The page is in this process's tables from here on, so that a later look needs no memory.
        page.state();
        Ok(Self { page, len })
    }

    /// The registers as the last run left them. They hold still only while nobody runs the processor.
    pub fn state(&self) -> State {
        self.page.state()
    }

    /// Has the thread leave its compartment before its next instruction: at once if a signal for
    /// the thread that runs it follows this, and else when that thread is about to run it. So none is
    /// lost between two runs.
    pub fn ask_out(&self) {
        self.page.leave_at_once(true);
    }

    /// As [`Processor::exit_reason`].
    pub fn exit_reason(&self) -> u32 {
        self.page.exit_reason()
    }
}

impl Drop for Kept {
    fn drop(&mut self) {
        // SAFETY: the mapping is this value's own.
        unsafe { libc::munmap(self.page.0.cast(), self.len) };
    }
}

/// The host's KVM, when it has what a compartment here needs.
pub(crate) fn kvm() -> Result<std::fs::File> {
    let kvm = std::fs::File::options()
        .read(true)
        .write(true)
        .open("/dev/kvm")?;
    let has = |what: u64| {
        // SAFETY: the request takes a number.
        unsafe { asked(kvm.as_raw_fd(), CHECK_EXTENSION, what) }
    };
    let registers = has(CAP_SYNC_REGS)? as u64;
    if registers & SYNC_ALL != SYNC_ALL {
        return Err(Error::other(format!(
            "the host's KVM leaves only some of a processor's registers ({registers:#x})"
        )));
    }
    if has(CAP_LEAVE_AT_ONCE)? == 0 {
        return Err(Error::other(
            "the host's KVM cannot be told to end a run before it begins",
        ));
    }
    Ok(kvm)
}

/// The descriptor that a request of KVM's just made.
pub(crate) fn owned(fd: i64) -> OwnedFd {
    // SAFETY: nothing else owns it.
    unsafe { OwnedFd::from_raw_fd(fd as RawFd) }
}

/// Gives Intel's processors the three pages of a machine that they want for themselves, behind the `len`
/// bytes of the guest's memory.
pub(crate) fn take_room(vm: &OwnedFd, len: u64) -> Result<()> {
    const OWN_PAGES: u64 = 0xFFFB_D000;
    if len > OWN_PAGES {
        return Err(Error::other(
            "the guest's memory reaches the pages that the processor wants for itself",
        ));
    }
    // SAFETY: the request takes an address of the machine's.
    unsafe { asked(vm.as_raw_fd(), SET_TSS_ADDR, OWN_PAGES) }.map(drop)
}

/// What KVM says of a processor, which is what the host's own says: a count, a gap, and entries of ten
/// words, as [`SET_CPUID2`] takes them.
pub(crate) fn supported(kvm: &std::fs::File) -> Result<Vec<u32>> {
    const ENTRIES: usize = 256;
    let mut described = vec![0u32; 2 + ENTRIES * 10];
    described[0] = ENTRIES as u32;
    // SAFETY: room for as many entries as the first word says.
    unsafe {
        asked(
            kvm.as_raw_fd(),
            GET_SUPPORTED_CPUID,
            described.as_mut_ptr() as u64,
        )?
    };
    Ok(described)
}

pub(crate) fn set_msrs<const N: usize>(vcpu: &OwnedFd, entries: [Msr; N]) -> Result<()> {
    let msrs = Msrs {
        count: N as u32,
        pad: 0,
        entries,
    };
    // SAFETY: a count and as many entries.
    match unsafe { asked(vcpu.as_raw_fd(), SET_MSRS, &raw const msrs as u64)? } {
        done if done == N as i64 => Ok(()),
        done => Err(Error::other(format!("only {done} of {N} registers set"))),
    }
}

/// A compartment with one processor.
pub struct Compartment {
    _vm: OwnedFd,
    vcpu: OwnedFd,
    page: Page,
    page_len: usize,
}

// SAFETY: the page is reached with the calls on the processor alone, which KVM answers for any thread
// of the process.
unsafe impl Send for Compartment {}

impl Drop for Compartment {
    fn drop(&mut self) {
        // SAFETY: the mapping is this value's own.
        unsafe { libc::munmap(self.page.0.cast(), self.page_len) };
    }
}

impl Compartment {
    /// One whose memory from address 0 is the `len` bytes at `memory` of this process.
    ///
    /// # Safety
    ///
    /// They are mapped for as long as the compartment or a copy of its [`Processor`] is used, and
    /// whoever reads them expects the guest's code to write them at any time.
    pub unsafe fn new(memory: *mut u8, len: u64) -> Result<Self> {
        let kvm = kvm()?;
        let ask = |file: RawFd, what: u64, with: u64| {
            // SAFETY: every request below takes the number or the structure it is given here.
            unsafe { asked(file, what, with) }
        };
        let vm = owned(ask(kvm.as_raw_fd(), CREATE_VM, 0)?);
        take_room(&vm, len)?;
        let slot = Slot {
            slot: 0,
            flags: 0,
            at: 0,
            len,
            host: memory as u64,
        };
        ask(
            vm.as_raw_fd(),
            SET_USER_MEMORY_REGION,
            &raw const slot as u64,
        )?;
        let vcpu = owned(ask(vm.as_raw_fd(), CREATE_VCPU, 0)?);

        // The processor is described as the host's own.
        let described = supported(&kvm)?;
        ask(vcpu.as_raw_fd(), SET_CPUID2, described.as_ptr() as u64)?;

        let page_len = ask(kvm.as_raw_fd(), GET_VCPU_MMAP_SIZE, 0)? as usize;
        let page = Page::map(vcpu.as_raw_fd(), page_len)?;
        page.keep();
        Ok(Self {
            _vm: vm,
            vcpu,
            page,
            page_len,
        })
    }

    /// Has the thread begin in ring 3 at `entry`, with the tables at `tables` and with `inside` as
    /// the address `swapgs` gives the kernel's code.
    pub fn start(
        &self,
        (entry, stack): (u64, u64),
        tables: u64,
        inside: u64,
        faults: Faults,
    ) -> Result<()> {
        let mut state = State::default();
        // SAFETY: room for what the request writes.
        unsafe {
            asked(
                self.vcpu.as_raw_fd(),
                GET_SREGS,
                &raw mut state.sregs as u64,
            )?
        };
        let (mut star, mut lstar, mut mask) = (0, 0, 0);
        // As a thread starts under every hypervisor.
        for (reg, value) in user_start(entry, stack, true, 1) {
            match (reg, value) {
                (Reg::Cr0, Value::Word(word)) => state.sregs.cr0 = word,
                (Reg::Cr3, _) => state.sregs.cr3 = tables,
                (Reg::Cr4, Value::Word(word)) => state.sregs.cr4 = word,
                // The x87 and SSE parts, which a new processor has on.
                (Reg::Xcr0, _) => {}
                (Reg::Efer, Value::Word(word)) => state.sregs.efer = word,
                (Reg::Star, Value::Word(word)) => star = word,
                (Reg::Lstar, Value::Word(word)) => lstar = word,
                (Reg::Sfmask, Value::Word(word)) => mask = word,
                (Reg::Cs, Value::Segment(segment)) => state.sregs.cs = segment.into(),
                (Reg::Ss, Value::Segment(segment)) => {
                    let segment = segment.into();
                    state.sregs.ss = segment;
                    state.sregs.ds = segment;
                    state.sregs.es = segment;
                    state.sregs.fs = segment;
                    state.sregs.gs = segment;
                }
                (Reg::Rflags, Value::Word(word)) => state.regs.rflags = word,
                (Reg::Rip, Value::Word(word)) => state.regs.rip = word,
                (Reg::Rsp, Value::Word(word)) => state.regs.rsp = word,
                other => return Err(Error::other(format!("no place for {other:?}"))),
            }
        }
        set_msrs(
            &self.vcpu,
            [
                Msr::new(MSR_STAR, star),
                Msr::new(MSR_LSTAR, lstar),
                Msr::new(MSR_SFMASK, mask),
                Msr::new(MSR_KERNEL_GS_BASE, inside),
            ],
        )?;
        state.sregs.gdt = Table::new(faults.segments, 5 * 8 - 1);
        state.sregs.idt = Table::new(faults.gates, 32 * 16 - 1);
        state.sregs.tr = Segment::task(0x28, faults.task, 103);
        // A program has no segments of its own. A processor begins with 64 KiB of them at address 0.
        state.sregs.ldt = Segment::no_table();
        self.page.begin_with(&state);
        Ok(())
    }

    fn set_other_gs(&self, base: u64) -> Result<()> {
        set_msrs(&self.vcpu, [Msr::new(MSR_KERNEL_GS_BASE, base)])
    }

    /// Finishes in this compartment what a thread of another one had to do in the kernel's code, from
    /// the `state` that its processor left ([`Kept::state`]), as [`Processor::finish`] does there.
    /// `other_gs` is what the next `swapgs` changes GS with, which the state does not have, and `own`
    /// is where this process has the memory of that thread's own code.
    ///
    /// The x87, SSE and AVX registers are not in the state either: what the kernel's code was carrying
    /// in them is lost. So this is for a thread whose own compartment nobody can run any more.
    pub fn take_over(&self, state: &State, other_gs: u64, own: Range) -> Result<End> {
        self.set_other_gs(other_gs)?;
        let processor = self.processor();
        processor.begin_with(state);
        Ok(processor.finish(own))
    }

    /// How many ticks of the guest's clock are a millisecond.
    pub fn ticks_per_ms(&self) -> Result<u64> {
        // SAFETY: the request takes nothing.
        unsafe { asked(self.vcpu.as_raw_fd(), GET_TSC_KHZ, 0) }.map(|ticks| ticks as u64)
    }

    /// The compartment's processor. It is there for as long as the compartment, and in a process that
    /// has a copy of this one's files and shares its memory for as long as that has them.
    pub fn processor(&self) -> Processor {
        Processor {
            vcpu: self.vcpu.as_raw_fd(),
            page: self.page,
        }
    }

    /// The processor's file, as this process names it.
    pub fn handle(&self) -> usize {
        self.vcpu.as_raw_fd() as usize
    }

    /// How many bytes of the processor's file are the page it shares.
    pub fn page_len(&self) -> usize {
        self.page_len
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn xfr33_a_thread_is_in_the_kernel_by_its_stack_segment() {
        let mut state = State::default();
        for (reg, value) in user_start(0, 0, true, 1) {
            if let (Reg::Ss, Value::Segment(segment)) = (reg, value) {
                state.sregs.ss = segment.into();
            }
        }
        assert!(!state.in_kernel());
        state.sregs.ss.dpl = 0;
        assert!(state.in_kernel());
    }

    #[test]
    fn xfr33_a_range_taken_away_and_given_back_keeps_what_is_in_it() {
        let pages = dsx_memory::Pool::create(3 * 4096).unwrap();
        pages.write(4096, b"kept").unwrap();
        // SAFETY: a page of the pool, which lives longer than the range.
        let range = unsafe { Range::new(pages.address(4096), 4096) }.unwrap();
        let about = || {
            let maps = std::fs::read_to_string("/proc/self/maps").unwrap();
            let begins = format!("{:x}-", pages.address(4096) as usize);
            maps.lines()
                .find(|line| line.starts_with(&begins))
                .map(|line| line.split_whitespace().nth(1).unwrap().to_owned())
        };
        // A mapping of its own from the start.
        assert_eq!(about().as_deref(), Some("rw-s"));
        assert_eq!(range.reach(libc::PROT_NONE), 0);
        assert_eq!(about().as_deref(), Some("---s"));
        assert_eq!(range.reach(libc::PROT_READ | libc::PROT_WRITE), 0);
        assert_eq!(about().as_deref(), Some("rw-s"));
        let mut read = [0; 4];
        pages.read(4096, &mut read).unwrap();
        assert_eq!(&read, b"kept");
    }
}
