//! Placing the kernel, handing it the host's table and entering it.
//!
//! The kernel's image goes at the start of the kernel's physical memory, so the kernel finds
//! itself in the memory it manages. It is entered by a call, with the calling convention of
//! the kernel's code (System V on x86-64, AAPCS64 on ARM64, on every host), with a pointer to
//! [`HostTable`]: what the host gives it. It never returns. It ends
//! by calling the table's `halt`, and that puts the host's thread back where it entered.

use std::arch::global_asm;
use std::cell::Cell;
use std::collections::VecDeque;
use std::ffi::CString;
use std::fmt;
use std::io::{self, IoSliceMut};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, SocketAddrV6};
use std::ops::Range;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use crate::apart::{Later, Make, Now, WANTED};
use crate::census::{self, Census};
use crate::counter::Kept;
use crate::datagrams::Wanted;
use crate::echoes::{Request, What, OPTIONS};
use crate::fault::{Fault, Watch};
use crate::gpu::Gpu;
use crate::image::{Image, ImageError};
use crate::links::served::Served;
use crate::links::{Group, KeepAlive, Links, Program, Reach, Setting, BYTES};
use crate::localhost::Localhost;
use crate::lock_wait::Seats;
use crate::networks::{Network, Networks};
use crate::pressure::{Pressure, Stall};
use crate::shown::Shown;
use crate::spaces::{
    Left, NoSpaces, Registers, SocketKind, Spaces, State, Told, Until, Waited, DEBUG_WORDS,
    KEY_WORDS, NARROWED_WORDS,
};
use crate::time::{processor, set_processor, Shared, Time, Words};
use dsx_files::folder::{About, Errno, Folders, PieceNews};
pub use dsx_files::folder::{Connect, EVERY_DRIVE};
use dsx_memory::{Access, CodeFile, Pool, Window};

/// Why a thread left its code, as the kernel's `struct hosted_left` lays it out.
#[repr(C)]
struct LeftWords {
    reason: u64,
    address: u64,
    detail: u64,
    until: u64,
}

const LEFT_SYSCALL: u64 = 1;
const LEFT_MEMORY: u64 = 2;
const LEFT_FAULT: u64 = 3;
const LEFT_INTERRUPT: u64 = 4;
const LEFT_GONE: u64 = 5;
const LEFT_BROKEN: u64 = 6;
const LEFT_AWAY: u64 = 7;
const LEFT_RUNS_ON: u64 = 8;
const LEFT_INSIDE: u64 = 9;
/// The bits of the kernel's `guest_run`: the thread runs on with the registers given, and the
/// processor stays near it ([`Spaces::run_near`]).
const RUN_SET: u64 = 1;
const RUN_NEAR: u64 = 2;

/// The bits of `access` in `space_map`, as the kernel's `asm/host.h` names them.
const ACCESS_READ: u32 = 1;
const ACCESS_WRITE: u32 = 2;
const ACCESS_EXECUTE: u32 = 4;
/// With them in why a thread left its code: the host had no memory for a page of its process.
const ACCESS_REFUSED: u32 = 8;

/// How the kernel is started.
#[derive(Debug, Clone)]
pub struct Options {
    /// The kernel's physical memory in bytes, whole pages.
    pub memory: usize,
    /// How many bytes of addresses the kernel may map other memory in, whole pages.
    pub map_range: usize,
    /// How many bytes of addresses follow the kernel's physical memory, for the pages of files
    /// that programs map: a multiple of [`dsx_memory::VIEW`]. They take no memory until the
    /// kernel uses them. With any, `memory` is such a multiple too.
    pub file_room: usize,
    /// On Linux, a folder for the kernel's physical memory: a file system in memory that is this
    /// program's alone and that has every page by itself ([`dsx_memory::Pool::for_kernel_in`]). The
    /// guest has the host's devices whose driver takes programs' memory by its address
    /// ([`crate::nvidia`]) only with one. `None` for memory that is in no file system.
    pub memory_in: Option<PathBuf>,
    /// The kernel's command line.
    pub command_line: String,
    /// How many processors the kernel may have, at least 1: as many as the host has is
    /// [`crate::processors::count`]. Each is a thread of the host process, which the kernel
    /// starts when it brings the processor up, and which runs where
    /// [`crate::processors::place_of`] says.
    pub processors: usize,
    /// The host's folders the kernel can mount: what it calls each, and where it is.
    pub folders: Vec<(String, PathBuf)>,
    /// How the program is reached that offers more folders, which come and go while the kernel
    /// runs: it opens their files for this process.
    pub offered: Option<Connect>,
    /// The host's programs the guest can connect to: what it calls each, and where it answers
    /// (a named pipe's whole name on Windows).
    pub links: Vec<Program>,
    /// The host's programs in this process that the guest can connect to, after `links`: its
    /// devices, which this process uses itself.
    pub served: Vec<Served>,
    /// What this process keeps the guest from of the host itself ([`crate::guard`]). `None` where
    /// nothing is to be kept.
    pub keeps: Option<crate::guard::Keeps>,
    /// Told where the guest's programs listen for connections, each time that changes
    /// ([`Links::with_listening`]). `None` when nobody asks.
    pub listening: Option<crate::listens::Told>,
    /// Says which of the guest's servers the host's programs reach at localhost. `None` leaves them as
    /// the host has them by itself: one that listens for the guest alone is the guest's.
    pub localhost: Option<Localhost>,
    /// The guest's sockets that programs of the host connect to through this process, by name.
    pub reaches: Vec<Reach>,
    /// The guest's first files, as the archive the kernel unpacks (cpio, or several one after
    /// another, each compressed or not). They are put at the end of its memory, which it has
    /// back once they are unpacked. Empty when the kernel carries what it needs inside itself.
    pub first_files: Vec<u8>,
    /// Called once when the kernel's code faults, on the thread of the processor that did. The
    /// kernel's other processors go on without that one, and may wait for ever for what it
    /// held, so [`run_with`] may never return: a process that is there only for the kernel
    /// says what happened and ends itself here.
    pub on_fault: Option<fn(Fault)>,
    /// Called once when the kernel halts, with its code and the stack pointer it halted with, on
    /// the thread of the processor that did, while all of the kernel's memory is still there: a
    /// program that wants a record of a panic says so here, before [`run_with`] returns.
    pub on_halt: Option<OnHalt>,
    /// Where memory is in this process, for as long as the kernel runs, that the guest's
    /// programs' last lines go in and that outlives the process, laid out as the kernel's
    /// `struct hosted_last_lines`. 0 for none.
    pub last_lines: u64,
}

/// What hears of the kernel's halt: its code, and the stack pointer it halted with
/// ([`Options::on_halt`]).
pub type OnHalt = fn(i32, u64);

/// How a kernel that was entered came to an end.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ended {
    /// It halted, with this code.
    Halted(i32),
    /// Its code faulted. The kernel is gone; nothing of it runs again.
    Faulted(Fault),
}

/// Why the kernel was not entered.
#[derive(Debug)]
pub enum StartError {
    Image(ImageError),
    /// The host did not give the memory, or would not hand over the kernel's faults.
    Memory(io::Error),
    /// The kernel's image and the first files do not fit in the physical memory asked for.
    TooLittleMemory {
        image: usize,
        memory: usize,
    },
    /// The host's own pages of a guest process leave the guest's programs too few of the
    /// addresses a process has on this host.
    TooFewAddresses {
        host: u64,
        addresses: u64,
    },
    /// One of the folders is not there, or may not be opened.
    Folders(io::Error),
    /// The command line has a zero byte in it.
    CommandLine,
    /// The kernel's code is to run in the guest's processes on this host, and has no place there.
    NoPlaceInside,
    /// A kernel is already running in this process.
    AlreadyRunning,
}

impl fmt::Display for StartError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            StartError::Image(why) => why.fmt(f),
            StartError::Memory(why) => {
                write!(f, "the host did not give the kernel what it needs: {why}")
            }
            StartError::TooLittleMemory { image, memory } => write!(
                f,
                "the kernel's image and its first files take {image} bytes and its memory is only \
                 {memory}"
            ),
            StartError::TooFewAddresses { host, addresses } => write!(
                f,
                "a guest process needs {} GiB of addresses to reach the kernel's memory, and this \
                 computer's kernel gives a process only {} GiB: give the guest less memory",
                host.div_ceil(1 << 30),
                addresses >> 30
            ),
            StartError::Folders(why) => {
                write!(f, "a folder for the kernel could not be opened: {why}")
            }
            StartError::CommandLine => {
                write!(f, "the kernel's command line has a zero byte in it")
            }
            StartError::NoPlaceInside => write!(
                f,
                "the kernel's code runs in the guest's processes on this computer, and there is no \
                 place for it in them"
            ),
            StartError::AlreadyRunning => {
                write!(f, "a kernel is already running in this process")
            }
        }
    }
}

impl std::error::Error for StartError {}

impl From<ImageError> for StartError {
    fn from(why: ImageError) -> Self {
        StartError::Image(why)
    }
}

/// What the kernel in this process writes its messages to. One kernel runs in a process, so
/// it is one word; the kernel's calls carry no other way to find it.
static OUTPUT: AtomicPtr<Output<'static>> = AtomicPtr::new(std::ptr::null_mut());

thread_local! {
    /// This host thread's stack pointer where it entered the kernel: where `halt` returns
    /// to, and below which the kernel's calls to the host run. A processor of the kernel is
    /// a host thread, so each has its own.
    static ENTERED_FROM: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

kernel_abi! {
/// Called by `kernel_enter`, on the host thread's stack.
fn entered_at(stack: u64) {
    ENTERED_FROM.with(|from| from.set(stack));
}
}

kernel_abi! {
/// Called on a task's stack of the kernel, which is small: this reads one word of the
/// thread's own and calls nothing. A fault's handler reads it too, to send the thread to
/// `kernel_leave` with it.
pub(crate) fn entered_from() -> u64 {
    ENTERED_FROM.with(std::cell::Cell::get)
}
}

struct Output<'a> {
    write: &'a mut dyn FnMut(&[u8]),
}

kernel_abi! {
fn print(text: *const u8, length: u64) {
    let output = OUTPUT.load(Ordering::Acquire);
    if output.is_null() || text.is_null() {
        return;
    }
    // SAFETY: the kernel passes bytes of its own that it keeps until this returns, and
    // `OUTPUT` points at the `Output` of the `run` that this thread is inside.
    unsafe {
        let text = std::slice::from_raw_parts(text, length as usize);
        ((*output).write)(text);
    }
}
}

/// Says how the pages of the kernel's image are held: how much of it is the image file's and how
/// much was copied, and of the file's pages, how many are in memory as the host's cache and how
/// many were written and are this process's own. Only the copied pages and those own ones are
/// this process's memory; a host that copied the whole image held all of it.
fn tell_image_pages(memory: &Pool, span: u64, from_file: &[Option<u64>]) {
    let view = dsx_memory::VIEW;
    let file = from_file.iter().flatten().count() as u64 * view;
    let copied = span - file.min(span);
    let line = match memory.code_pages(0, span) {
        Ok(pages) => format!(
            "hosted: the kernel's image is {} KiB: {} KiB copied into this process's memory, \
             {} KiB pages of its file, of which {} KiB are in memory as the host's cache and \
             {} KiB were written and are this process's own; this process holds {} KiB of the \
             image, {} KiB less than a copy of all of it\n",
            span >> 10,
            copied >> 10,
            file >> 10,
            pages.cached >> 10,
            pages.own >> 10,
            (copied + pages.own) >> 10,
            span.saturating_sub(copied + pages.own) >> 10,
        ),
        Err(why) => format!("hosted: the pages of the kernel's image cannot be counted: {why}\n"),
    };
    print(line.as_ptr(), line.len() as u64);
}

/// Writes `line` where the kernel's console goes, for what the host itself has to say. Only
/// Windows' fault handler and the check of a fault's way back use it.
#[cfg(any(windows, target_arch = "x86_64"))]
pub(crate) fn say(line: &str) {
    print(line.as_ptr(), line.len() as u64);
}

/// The time of the kernel in this process, found the same way as its output.
static TIME: AtomicPtr<Shared> = AtomicPtr::new(std::ptr::null_mut());

/// The interrupt that tells the kernel bytes for its console wait. Its first processor
/// takes it.
const IRQ_INPUT: u64 = 16;

/// The bytes typed for the kernel's console that it has not taken yet.
static INPUT: Mutex<VecDeque<u8>> = Mutex::new(VecDeque::new());

/// The time of the running kernel, for a thread that is not one of its own: [`give_input`]
/// is called from anywhere, and holds this while it raises the interrupt, so the kernel's
/// time cannot end under it.
static INPUT_TIME: Mutex<Option<Arc<Shared>>> = Mutex::new(None);

/// How many bytes the key of a disk is.
pub const DISK_KEY: usize = 32;

/// The keys of the writable disks, by the disk's name, until the kernel takes each.
static DISK_KEYS: Mutex<Vec<(String, [u8; DISK_KEY])>> = Mutex::new(Vec::new());

/// Gives the kernel the key of its writable disk `name`, which it encrypts every block of the
/// disk with. The kernel takes it once, as it adds the disk, and this process forgets it then.
pub fn give_disk_key(name: &str, key: [u8; DISK_KEY]) {
    DISK_KEYS
        .lock()
        .unwrap_or_else(|held| held.into_inner())
        .push((name.to_owned(), key));
}

kernel_abi! {
fn disk_key(name: *const u8, length: u64, key: *mut u8) -> i64 {
    // SAFETY: the kernel passes a name of `length` bytes and room for a key, its own.
    let name = unsafe { std::slice::from_raw_parts(name, length as usize) };
    let mut keys = DISK_KEYS.lock().unwrap_or_else(|held| held.into_inner());
    let Some(at) = keys.iter().position(|(given, _)| given.as_bytes() == name) else {
        // ENOENT
        return -2;
    };
    let (_, mut given) = keys.swap_remove(at);
    // SAFETY: as above.
    unsafe { std::ptr::copy_nonoverlapping(given.as_ptr(), key, DISK_KEY) };
    // What stays of it in this process's memory is wiped.
    for byte in &mut given {
        // SAFETY: a byte of a local array; volatile so the wiping is not left out.
        unsafe { std::ptr::write_volatile(byte, 0) };
    }
    0
}
}

/// Gives the kernel's console `bytes`, as if they were typed on it. They wait in this
/// process until the kernel takes them: the kernel that runs now is told at once, and one
/// that starts later is told when it starts. Any thread may call it, as bytes come.
pub fn give_input(bytes: &[u8]) {
    if bytes.is_empty() {
        return;
    }
    INPUT
        .lock()
        .unwrap_or_else(|held| held.into_inner())
        .extend(bytes);
    if let Some(time) = INPUT_TIME
        .lock()
        .unwrap_or_else(|held| held.into_inner())
        .as_ref()
    {
        time.raise(0, IRQ_INPUT);
    }
}

/// The interrupt that asks the kernel to power off. Its first processor takes it.
const IRQ_POWER: u64 = 128;

/// Whether the kernel of this process was asked to power off, for one that has not started yet.
static POWER: AtomicBool = AtomicBool::new(false);

/// Asks the kernel to power off, as pressing a machine's power button does: the guest ends its
/// programs and writes what is not on its disks yet, and [`run`] returns once it has. One that
/// has not started yet is asked when it starts. Any thread may call it.
pub fn ask_power_off() {
    // Programs that rest would end at no signal: they go on first.
    ask_freeze(false);
    let time = INPUT_TIME.lock().unwrap_or_else(|held| held.into_inner());
    POWER.store(true, Ordering::Release);
    if let Some(time) = time.as_ref() {
        time.raise(0, IRQ_POWER);
    }
}

/// The interrupt that has the kernel write what it holds and end. Its first processor takes it.
const IRQ_END: u64 = 262144;

/// Whether the kernel of this process is to end at once, for one that has not started yet.
static END: AtomicBool = AtomicBool::new(false);

/// Has the kernel write what it holds to its disks, make every file system read-only and power off,
/// with nothing of the guest's programs: for a guest that did not shut itself down when it was
/// asked to ([`ask_power_off`]). [`run`] returns once it has. One that has not started yet is asked
/// when it starts. Any thread may call it.
pub fn ask_end() {
    let time = INPUT_TIME.lock().unwrap_or_else(|held| held.into_inner());
    END.store(true, Ordering::Release);
    if let Some(time) = time.as_ref() {
        time.raise(0, IRQ_END);
    }
}

/// The interrupt that asks the kernel what the guest's memory is. Its first processor takes it.
const IRQ_CENSUS: u64 = 16384;

/// The interrupt that has a kernel made to be measured say what every task waits for.
#[cfg(feature = "counts")]
const IRQ_TASKS: u64 = 8388608;

/// Has the kernel of this process say in its log what every task of the guest is at, for a guest that does
/// not go on. A kernel that is not made to be measured says nothing. Any thread may call it.
#[cfg(feature = "counts")]
pub fn ask_tasks() {
    let time = INPUT_TIME.lock().unwrap_or_else(|held| held.into_inner());
    if let Some(time) = time.as_ref() {
        time.raise(0, IRQ_TASKS);
    }
}

/// What the kernel of this process says of the guest's memory.
static CENSUS: Census = Census::new();

/// What the guest's processes hold of the kernel's memory, while it is asked ([`census`]).
static HELD: Mutex<std::collections::BTreeMap<u64, u16>> =
    Mutex::new(std::collections::BTreeMap::new());

/// Asks the kernel of this process which processes the guest has and what the kernel uses its
/// memory for, and waits at most `wait` for it. `None` when no kernel runs or it said nothing.
/// Any thread may call it but one of the kernel's own.
///
/// `held` is what the guest's processes hold of the kernel's memory, so that a page counts as in the
/// host's memory whoever has it there: for each piece of [`dsx_memory::VIEW`] bytes its pages, a bit each.
pub fn census(
    wait: std::time::Duration,
    held: std::collections::BTreeMap<u64, u16>,
) -> Option<census::Told> {
    *HELD.lock().unwrap_or_else(|held| held.into_inner()) = held;
    let told = CENSUS.ask(wait, || {
        let time = INPUT_TIME.lock().unwrap_or_else(|held| held.into_inner());
        time.as_ref()
            .map(|time| time.raise(0, IRQ_CENSUS))
            .is_some()
    });
    // A kernel made to be measured says by name what its memory is after it answered (mm/resident.c).
    if !cfg!(feature = "counts") {
        HELD.lock().unwrap_or_else(|held| held.into_inner()).clear();
    }
    told
}

/// Sets each byte of `held` whose page of the kernel's memory, from byte `at` on, is among `others`.
fn held_by_others(others: &std::collections::BTreeMap<u64, u16>, at: u64, held: &mut [u8]) {
    let (page, view) = (dsx_memory::PAGE, dsx_memory::VIEW);
    let end = at + held.len() as u64 * page;
    for (&piece, &pages) in others.range(at - at % view..end) {
        for bit in (0..view / page).filter(|bit| pages >> bit & 1 != 0) {
            let place = (piece + bit * page).checked_sub(at).map(|from| from / page);
            if let Some(one) = place.and_then(|place| held.get_mut(place as usize)) {
                *one = 1;
            }
        }
    }
}

#[cfg(test)]
mod held_tests {
    use super::held_by_others;
    use dsx_memory::{PAGE, VIEW};

    #[test]
    fn nfr1_a_page_that_only_a_guest_process_holds_counts_as_held() {
        let others = [(0, 0b1), (VIEW, 0b1010), (3 * VIEW, u16::MAX)].into();
        // From the second page of the first piece to the third page of the second.
        let mut held = vec![0; (VIEW / PAGE) as usize + 2];
        held[0] = 1;
        held_by_others(&others, PAGE, &mut held);
        let places: Vec<u64> = (1..)
            .zip(&held)
            .filter(|one| *one.1 != 0)
            .map(|one| one.0)
            .collect();
        assert_eq!(places, [1, VIEW / PAGE + 1]);
    }
}

kernel_abi! {
fn census_begin() {
    CENSUS.begin();
}
}

kernel_abi! {
fn census_process(
    space: u64,
    pid: u64,
    user: u64,
    adjustment: i64,
    name: *const u8,
    length: u64,
) {
    // A space is never 0 to the kernel (space_open).
    let Some(space) = space.checked_sub(1) else {
        return;
    };
    // SAFETY: the kernel passes a name of `length` bytes that it keeps until this returns.
    let name = unsafe { std::slice::from_raw_parts(name, length as usize) };
    CENSUS.process(crate::census::Process {
        space,
        pid: pid as u32,
        user: user as u32,
        adjustment: adjustment as i32,
        name: String::from_utf8_lossy(name).into_owned(),
    });
}
}

kernel_abi! {
fn census_owned(from: u64, pages: *mut u64, room: u64) -> u64 {
    // SAFETY: the kernel passes room of its own that nothing else uses meanwhile.
    let pages = unsafe { std::slice::from_raw_parts_mut(pages, room as usize) };
    let owners = spaces().and_then(|spaces| spaces.owners());
    owners.map_or(0, |owners| owners.away_from(from, pages) as u64)
}
}

kernel_abi! {
fn census_done(figures: *const u64, count: u64) {
    if figures.is_null() {
        return CENSUS.end(&[]);
    }
    // SAFETY: the kernel passes `count` words that it keeps until this returns.
    CENSUS.end(unsafe { std::slice::from_raw_parts(figures, count as usize) });
}
}

/// The interrupt that tells the kernel that the guest's programs are to rest, or to go on
/// ([`frozen`]). Its first processor takes it.
const IRQ_FREEZE: u64 = 8192;

/// Whether the guest's programs are to rest.
static FROZEN: AtomicBool = AtomicBool::new(false);

/// Has the guest's programs rest, each where it is, until this is called again with `false`: the
/// kernel's own freezer stops them, and keeps what the guest froze itself as it is. They use no
/// processor meanwhile and their memory stays. Any thread may call it. A kernel that has no
/// programs yet has none to stop.
pub fn ask_freeze(freeze: bool) {
    let time = INPUT_TIME.lock().unwrap_or_else(|held| held.into_inner());
    if FROZEN.swap(freeze, Ordering::AcqRel) == freeze {
        return;
    }
    if let Some(time) = time.as_ref() {
        time.raise(0, IRQ_FREEZE);
    }
}

/// The interrupt that tells the kernel that nobody looks at the guest any more. Its first processor
/// takes it.
const IRQ_LET_GO: u64 = 65536;

/// Has the kernel give the host the free memory that it does not tell of as it comes: the pages
/// each processor keeps for itself, and the free blocks smaller than a piece. It does so once for
/// each call, and at once with whatever else asked for it. Any thread may call it. A kernel that
/// does not run yet has nothing to give.
pub fn ask_let_go() {
    let time = INPUT_TIME.lock().unwrap_or_else(|held| held.into_inner());
    if let Some(time) = time.as_ref() {
        time.raise(0, IRQ_LET_GO);
    }
}

kernel_abi! {
fn processor_group(processor: u32) -> u32 {
    crate::processors::group_of(&crate::processors::groups(), processor as usize)
}
}

kernel_abi! {
fn frozen() -> u64 {
    u64::from(FROZEN.load(Ordering::Acquire))
}
}

kernel_abi! {
fn input(buffer: *mut u8, capacity: u64) -> u64 {
    if buffer.is_null() {
        return 0;
    }
    let mut waiting = INPUT.lock().unwrap_or_else(|held| held.into_inner());
    let length = waiting.len().min(capacity as usize);
    // SAFETY: the kernel passes `capacity` bytes of its own that it keeps until this
    // returns.
    let buffer = unsafe { room(buffer, length as u64) };
    for (slot, byte) in buffer.iter_mut().zip(waiting.drain(..length)) {
        *slot = byte;
    }
    length as u64
}
}

/// The interrupt that tells the kernel to look at connections again ([`Links::news`]). Its first
/// processor takes it.
const IRQ_LINK: u64 = 64;

/// The connections of the kernel in this process, found the same way as its output.
static LINKS: AtomicPtr<Links> = AtomicPtr::new(std::ptr::null_mut());

fn links() -> Option<&'static Links> {
    // SAFETY: `LINKS` points at the `Links` of the `run` that the calling thread is inside, which
    // outlives the kernel's call.
    unsafe { LINKS.load(Ordering::Acquire).as_ref() }
}

kernel_abi! {
fn link_name(index: u64, name: *mut u8, capacity: u64) -> u64 {
    let Some(known) = links().and_then(|links| links.name(index as usize)) else {
        return 0;
    };
    let length = known.len().min(capacity as usize);
    // SAFETY: the kernel has room for so many bytes there, which are nobody else's.
    unsafe { name.copy_from_nonoverlapping(known.as_ptr(), length) };
    length as u64
}
}

kernel_abi! {
fn link_open(name: *const u8, length: u64) -> i64 {
    // SAFETY: the kernel passes bytes it keeps until this returns.
    let opened = links().map(|links| links.open(unsafe { given(name, length) }));
    match opened {
        Some(Ok(link)) => link as i64,
        // ENOENT: no program of the host has this name.
        _ => -2,
    }
}
}

kernel_abi! {
fn link_state(link: u64) -> u64 {
    links().map_or(crate::links::ENDED | crate::links::BROKEN, |links| {
        links.state(link)
    })
}
}

kernel_abi! {
fn link_space(link: u64, length: *mut u64) -> *mut u8 {
    let (at, room) = links().map_or((std::ptr::null_mut(), 0), |links| links.space(link));
    // SAFETY: the kernel passes a word of its own to be written.
    unsafe { *length = room as u64 };
    at
}
}

kernel_abi! {
fn link_sent(link: u64, length: u64) {
    if let Some(links) = links() {
        links.sent(link, length as usize);
    }
}
}

kernel_abi! {
fn link_waiting(link: u64, length: *mut u64) -> *const u8 {
    let (at, waits) = links().map_or((std::ptr::null(), 0), |links| links.waiting(link));
    // SAFETY: as above.
    unsafe { *length = waits as u64 };
    at
}
}

kernel_abi! {
fn link_taken(link: u64, length: u64) {
    if let Some(links) = links() {
        links.taken(link, length as usize);
    }
}
}

kernel_abi! {
fn link_end(link: u64) {
    if let Some(links) = links() {
        links.end(link);
    }
}
}

kernel_abi! {
fn link_close(link: u64) {
    if let Some(links) = links() {
        links.close(link);
    }
}
}

kernel_abi! {
fn link_news(numbers: *mut u64, capacity: u64) -> u64 {
    // SAFETY: the kernel passes room of its own that nothing else uses meanwhile.
    let numbers = unsafe { std::slice::from_raw_parts_mut(numbers, capacity as usize) };
    links().map_or(0, |links| links.news(numbers) as u64)
}
}

/// The kernel's pieces of memory are the pieces this process shows side by side.
const _: () = assert!(crate::links::SHARED_PIECE == dsx_memory::VIEW);

kernel_abi! {
fn link_share(link: u64, pieces: *const u64, count: u64, cookie: u64) -> i64 {
    // SAFETY: the kernel passes so many words of its own, which it keeps until this returns.
    let pieces = unsafe { std::slice::from_raw_parts(pieces, count as usize) };
    match links().map(|links| links.share(link, pieces, cookie)) {
        Some(Ok(())) => 0,
        Some(Err(error)) => -i64::from(error),
        // EOPNOTSUPP: there is nobody to share with.
        None => -95,
    }
}
}

kernel_abi! {
fn link_give(link: u64, object: u64, bytes: *const u8, length: u64) -> i64 {
    // SAFETY: the kernel passes so many bytes of its own, which it keeps until this returns.
    let bytes = unsafe { std::slice::from_raw_parts(bytes, length as usize) };
    // EBADF: the host does not know the object.
    let Some(file) = gpu().and_then(|gpu| gpu.file(object)) else {
        return -9;
    };
    match links().map(|links| links.give(link, &file, bytes)) {
        Some(Ok(())) => 0,
        Some(Err(error)) => -i64::from(error),
        // EOPNOTSUPP: there is nobody to give it to.
        None => -95,
    }
}
}

kernel_abi! {
fn link_lend(link: u64, address: u64, pages: *const u64, count: u64, key: *const u64, cookie: u64) -> i64 {
    // SAFETY: the kernel passes so many words of its own, which it keeps until this returns.
    let pages = unsafe { std::slice::from_raw_parts(pages, count as usize) };
    // SAFETY: as above, two words.
    let key = unsafe { key.cast::<[u64; 2]>().read() };
    match links().map(|links| links.lend(link, address, pages, key, cookie)) {
        Some(Ok(())) => 0,
        Some(Err(error)) => -i64::from(error),
        // EOPNOTSUPP: there is nobody to lend to.
        None => -95,
    }
}
}

/// What a program of the host reads to have the `length` bytes from `from` of `file`, and what is kept until it
/// lets go of them.
#[cfg(windows)]
fn lent_file(
    file: &std::fs::File,
    address: u64,
    from: u64,
    length: u64,
    past: bool,
) -> io::Result<(Vec<u8>, crate::links::Kept)> {
    let (lent, own) = dsx_files::lent_file::LentFile::new(file, address, from, length, past)?;
    Ok((lent.to_bytes(), Box::new(own)))
}

#[cfg(not(windows))]
fn lent_file(
    _: &std::fs::File,
    _: u64,
    _: u64,
    _: u64,
    _: bool,
) -> io::Result<(Vec<u8>, crate::links::Kept)> {
    Err(io::ErrorKind::Unsupported.into())
}

kernel_abi! {
fn link_lend_file(
    link: u64,
    open: u64,
    from: u64,
    length: u64,
    address: u64,
    key: *const u64,
    past: u64,
) -> i64 {
    // SAFETY: the kernel passes two words of its own, which it keeps until this returns.
    let key = unsafe { key.cast::<[u64; 2]>().read() };
    // EOPNOTSUPP: there is nobody to lend to.
    let Some(links) = links() else { return -95 };
    with_folders(|folders| {
        let lent = |file: &_| lent_file(file, address, from, length, past != 0);
        let made = || folders.with_file(open, lent).map_err(|why| why as i32);
        let done = links.lend_kept(link, key, made);
        done.map(|()| 0).map_err(|why| why as u32)
    })
}
}

kernel_abi! {
fn link_shares_gone(cookies: *mut u64, capacity: u64) -> u64 {
    // SAFETY: the kernel passes room of its own that nothing else uses meanwhile.
    let cookies = unsafe { std::slice::from_raw_parts_mut(cookies, capacity as usize) };
    links().map_or(0, |links| links.shares_gone(cookies) as u64)
}
}

kernel_abi! {
fn link_presence(index: u64) -> u64 {
    links().map_or(1, |links| links.presence(index as usize))
}
}

kernel_abi! {
fn link_presence_news() -> u64 {
    links().map_or(0, Links::presence_news)
}
}

kernel_abi! {
fn reach_path(index: u64, path: *mut u8, capacity: u64) -> u64 {
    let Some(known) = links().and_then(|links| links.reach_path(index as usize)) else {
        return 0;
    };
    let length = known.len().min(capacity as usize);
    // SAFETY: the kernel has room for so many bytes there, which are nobody else's.
    unsafe { path.copy_from_nonoverlapping(known.as_ptr(), length) };
    length as u64
}
}

kernel_abi! {
fn reach_drops(index: u64) -> u64 {
    links().is_some_and(|links| links.reach_drops(index as usize)) as u64
}
}

kernel_abi! {
fn reach_came(numbers: *mut u64, places: *mut u64, capacity: u64) -> u64 {
    // SAFETY: the kernel passes room of its own for so many words in each, which nothing else
    // uses meanwhile.
    let (numbers, places) = unsafe {
        (
            std::slice::from_raw_parts_mut(numbers, capacity as usize),
            std::slice::from_raw_parts_mut(places, capacity as usize),
        )
    };
    links().map_or(0, |links| links.reached(numbers, places) as u64)
}
}

/// Shows pieces of the kernel's memory side by side, for memory the guest shares with a program
/// of the host in this process.
fn gather(memory: &Arc<Pool>) -> Option<crate::links::Gather> {
    struct Gathered(dsx_memory::Gathered);
    impl dsx_transport::SharedMemory for Gathered {
        fn as_ptr(&self) -> *mut u8 {
            self.0.as_ptr()
        }
        fn len(&self) -> usize {
            self.0.len()
        }
    }
    let memory = Arc::clone(memory);
    Some(Box::new(move |pieces| {
        // The pieces have no memory yet: their pages are committed as they are first touched.
        #[cfg(windows)]
        for &piece in pieces {
            memory.reserve(piece, dsx_memory::VIEW)?;
        }
        let shown = dsx_memory::Gathered::new(&memory, pieces)?;
        Ok(Box::new(Gathered(shown)) as Box<dyn dsx_transport::SharedMemory>)
    }))
}

/// Gives the pieces of the kernel's memory that the guest makes for a connection to a program of
/// the host in another process: a handle of each piece's own memory, with only the access the
/// program takes, which the program takes from this process. Nothing else of the kernel's memory
/// is in those handles. The pieces have no memory yet: their pages are committed as they are first
/// touched, wherever that is.
#[cfg(windows)]
fn lend(memory: &Arc<Pool>) -> Option<crate::links::lent::Lend> {
    let memory = Arc::clone(memory);
    Some(Box::new(move |pieces, access| {
        let sections = pieces
            .iter()
            .map(|&piece| {
                memory.reserve(piece, dsx_memory::VIEW)?;
                memory
                    .piece(piece)
                    .map(|(section, _)| section)
                    .ok_or_else(|| std::io::Error::from(std::io::ErrorKind::NotFound))
            })
            .collect::<std::io::Result<Vec<usize>>>()?;
        crate::links::lent::lend_sections(&sections, access)
    }))
}

/// Gives the pieces of the kernel's memory that the guest makes for a connection to a program of
/// the host in another process: they move into a file of their own, which the kernel's process
/// maps where they were, and the program is given a descriptor of that file with only the access
/// it takes. Nothing else of the kernel's memory is in that file.
#[cfg(unix)]
fn lend(memory: &Arc<Pool>) -> Option<crate::links::lent::Lend> {
    use crate::links::lent::{lend_file, Access};
    let memory = Arc::clone(memory);
    Some(Box::new(move |pieces, access| {
        #[cfg(target_os = "macos")]
        for &piece in pieces {
            give_back_from_all(&memory, piece, dsx_memory::VIEW);
        }
        let file = memory.lend(pieces, access == Access::Write)?;
        Ok(lend_file(file, pieces.len()))
    }))
}

/// Gives back the `len` bytes of `memory` from byte `at`, and has every process let go of the pieces
/// that went. Whether the host took them.
#[cfg(target_os = "macos")]
fn give_back_from_all(memory: &Pool, at: u64, len: u64) -> bool {
    let Ok(gone) = memory.give_back(at, len) else {
        return false;
    };
    if let (Some(spaces), false) = (spaces(), gone.is_empty()) {
        spaces.pieces_gone(&gone);
    }
    true
}

/// Says where pages the guest lends a program of the host elsewhere are, on a host whose programs
/// can borrow them.
#[cfg(windows)]
fn locate(memory: &Arc<Pool>) -> Option<crate::links::Locate> {
    let memory = Arc::clone(memory);
    Some(Box::new(move |address, pages| {
        Ok(dsx_memory::Lent::new(&memory, address, pages)?.to_bytes())
    }))
}

#[cfg(not(windows))]
fn locate(_: &Arc<Pool>) -> Option<crate::links::Locate> {
    None
}

/// The interrupt that tells the kernel to ask for the host's addresses again. Its first processor
/// takes it.
const IRQ_NETWORK: u64 = 256;

/// The networks of the kernel in this process, found the same way as its output.
static NETWORKS: AtomicPtr<Networks> = AtomicPtr::new(std::ptr::null_mut());

/// One of the host's addresses, as `struct hosted_network` has it.
#[repr(C)]
#[derive(Clone, Copy)]
struct NetworkWords {
    bytes: [u8; 16],
    index: u32,
    mtu: u32,
    prefix: u8,
    ipv6: u8,
    flags: u16,
    name: [u8; 16],
}

const NETWORK_TEMPORARY: u16 = 1;
const NETWORK_DEPRECATED: u16 = 2;

impl NetworkWords {
    fn of(network: &Network, name: &str) -> Self {
        let mut bytes = [0; 16];
        match network.address {
            IpAddr::V4(it) => bytes[..4].copy_from_slice(&it.octets()),
            IpAddr::V6(it) => bytes = it.octets(),
        }
        // A zero ends the name.
        let mut place = [0; 16];
        let length = name.len().min(place.len() - 1);
        place[..length].copy_from_slice(&name.as_bytes()[..length]);
        let flag = |is: bool, flag| if is { flag } else { 0 };
        Self {
            bytes,
            index: network.index,
            mtu: network.mtu,
            prefix: network.prefix,
            ipv6: network.address.is_ipv6().into(),
            flags: flag(network.temporary, NETWORK_TEMPORARY)
                | flag(network.deprecated, NETWORK_DEPRECATED),
            name: place,
        }
    }
}

kernel_abi! {
/// Writes as many of the host's addresses as there is room for. How many there are.
fn networks(to: *mut NetworkWords, room: u64) -> u64 {
    // The kernel asks once they changed ([`IRQ_NETWORK`]), and then for whom to find a process that
    // makes the sockets they need now (`sockets_wanted`). Neither waits for any.
    if let Some(links) = links() {
        links.networks_changed();
    }
    // SAFETY: `NETWORKS` points at the `Networks` of the `run` that the calling thread is inside,
    // which outlives the kernel's call.
    let found = unsafe { NETWORKS.load(Ordering::Acquire).as_ref() }
        .map(Networks::now)
        .unwrap_or_default();
    for (at, (network, name)) in found.iter().take(room as usize).enumerate() {
        // SAFETY: the kernel passes room of its own for so many.
        unsafe { to.add(at).write(NetworkWords::of(network, name)) };
    }
    found.len() as u64
}
}

kernel_abi! {
/// Takes the numbers of sockets for which a program is to be found, as many as there is room for.
fn sockets_wanted(to: *mut u64, capacity: u64) -> u64 {
    // SAFETY: the kernel passes room of its own for so many.
    let to = unsafe { std::slice::from_raw_parts_mut(to, capacity as usize) };
    links().map_or(0, |links| links.wanted(to) as u64)
}
}

kernel_abi! {
/// The process of `thread`, which the kernel calls `process`, makes the host's sockets that the
/// socket `link` lacks.
fn socket_adopt(thread: u64, process: u64, link: u64) -> i64 {
    const ESRCH: i64 = 3;
    let (Some(links), Some(spaces), Some(thread)) = (links(), spaces(), thread.checked_sub(1))
    else {
        return -ESRCH;
    };
    links
        .adopt(link, process, |datagrams| {
            let kind = SocketKind {
                ipv6: false,
                datagrams,
                echoes: false,
            };
            spaces.sockets(thread, kind)
        })
        .map_or(-ESRCH, |()| 0)
}
}

/// The sockets that one call of the guest thread `thread` takes, which its process made before
/// ([`Spaces::socket`]). Where they do not do, the call says how many it takes, and is made again
/// once they are there: nothing waits for the process here.
struct Takes {
    thread: u64,
    datagrams: bool,
    /// How many the call asked for so far, for IPv4 and for IPv6, whether they were there or not.
    asked: [Cell<u64>; 2],
}

impl Takes {
    fn new(thread: u64, datagrams: bool) -> Self {
        Self {
            thread,
            datagrams,
            asked: Default::default(),
        }
    }

    fn kind(&self, ipv6: bool) -> SocketKind {
        SocketKind {
            ipv6,
            datagrams: self.datagrams,
            echoes: false,
        }
    }

    /// The next one, for IPv6 or for IPv4.
    fn one(&self, ipv6: bool) -> std::io::Result<usize> {
        let asked = &self.asked[usize::from(ipv6)];
        asked.set(asked.get() + 1);
        let of = spaces().zip(self.thread.checked_sub(1));
        let (spaces, thread) = of.ok_or(std::io::ErrorKind::NotFound)?;
        spaces.socket(thread, self.kind(ipv6))
    }

    /// The one that the call takes in any case, or what it returns without one.
    fn first(&self, ipv6: bool) -> Result<usize, i64> {
        (self.one(ipv6)).map_err(|error| match error.kind() {
            std::io::ErrorKind::WouldBlock => self.says(WANTED),
            _ => NO_SOCKET,
        })
    }

    /// `now`, when a guest thread makes the call and no task of the kernel's own.
    fn called<'a>(&self, now: &'a Now<'a>) -> Option<&'a Now<'a>> {
        (self.thread != 0).then_some(now)
    }

    /// How the process makes sockets after the call.
    fn later(&self) -> Option<Later> {
        let thread = self.thread.checked_sub(1)?;
        spaces()?.sockets(thread, self.kind(false)).ok()
    }

    /// How the process makes sockets for the call and after it.
    fn make(&self) -> Option<Make<'_>> {
        let later = self.later()?;
        let now = Box::new(|ipv6| self.one(ipv6));
        Some(Make { now, later })
    }

    /// What the call returns that ended with `error`.
    fn says(&self, error: i32) -> i64 {
        if error != WANTED {
            return -i64::from(error);
        }
        let [ipv4, ipv6] = [&self.asked[0], &self.asked[1]].map(Cell::get);
        if ipv4 + ipv6 == 1 {
            return wanted_word(self.kind(ipv6 == 1));
        }
        if ipv4.max(ipv6) > MOST_WANTED {
            return NO_SOCKET;
        }
        wanted_word(self.kind(false)) - (ipv4 << WANTED_IPV4 | ipv6 << WANTED_IPV6) as i64
    }
}

/// Asks for the networks as the kernel of `links` does when it is told that they changed.
#[cfg(all(test, any(windows, target_os = "linux")))]
pub(crate) fn asks_for_networks(links: &Links) {
    static ONE: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _one = ONE.lock().unwrap_or_else(|held| held.into_inner());
    LINKS.store(std::ptr::from_ref(links).cast_mut(), Ordering::Release);
    networks(std::ptr::null_mut(), 0);
    LINKS.store(std::ptr::null_mut(), Ordering::Release);
}

/// The interrupt that tells the kernel a watch of the host's memory pressure fired. Its first
/// processor takes it.
const IRQ_PRESSURE: u64 = 512;

/// The memory pressure watches of the kernel in this process, found the same way as its output.
static PRESSURE: AtomicPtr<Pressure> = AtomicPtr::new(std::ptr::null_mut());

fn pressure() -> Option<&'static Pressure> {
    // SAFETY: `PRESSURE` points at the watches of the `run` that the calling thread is inside,
    // which outlive the kernel's call.
    unsafe { PRESSURE.load(Ordering::Acquire).as_ref() }
}

/// How many figures `memory_figures` writes.
const MEMORY_FIGURES: usize = 4;

kernel_abi! {
/// Writes the host's memory figures for the guest: all there is, what is free, what is
/// available, what the guest uses. 1, or 0 when the host tells none.
fn memory_figures(figures: *mut u64) -> u64 {
    let Some(found) = crate::pressure::figures() else {
        return 0;
    };
    let words: [u64; MEMORY_FIGURES] = [found.total, found.free, found.available, found.used];
    // SAFETY: the kernel passes room of its own for so many words.
    unsafe { std::ptr::copy_nonoverlapping(words.as_ptr(), figures, MEMORY_FIGURES) };
    1
}
}

kernel_abi! {
/// Writes how long the guest's programs stalled for memory, as `/proc/pressure/memory` says
/// it, up to `room` bytes. How many bytes.
fn pressure_read(to: *mut u8, room: u64) -> u64 {
    let text = crate::pressure::stalls().unwrap_or_default();
    let length = text.len().min(room as usize);
    // SAFETY: the kernel passes room of its own for `room` bytes.
    unsafe { std::ptr::copy_nonoverlapping(text.as_ptr(), to, length) };
    length as u64
}
}

kernel_abi! {
/// A new watch of the host's memory pressure, by its number, or a negative error number.
fn pressure_watch(full: u64, stall: u64, window: u64) -> i64 {
    let stall = Stall {
        full: full != 0,
        stall,
        window,
    };
    if stall.stall == 0 || stall.stall > stall.window {
        return -i64::from(libc_errno::EINVAL);
    }
    match pressure().map(|pressure| pressure.watch(stall)) {
        Some(Ok(watch)) => watch as i64,
        Some(Err(error)) if error.kind() == io::ErrorKind::Unsupported => {
            -i64::from(libc_errno::EOPNOTSUPP)
        }
        Some(Err(error)) => -i64::from(error.raw_os_error().unwrap_or(libc_errno::EINVAL)),
        None => -i64::from(libc_errno::ENODEV),
    }
}
}

kernel_abi! {
fn pressure_unwatch(watch: u64) {
    if let Some(pressure) = pressure() {
        pressure.unwatch(watch);
    }
}
}

kernel_abi! {
fn pressure_news(watches: *mut u64, capacity: u64) -> u64 {
    // SAFETY: the kernel passes room of its own that nothing else uses meanwhile.
    let watches = unsafe { std::slice::from_raw_parts_mut(watches, capacity as usize) };
    pressure().map_or(0, |pressure| pressure.news(watches) as u64)
}
}

/// The interrupt that tells the kernel an object of the host's GPU it waits on is ready. Its first
/// processor takes it.
const IRQ_DEVICE: u64 = 1024;

/// The host's GPU of the kernel in this process, found the same way as its output.
static GPU: AtomicPtr<Gpu> = AtomicPtr::new(std::ptr::null_mut());

fn gpu() -> Option<&'static Gpu> {
    // SAFETY: `GPU` points at the GPU of the `run` that the calling thread is inside, which
    // outlives the kernel's call.
    unsafe { GPU.load(Ordering::Acquire).as_ref() }
}

/// An error of the host's as the guest's negative error number.
fn errno_of(error: &io::Error) -> i64 {
    if error.kind() == io::ErrorKind::Unsupported {
        return -i64::from(libc_errno::EOPNOTSUPP);
    }
    -i64::from(error.raw_os_error().unwrap_or(libc_errno::EINVAL))
}

kernel_abi! {
/// Writes the minor numbers of the host's render nodes, as many as `capacity`. How many there
/// are; none where the host's kernel does not carry out calls of guest processes.
fn device_find(minors: *mut u64, capacity: u64) -> u64 {
    let found = match (gpu(), spaces()) {
        (Some(gpu), Some(spaces)) if spaces.passes() => gpu.nodes(),
        _ => Vec::new(),
    };
    for (at, minor) in found.iter().take(capacity as usize).enumerate() {
        // SAFETY: the kernel passes room of its own for `capacity` words.
        unsafe { minors.add(at).write(u64::from(*minor)) };
    }
    found.len() as u64
}
}

kernel_abi! {
fn device_open(minor: u64) -> i64 {
    let Some(gpu) = gpu() else {
        return -i64::from(libc_errno::ENODEV);
    };
    match u32::try_from(minor) {
        Ok(minor) => gpu
            .open(minor)
            .map_or_else(|e| errno_of(&e), |object| object as i64),
        Err(_) => -i64::from(libc_errno::ENODEV),
    }
}
}

/// Copies `text` to the kernel's room at `to`. Its length, or -EINVAL when it is longer than
/// `capacity`.
///
/// # Safety
///
/// `to` is room of `capacity` bytes that nothing else uses meanwhile.
unsafe fn told(text: &str, to: *mut u8, capacity: u64) -> i64 {
    if text.len() as u64 > capacity {
        return -i64::from(libc_errno::EINVAL);
    }
    // SAFETY: the caller's contract, and the length just checked.
    unsafe { std::ptr::copy_nonoverlapping(text.as_ptr(), to, text.len()) };
    text.len() as i64
}

kernel_abi! {
fn device_others(text: *mut u8, capacity: u64) -> i64 {
    // The driver may hold a page longer than the guest's kernel knows: only where such a page can
    // be taken out of the kernel's memory does a guest program reach it.
    let alone = mapped().is_some_and(|mapped| mapped.memory.pages_alone());
    match (gpu(), spaces()) {
        // SAFETY: the kernel passes room of its own.
        (Some(gpu), Some(spaces)) if alone && spaces.passes() => unsafe {
            told(&gpu.others(), text, capacity)
        },
        _ => 0,
    }
}
}

kernel_abi! {
fn device_note(index: u64, text: *mut u8, capacity: u64) -> i64 {
    match gpu().and_then(|gpu| gpu.note(index as usize)) {
        // SAFETY: the kernel passes room of its own.
        Some((name, says)) => unsafe { told(&format!("{name}\n{says}"), text, capacity) },
        None => -i64::from(libc_errno::ENOENT),
    }
}
}

kernel_abi! {
fn device_reach(space: u64, address: u64, bytes: *mut u8, length: u64, write: u64) -> u64 {
    let (Some(spaces), Some(space)) = (spaces(), space.checked_sub(1)) else {
        return 0;
    };
    ready(bytes, length);
    // SAFETY: the kernel passes `length` bytes of its own at `bytes`, for reading or writing as
    // `write` says, which it does not otherwise use meanwhile.
    u64::from(unsafe { spaces.device_bytes(space, address, bytes, length, write != 0) })
}
}

kernel_abi! {
fn device_holds(space: u64, at: u64, pages: u64) {
    if let (Some(spaces), Some(space)) = (spaces(), space.checked_sub(1)) {
        spaces.device_holds(space, at, pages);
    }
}
}

kernel_abi! {
fn device_close(object: u64) {
    if let Some(gpu) = gpu() {
        gpu.close(object);
    }
}
}

/// The most bytes a device request's argument has: its size takes 14 bits.
const COMMAND_ROOM: u64 = 1 << 14;

kernel_abi! {
fn device_command(
    object: u64,
    command: u64,
    argument: *mut u8,
    length: u64,
    taken: u64,
    made: u64,
) -> i64 {
    let (Some(gpu), Ok(command)) = (gpu(), u32::try_from(command)) else {
        return -i64::from(libc_errno::EINVAL);
    };
    if length > COMMAND_ROOM {
        return -i64::from(libc_errno::EINVAL);
    }
    // SAFETY: the kernel passes `length` bytes of its own that nothing else uses meanwhile.
    let argument = unsafe { std::slice::from_raw_parts_mut(argument, length as usize) };
    let at = |place: u64| usize::try_from(place).ok().filter(|_| place != u64::MAX);
    gpu.command(object, command, argument, at(taken), at(made))
        .unwrap_or_else(|e| errno_of(&e))
}
}

kernel_abi! {
fn pass_device(thread: u64, fd: u64, object: u64, rights: u64) -> i64 {
    let (Some(spaces), Some(gpu), Some(thread)) = (spaces(), gpu(), thread.checked_sub(1)) else {
        return NOT_PASSED;
    };
    match gpu.file(object) {
        Some(file) => spaces.pass_file(thread, fd, &file, rights as u8),
        None => -i64::from(libc_errno::EBADF),
    }
}
}

kernel_abi! {
fn device_map(
    thread: u64,
    address: u64,
    length: u64,
    object: u64,
    offset: u64,
    access: u64,
) -> i64 {
    let (Some(spaces), Some(gpu), Some(thread)) = (spaces(), gpu(), thread.checked_sub(1)) else {
        return NOT_PASSED;
    };
    match gpu.file(object) {
        Some(file) => spaces.map_file(thread, address, length, &file, offset, access),
        None => -i64::from(libc_errno::EBADF),
    }
}
}

kernel_abi! {
fn device_unmap(space: u64, address: u64, length: u64) {
    if let (Some(spaces), Some(space)) = (spaces(), space.checked_sub(1)) {
        spaces.unmap_file(space, address, length);
    }
}
}

kernel_abi! {
fn device_seek(object: u64, offset: i64, whence: u64) -> i64 {
    match gpu() {
        Some(gpu) => gpu
            .seek(object, offset, whence as u32)
            .unwrap_or_else(|e| errno_of(&e)),
        None => -i64::from(libc_errno::EBADF),
    }
}
}

kernel_abi! {
fn device_window(object: u64, offset: u64, length: u64, write: u64) -> u64 {
    gpu()
        .and_then(|gpu| gpu.window(object, offset, length, write != 0).ok())
        .map_or(0, |at| at as u64)
}
}

kernel_abi! {
fn device_window_close(address: u64, length: u64) {
    if let Some(gpu) = gpu() {
        // SAFETY: the kernel says what device_window gave it, once, and uses it no more.
        unsafe { gpu.close_window(address as *mut u8, length) };
    }
}
}

kernel_abi! {
fn device_ready(object: u64, events: u64, watch: u64) -> u64 {
    gpu().map_or(0, |gpu| {
        u64::from(gpu.ready(object, events as u32, watch != 0))
    })
}
}

kernel_abi! {
fn device_news(objects: *mut u64, capacity: u64) -> u64 {
    // SAFETY: the kernel passes room of its own that nothing else uses meanwhile.
    let objects = unsafe { std::slice::from_raw_parts_mut(objects, capacity as usize) };
    gpu().map_or(0, |gpu| gpu.news(objects) as u64)
}
}

kernel_abi! {
fn device_give(thread: u64, object: u64) -> i64 {
    let (Some(spaces), Some(gpu), Some(thread)) = (spaces(), gpu(), thread.checked_sub(1)) else {
        return NOT_PASSED;
    };
    match gpu.file(object) {
        Some(file) => spaces.give_file(thread, &file),
        None => -i64::from(libc_errno::EBADF),
    }
}
}

kernel_abi! {
fn device_start(thread: u64, number: u64, arguments: *const u64) -> i64 {
    let (Some(spaces), Some(thread)) = (spaces(), thread.checked_sub(1)) else {
        return NOT_PASSED;
    };
    let mut words = [0u64; 6];
    for (at, word) in words.iter_mut().enumerate() {
        // SAFETY: the kernel passes 6 words of its own.
        *word = unsafe { arguments.add(at).read() };
    }
    spaces.call_away(thread, number, words)
}
}

kernel_abi! {
fn futex_start(
    thread: u64,
    number: u64,
    arguments: *const u64,
    place: u64,
    until: *const u64,
) -> i64 {
    let (Some(spaces), Some(thread)) = (spaces(), thread.checked_sub(1)) else {
        return NOT_PASSED;
    };
    // SAFETY: the kernel passes 6 words and 2 words of its own.
    let (arguments, until) = unsafe {
        (
            arguments.cast::<[u64; 6]>().read(),
            until.cast::<[u64; 2]>().read(),
        )
    };
    spaces.futex_away(thread, number, arguments, place, until)
}
}

kernel_abi! {
fn device_called(thread: u64) -> i64 {
    match (spaces(), thread.checked_sub(1)) {
        (Some(spaces), Some(thread)) => spaces.called(thread),
        _ => NOT_PASSED,
    }
}
}

kernel_abi! {
fn device_drop(thread: u64, own: u64) {
    if let (Some(spaces), Some(thread)) = (spaces(), thread.checked_sub(1)) {
        spaces.drop_own(thread, own);
    }
}
}

kernel_abi! {
fn device_fetch(thread: u64, fd: u64) -> i64 {
    let (Some(spaces), Some(gpu), Some(thread)) = (spaces(), gpu(), thread.checked_sub(1)) else {
        return NOT_PASSED;
    };
    let file = match spaces.fetch_file(thread, fd) {
        Ok(file) => file,
        Err(error) => return errno_of(&error),
    };
    // Only a fence or a buffer leaves the process: the number is what the program's memory says, and
    // what is there may be anything else of the process's, which stays.
    match gpu.adopt_made(file) {
        Ok(object) => {
            spaces.drop_own(thread, fd);
            object as i64
        }
        Err(error) => errno_of(&error),
    }
}
}

kernel_abi! {
fn device_eventfd() -> i64 {
    match gpu() {
        Some(gpu) => gpu
            .eventfd()
            .map_or_else(|e| errno_of(&e), |object| object as i64),
        None => -i64::from(libc_errno::ENODEV),
    }
}
}

kernel_abi! {
fn device_fenced(object: u64, commands: *mut u64, capacity: u64) -> u64 {
    let fenced = gpu().map(|gpu| gpu.fenced(object)).unwrap_or_default();
    let count = fenced.len().min(capacity as usize);
    for (at, command) in fenced.iter().take(count).enumerate() {
        // SAFETY: the kernel passes room of its own for `capacity` words.
        unsafe { commands.add(at).write(u64::from(*command)) };
    }
    count as u64
}
}

kernel_abi! {
fn device_fences(
    object: u64,
    command: u64,
    argument: *const u8,
    length: u64,
    spots: *mut u64,
) -> u64 {
    let (Some(gpu), Ok(command)) = (gpu(), u32::try_from(command)) else {
        return 0;
    };
    if length > COMMAND_ROOM {
        return 0;
    }
    // SAFETY: the kernel passes `length` bytes of its own.
    let argument = unsafe { std::slice::from_raw_parts(argument, length as usize) };
    let Some(fences) = gpu.fences(object, command, argument) else {
        return 0;
    };
    let word = |at: Option<usize>| at.map_or(u64::MAX, |at| at as u64);
    let (pointer, field) = fences
        .made_through
        .map_or((None, None), |(pointer, field)| {
            (Some(pointer), Some(field))
        });
    for (at, value) in [
        word(fences.taken),
        word(fences.made),
        word(pointer),
        word(field),
    ]
    .into_iter()
    .enumerate()
    {
        // SAFETY: the kernel passes room of its own for 4 words.
        unsafe { spots.add(at).write(value) };
    }
    if fences.here {
        2
    } else {
        1
    }
}
}

kernel_abi! {
fn device_facts(minor: u64, text: *mut u8, capacity: u64) -> i64 {
    let Some(gpu) = gpu() else {
        return -i64::from(libc_errno::ENODEV);
    };
    let facts = match u32::try_from(minor) {
        Ok(minor) => gpu.facts(minor),
        Err(_) => return -i64::from(libc_errno::ENODEV),
    };
    match facts {
        Ok(facts) if facts.len() as u64 <= capacity => {
            // SAFETY: the kernel passes room of its own for `capacity` bytes.
            unsafe { std::ptr::copy_nonoverlapping(facts.as_ptr(), text, facts.len()) };
            facts.len() as i64
        }
        Ok(_) => -i64::from(libc_errno::EINVAL),
        Err(error) => errno_of(&error),
    }
}
}

/// The guest's error numbers the memory pressure and device calls answer with, which are
/// Linux's on every host.
mod libc_errno {
    pub const ENOENT: i32 = 2;
    pub const EBADF: i32 = 9;
    pub const ENODEV: i32 = 19;
    pub const EINVAL: i32 = 22;
    pub const EOPNOTSUPP: i32 = 95;
}

/// An address of the network, as `struct hosted_address` has it.
#[repr(C)]
#[derive(Clone, Copy)]
struct Address {
    bytes: [u8; 16],
    scope: u32,
    port: u16,
    ipv6: u16,
}

impl Address {
    fn get(&self) -> SocketAddr {
        if self.ipv6 != 0 {
            SocketAddrV6::new(self.bytes.into(), self.port, 0, self.scope).into()
        } else {
            let [a, b, c, d, ..] = self.bytes;
            (Ipv4Addr::new(a, b, c, d), self.port).into()
        }
    }

    fn of(address: SocketAddr) -> Self {
        let mut bytes = [0; 16];
        let mut scope = 0;
        // A socket for both kinds says the one in terms of the other.
        let ip = address.ip().to_canonical();
        let address = match ip {
            IpAddr::V4(_) => (ip, address.port()).into(),
            IpAddr::V6(_) => address,
        };
        match address {
            SocketAddr::V4(it) => bytes[..4].copy_from_slice(&it.ip().octets()),
            SocketAddr::V6(it) => {
                bytes = it.ip().octets();
                scope = it.scope_id();
            }
        }
        Self {
            bytes,
            scope,
            port: address.port(),
            ipv6: address.is_ipv6().into(),
        }
    }
}

/// EACCES, for a process the host gives no socket.
const NO_SOCKET: i64 = -13;

/// ENOBUFS, as where a queue on a packet's way is full: more is asked of the process that answers
/// than it takes.
const FULL: i64 = -105;

/// What the kernel hears when who answers names, or finds the way through a proxy, is not asked.
fn not_asked(error: std::io::Error) -> i64 {
    match error.kind() {
        std::io::ErrorKind::WouldBlock => FULL,
        _ => NO_SOCKET,
    }
}

/// What a call says that takes a socket of the process's while the thread has none ready: this and
/// the kind, negative (HOSTED_SOCKET_WANTED). It is no error number, which go up to 4095.
const SOCKET_WANTED: i64 = 8192;

/// The kind of a socket, as the kernel has it (HOSTED_SOCKET_IPV6 and those after it).
fn kind_of(bits: u64) -> SocketKind {
    SocketKind {
        ipv6: bits & 1 != 0,
        datagrams: bits & 2 != 0,
        echoes: bits & 4 != 0,
    }
}

/// What a call returns that has no socket of this `kind` ([`Spaces::socket`]), for `error`.
fn no_socket(error: &std::io::Error, kind: SocketKind) -> i64 {
    if error.kind() != std::io::ErrorKind::WouldBlock {
        return NO_SOCKET;
    }
    wanted_word(kind)
}

fn wanted_word(kind: SocketKind) -> i64 {
    let bits = [kind.ipv6, kind.datagrams, kind.echoes].map(i64::from);
    -(SOCKET_WANTED + bits[0] + bits[1] * 2 + bits[2] * 4)
}

/// From which bit on a call that takes several sockets says how many for IPv4 and for IPv6
/// (HOSTED_SOCKET_COUNT4 and HOSTED_SOCKET_COUNT6), and how many that may be.
const WANTED_IPV4: u32 = 4;
const WANTED_IPV6: u32 = 16;
const MOST_WANTED: u64 = 0xfff;

kernel_abi! {
fn socket_get(thread: u64, kind: u64) -> i64 {
    let (Some(spaces), Some(thread)) = (spaces(), thread.checked_sub(1)) else {
        return NO_SOCKET;
    };
    let one = kind_of(kind);
    let counts = [WANTED_IPV4, WANTED_IPV6].map(|from| (kind >> from & MOST_WANTED) as usize);
    let all = match counts {
        [0, 0] => spaces.make_socket(thread, one),
        // Those of the one kind are there before one of the other is asked for.
        [ipv4, ipv6] => [(false, ipv4), (true, ipv6)]
            .into_iter()
            .try_fold(true, |made, (ipv6, count)| match made && count > 0 {
                true => spaces.make_several(thread, SocketKind { ipv6, ..one }, count),
                false => Ok(made),
            }),
    };
    match all {
        Ok(made) => i64::from(!made),
        Err(_) => NO_SOCKET,
    }
}
}

kernel_abi! {
fn socket_connect(thread: u64, from: *const Address, to: *const Address) -> i64 {
    // SAFETY: the kernel passes addresses it keeps until this returns, and null for none.
    let (from, to) = unsafe { (from.as_ref(), (*to).get()) };
    let (Some(links), Some(spaces), Some(thread)) = (links(), spaces(), thread.checked_sub(1))
    else {
        return NO_SOCKET;
    };
    let kind = SocketKind {
        ipv6: to.is_ipv6(),
        datagrams: false,
        echoes: false,
    };
    let socket = match spaces.socket(thread, kind) {
        Ok(socket) => socket,
        Err(error) => return no_socket(&error, kind),
    };
    match links.connect(socket, from.map(Address::get), to) {
        Ok(link) => link as i64,
        Err(error) => -i64::from(error),
    }
}
}

kernel_abi! {
/// What the guest forwards to `to`: a connection, or a socket for datagrams or for echo requests to
/// anyone.
fn forward_open(thread: u64, to: *const Address, what: u64) -> i64 {
    // SAFETY: the kernel passes an address it keeps until this returns.
    let to = unsafe { (*to).get() };
    let (Some(links), Some(spaces), Some(thread)) = (links(), spaces(), thread.checked_sub(1))
    else {
        return NO_SOCKET;
    };
    let kind = SocketKind {
        ipv6: to.is_ipv6(),
        datagrams: what == FORWARD_DATAGRAMS,
        echoes: what == FORWARD_ECHOES,
    };
    let Ok(later) = spaces.sockets(thread, kind) else {
        return NO_SOCKET;
    };
    match what {
        FORWARD_DATAGRAMS => links.datagrams_later(kind.ipv6, &later) as i64,
        FORWARD_ECHOES => links.echoes_later(kind.ipv6, &later) as i64,
        _ => (links.connect_later(to, &later))
            .map_or_else(|error| -i64::from(error), |link| link as i64),
    }
}
}

/// What [`forward_open`] is asked for, beside a connection (`HOSTED_FORWARD_*`).
const FORWARD_DATAGRAMS: u64 = 1;
const FORWARD_ECHOES: u64 = 2;

kernel_abi! {
/// This side's address. -ENOTCONN while there is none.
fn socket_here(link: u64, here: *mut Address) -> i64 {
    let Some(known) = links().and_then(|links| links.here(link)) else {
        return -107;
    };
    // SAFETY: the kernel passes room of its own to be written.
    unsafe { *here = Address::of(known) };
    0
}
}

kernel_abi! {
fn datagram_open(thread: u64, at: *const Address, wanted: u64) -> i64 {
    // SAFETY: the kernel passes an address it keeps until this returns.
    let at = unsafe { (*at).get() };
    let Some(links) = links() else {
        return NO_SOCKET;
    };
    let takes = Takes::new(thread, true);
    let wanted = Wanted {
        exact: wanted & 1 != 0,
        shared: wanted & 2 != 0,
        ipv6_alone: wanted & 4 != 0,
        serves: wanted & 8 != 0,
    };
    let opened = match links.datagrams_ruled(at, wanted, || takes.make()) {
        Some(opened) => opened,
        None => match takes.first(at.is_ipv6()) {
            Ok(socket) => links.datagrams_with(socket, at, wanted, || takes.make()),
            Err(said) => return said,
        },
    };
    match opened {
        Ok(link) => link as i64,
        Err(error) => takes.says(error),
    }
}
}

kernel_abi! {
fn datagram_peer(thread: u64, link: u64, to: *const Address) -> i64 {
    // SAFETY: the kernel passes an address it keeps until this returns, or null for none.
    let to = unsafe { to.as_ref() }.map(Address::get);
    let takes = Takes::new(thread, true);
    let now = |ipv6| takes.one(ipv6);
    links()
        .map_or(Ok(()), |links| links.peer_with(link, to, takes.called(&now)))
        .map_or_else(|error| takes.says(error), |()| 0)
}
}

kernel_abi! {
fn datagram_send(
    thread: u64,
    link: u64,
    to: *const Address,
    bytes: *const u8,
    length: u64,
) -> i64 {
    // SAFETY: the kernel passes an address and bytes it keeps until this returns, and null for
    // no address.
    let (to, bytes) = unsafe {
        (
            to.as_ref().map(Address::get),
            std::slice::from_raw_parts(bytes, length as usize),
        )
    };
    let takes = Takes::new(thread, true);
    let now = |ipv6| takes.one(ipv6);
    links()
        .map_or(Ok(()), |links| links.send_with(link, to, bytes, takes.called(&now)))
        .map_or_else(|error| takes.says(error), |()| 0)
}
}

kernel_abi! {
fn datagram_receive(link: u64, to: *mut u8, room: u64, from: *mut Address) -> i64 {
    // SAFETY: the kernel passes room of its own that nothing else uses meanwhile.
    let to = unsafe { std::slice::from_raw_parts_mut(to, room as usize) };
    match links().map(|links| links.receive(link, to)) {
        Some(Ok((length, whose))) => {
            // SAFETY: as above.
            unsafe { *from = Address::of(whose) };
            length as i64
        }
        Some(Err(error)) => -i64::from(error),
        None => -i64::from(crate::datagrams::AGAIN),
    }
}
}

kernel_abi! {
fn datagram_group(thread: u64, link: u64, group: *const Address, join: u64) -> i64 {
    // SAFETY: the kernel passes an address it keeps until this returns.
    let group = unsafe { *group };
    let takes = Takes::new(thread, true);
    let now = |ipv6| takes.one(ipv6);
    let (at, join) = (group.get().ip(), join != 0);
    links()
        .map_or(Ok(()), |links| links.group_with(link, at, group.scope, join, takes.called(&now)))
        .map_or_else(|error| takes.says(error), |()| 0)
}
}

kernel_abi! {
fn socket_bind(thread: u64, at: *const Address, ipv6_alone: u64) -> i64 {
    // SAFETY: the kernel passes an address it keeps until this returns.
    let at = unsafe { (*at).get() };
    let Some(links) = links() else {
        return NO_SOCKET;
    };
    let takes = Takes::new(thread, false);
    let bound = match links.bind_ruled(at, ipv6_alone != 0, || takes.make()) {
        Some(bound) => bound,
        None => match takes.first(at.is_ipv6()) {
            Ok(socket) => links.bind_with(socket, at, ipv6_alone != 0, || takes.make()),
            Err(said) => return said,
        },
    };
    match bound {
        Ok(place) => place as i64,
        Err(error) => takes.says(error),
    }
}
}

/// A socket of the guest thread's process for who comes to `place` next: `None` on a host that
/// makes that socket itself, and for a place that has them made when it needs them. When the thread
/// has none, what the kernel's call returns.
fn socket_for(links: &Links, takes: &Takes, place: u64) -> Result<Option<usize>, i64> {
    let ipv6 = links.ipv6(place).ok_or(NO_SOCKET)?;
    if links.is_apart(place, || takes.later()) || !links.takes_sockets_for_listens() {
        return Ok(None);
    }
    takes.first(ipv6).map(Some)
}

kernel_abi! {
fn socket_listen(thread: u64, place: u64, backlog: u64) -> i64 {
    let Some(links) = links() else {
        return NO_SOCKET;
    };
    if links.serve(place) {
        return 0;
    }
    let takes = Takes::new(thread, false);
    let socket = match socket_for(links, &takes, place) {
        Ok(socket) => socket,
        Err(said) => return said,
    };
    let now = |ipv6| takes.one(ipv6);
    links
        .listen_with(
            place,
            socket,
            backlog.try_into().unwrap_or(i32::MAX),
            takes.called(&now),
        )
        .map_or_else(|error| takes.says(error), |()| 0)
}
}

kernel_abi! {
fn socket_user(place: u64, user: u64) {
    if let (Some(links), Ok(user)) = (links(), user.try_into()) {
        links.listens_for(place, user);
    }
}
}

kernel_abi! {
fn socket_program(
    place: u64,
    group: *const u8,
    group_length: u64,
    program: *const u8,
    length: u64,
) {
    // SAFETY: the kernel passes two names of these lengths that it keeps until this returns.
    let [group, program] = [(group, group_length), (program, length)]
        .map(|(text, length)| unsafe { std::slice::from_raw_parts(text, length as usize) });
    if let Some(links) = links() {
        links.listens_as(
            place,
            &String::from_utf8_lossy(group),
            &String::from_utf8_lossy(program),
        );
    }
}
}

kernel_abi! {
fn proxy_open(thread: u64) -> i64 {
    let (Some(links), Some(spaces), Some(thread)) = (links(), spaces(), thread.checked_sub(1))
    else {
        return NO_SOCKET;
    };
    (spaces.proxy(thread))
        .and_then(|(pipe, fetch)| links.through(pipe, fetch))
        .map_or_else(not_asked, |link| link as i64)
}
}

kernel_abi! {
fn names_open(thread: u64, datagrams: u64) -> i64 {
    let (Some(links), Some(spaces), Some(thread)) = (links(), spaces(), thread.checked_sub(1))
    else {
        return NO_SOCKET;
    };
    (spaces.names(thread, datagrams != 0))
        .and_then(|pipe| links.over(pipe))
        .map_or_else(not_asked, |link| link as i64)
}
}

/// An echo request of ICMP, or what came back for one, as the kernel's `struct hosted_echo` lays
/// it out.
#[repr(C)]
struct Echo {
    peer: Address,
    target: Address,
    sequence: u16,
    ttl: u8,
    tos: u8,
    dont_fragment: u8,
    kind: u8,
    code: u8,
    options_length: u8,
    info: u32,
    room: u32,
    options: [u8; OPTIONS],
}

/// The host's side of echo requests of IPv4 or of IPv6 (`ipv6`) for the guest thread `thread`
/// (counted from 1): a handle that its process opens, so that to the host it is that program
/// that sends them.
fn asker(thread: u64, ipv6: bool) -> Result<Box<dyn crate::echoes::Asker>, i32> {
    let (Some(spaces), Some(thread)) = (spaces(), thread.checked_sub(1)) else {
        return Err(-NO_SOCKET as i32);
    };
    let kind = SocketKind {
        ipv6,
        datagrams: false,
        echoes: true,
    };
    let handle = (spaces.socket(thread, kind)).map_err(|error| -no_socket(&error, kind) as i32)?;
    crate::echoes::asker(handle, ipv6)
}

kernel_abi! {
fn echo_open(thread: u64, ipv6: u64) -> i64 {
    let Some(links) = links() else {
        return NO_SOCKET;
    };
    match asker(thread, ipv6 != 0) {
        Ok(asker) => links.echoes(asker) as i64,
        Err(error) => -i64::from(error),
    }
}
}

kernel_abi! {
fn echo_send(
    link: u64,
    thread: u64,
    echo: *const Echo,
    bytes: *const u8,
    length: u64,
) -> i64 {
    // SAFETY: the kernel passes a request and bytes it keeps until this returns.
    let (echo, bytes) = unsafe { (&*echo, std::slice::from_raw_parts(bytes, length as usize)) };
    let request = Request {
        to: echo.peer.get(),
        sequence: echo.sequence,
        hops: echo.ttl,
        tos: echo.tos,
        whole: echo.dont_fragment != 0,
        options: echo.options,
        options_length: usize::from(echo.options_length).min(OPTIONS),
        room: echo.room as usize,
    };
    let ipv6 = request.to.is_ipv6();
    links()
        .map_or(Ok(()), |links| {
            links.echo(link, &request, bytes, &mut || asker(thread, ipv6))
        })
        .map_or_else(|error| -i64::from(error), |()| 0)
}
}

kernel_abi! {
fn echo_receive(link: u64, echo: *mut Echo, to: *mut u8, room: u64) -> i64 {
    let came = match links().map(|links| links.echoed(link)) {
        Some(Ok(came)) => came,
        Some(Err(error)) => return -i64::from(error),
        None => return -i64::from(crate::echoes::AGAIN),
    };
    let (kind, code, info) = match came.what {
        What::Reply => (What::reply_kind(came.to.is_ipv6()), 0, 0),
        What::Error { kind, code, info } => (kind, code, info),
    };
    let length = came.bytes.len().min(room as usize);
    let mut options = [0; OPTIONS];
    let carried = came.options.len().min(OPTIONS);
    options[..carried].copy_from_slice(&came.options[..carried]);
    // SAFETY: the kernel passes room of its own that nothing else uses meanwhile, `room` bytes
    // of it for the answer's.
    unsafe {
        std::ptr::copy_nonoverlapping(came.bytes.as_ptr(), to, length);
        *echo = Echo {
            peer: Address::of(came.from),
            target: Address::of(came.to),
            sequence: came.sequence,
            ttl: came.hops,
            tos: 0,
            dont_fragment: 0,
            kind,
            code,
            options_length: carried as u8,
            info,
            room: 0,
            options,
        };
    }
    length as i64
}
}

kernel_abi! {
fn socket_accept(thread: u64, place: u64, from: *mut Address) -> i64 {
    let nobody = -i64::from(crate::listens::AGAIN);
    let Some(links) = links() else {
        return nobody;
    };
    // One that lacks a socket at an address has it made by whoever asks.
    if links.state(place) & BYTES == 0 && !links.is_behind(place) {
        return nobody;
    }
    let takes = Takes::new(thread, false);
    let socket = match socket_for(links, &takes, place) {
        Ok(socket) => socket,
        Err(said) => return said,
    };
    let now = |ipv6| takes.one(ipv6);
    match links.accept_with(place, socket, takes.called(&now)) {
        Ok((link, whose)) => {
            // SAFETY: the kernel passes room of its own to be written.
            unsafe { *from = Address::of(whose) };
            link as i64
        }
        Err(error) => takes.says(error),
    }
}
}

kernel_abi! {
fn link_error(link: u64) -> i64 {
    links().map_or(0, |links| links.error(link).into())
}
}

kernel_abi! {
fn link_counts(link: u64, came: *mut u64, waits: *mut u64) {
    let counts = links().map_or((0, 0), |links| links.counts(link));
    // SAFETY: the kernel passes words of its own to be written.
    unsafe {
        *came = counts.0 as u64;
        *waits = counts.1 as u64;
    }
}
}

kernel_abi! {
fn link_finish(link: u64) {
    if let Some(links) = links() {
        links.finish(link);
    }
}
}

kernel_abi! {
fn link_set(link: u64, which: u64, value: u64) {
    let setting = match which {
        1 => Setting::NoDelay(value != 0),
        2 => Setting::KeepAlive((value != 0).then_some(KeepAlive {
            quiet: value as u32,
            again: u32::from((value >> 32) as u16),
            questions: u32::from((value >> 48) as u8),
        })),
        3 => Setting::Reset,
        4 => Setting::Whole(value != 0),
        5 => Setting::Broadcast(value != 0),
        6 | 7 => Setting::Group(Group {
            ipv6: which == 7,
            network: value as u32,
            hops: (value >> 32) as u8,
            here: value >> 40 != 0,
        }),
        _ => return,
    };
    if let Some(links) = links() {
        links.set(link, setting);
    }
}
}

fn time() -> Option<&'static Shared> {
    // SAFETY: `TIME` points at the `Shared` of the `run` that the calling thread is inside,
    // which outlives the kernel's call.
    unsafe { TIME.load(Ordering::Acquire).as_ref() }
}

kernel_abi! {
fn clock() -> u64 {
    time().map_or(0, Shared::clock)
}
}

/// The interrupt that tells the kernel whether it may use the processor's counter
/// ([`counter_state`]). Its first processor takes it.
const IRQ_CLOCK: u64 = 4096;

/// The processor's counter while a kernel runs that keeps its time with it. Null without one.
static COUNTER: AtomicPtr<Kept> = AtomicPtr::new(std::ptr::null_mut());

fn kept() -> Option<&'static Kept> {
    // SAFETY: `COUNTER` points at a value of the `run` that the calling thread is inside, which
    // outlives the kernel's call.
    unsafe { COUNTER.load(Ordering::Acquire).as_ref() }
}

kernel_abi! {
fn counter() -> u64 {
    kept().map_or(0, |kept| (kept.counter().now)())
}
}

kernel_abi! {
fn counter_state() -> u64 {
    kept().map_or(0, Kept::state)
}
}

kernel_abi! {
fn counter_left(state: u64) {
    if let Some(kept) = kept() {
        kept.left(state);
    }
}
}

kernel_abi! {
/// Nanoseconds since 1970 began by the host's own clock, 0 when it is set before then.
fn wall_clock() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()
        .and_then(|since| u64::try_from(since.as_nanos()).ok())
        .unwrap_or(0)
}
}

kernel_abi! {
fn timer(nanoseconds: u64) {
    if let Some(time) = time() {
        time.timer(nanoseconds);
    }
}
}

#[cfg(feature = "counts")]
thread_local! {
    static IDLED: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// How often the kernel's processor on the calling thread had nothing to do and waited, for a kernel
/// made to be tested.
#[cfg(feature = "counts")]
pub fn idled() -> u64 {
    IDLED.get()
}

kernel_abi! {
fn idle() {
    #[cfg(feature = "counts")]
    IDLED.set(IDLED.get() + 1);
    if let Some(time) = time() {
        time.idle(|| {
            if let Some(spaces) = spaces() {
                spaces.rests();
            }
        });
    }
}
}

/// The address spaces of the kernel in this process, found the same way as its output.
static SPACES: AtomicPtr<&'static dyn Spaces> = AtomicPtr::new(std::ptr::null_mut());

fn spaces() -> Option<&'static dyn Spaces> {
    // SAFETY: `SPACES` points at the reference that the `run_with` the calling thread is
    // inside keeps until the kernel has halted.
    unsafe { SPACES.load(Ordering::Acquire).as_ref().copied() }
}

/// The host's folders the kernel in this process has, found the same way as its output.
static FOLDERS: AtomicPtr<Folders> = AtomicPtr::new(std::ptr::null_mut());

/// What `call` answers, as the kernel takes it: the value, or the error's number, negative.
fn with_folders(call: impl FnOnce(&Folders) -> Result<u64, Errno>) -> i64 {
    const ENODEV: i64 = 19;
    // SAFETY: `FOLDERS` points at the value that the `run_with` the calling thread is inside
    // keeps until the kernel has halted.
    let Some(folders) = (unsafe { FOLDERS.load(Ordering::Acquire).as_ref() }) else {
        return -ENODEV;
    };
    match call(folders) {
        Ok(value) => value as i64,
        Err(why) => -i64::from(why),
    }
}

/// Has `length` bytes from `at` be there, if they are the kernel's memory. This process's code
/// need not ask: its touch is answered by [`touched`]. A call of the host fails instead.
fn ready(at: *const u8, length: u64) {
    if let Some(mapped) = mapped() {
        if let Some(at) = (at as u64).checked_sub(mapped.memory.address(0) as u64) {
            // Outside of the memory there is nothing to do, and a host that has no more to give
            // refuses the call these bytes are for.
            let _ = mapped.memory.commit(at, length);
        }
    }
}

/// Whether a read or a write at `address` that the host refused can be done now, as the kernel's
/// memory is committed when it is first touched.
///
/// The host reports the touch on the stack of the thread, at `stack`, and needs more of it than
/// the kernel's stacks have to spare. So the kernel has its memory committed as it allocates it,
/// and in a debug build a touch from one of its stacks that comes first is the fault it would
/// be if the stack had no room.
#[cfg(windows)]
pub(crate) fn touched(address: u64, stack: u64) -> io::Result<bool> {
    match mapped() {
        Some(mapped) if !(mapped.memory.holds(stack) && cfg!(debug_assertions)) => {
            Ok(mapped.memory.touched(address)? || mapped.window.touched(address)?)
        }
        _ => Ok(false),
    }
}

/// Whether the byte at `address` is one of the kernel's memory.
#[cfg(target_os = "linux")]
pub(crate) fn own_memory_holds(address: u64) -> bool {
    mapped().is_some_and(|mapped| mapped.memory.holds(address))
}

// Whether the host refused something the kernel panics without.
static REFUSED: AtomicBool = AtomicBool::new(false);

// Whether the host has no more memory to promise: set as it refuses some, and cleared once it
// promises some again. The kernel goes on meanwhile, and the end of a guest process is news to it.
static NO_ROOM: AtomicBool = AtomicBool::new(false);

/// The interrupt that tells the kernel, after a refusal, that a guest process is gone and the host
/// may have memory again. Its first processor takes it.
const IRQ_ROOM: u64 = 32768;

/// Keeps in mind whether the host has more memory to promise, and says so.
fn note_room(room: bool) -> bool {
    // Nearly every call finds it as it was: the word is shared by all processors.
    if NO_ROOM.load(Ordering::Acquire) == room {
        NO_ROOM.store(!room, Ordering::Release);
    }
    room
}

/// Whether `done` is no refusal of the host's for want of memory. What else fails is not one, and a
/// touch of the memory says so.
fn promised(done: &io::Result<()>) -> bool {
    note_room(!matches!(done, Err(why) if dsx_memory::refusal::is_refusal(why)))
}

/// Whether the kernel that ran last panicked as the host refused it what it cannot go on
/// without: the host's failure, not the kernel's.
pub fn host_refused() -> bool {
    REFUSED.load(Ordering::Acquire) || NO_ROOM.load(Ordering::Acquire)
}

/// Notes a refusal of the host's own, which carries the host's number for it. What the kernel
/// asked for wrongly carries none, and is the kernel's failure. For the calls whose failure the
/// kernel answers with a panic alone.
fn note_refusal(done: io::Result<()>) -> io::Result<()> {
    if matches!(&done, Err(why) if why.raw_os_error().is_some()) {
        REFUSED.store(true, Ordering::Release);
    }
    done
}

/// Whether a read or a write at `address` that the host refused can be done now: a piece of the
/// kernel's memory with no page in use is not there, and is made as it is touched. The host reports
/// the touch on a stack of its own, so one from the kernel's stacks is like any other.
#[cfg(target_os = "macos")]
pub(crate) fn touched(address: u64) -> bool {
    mapped().is_some_and(|mapped| mapped.memory.touched(address) || mapped.window.touched(address))
}

/// Whether what the host wrote on the thread's stack when its code was at `stack`, down to `here`,
/// went past the end of one of the kernel's stacks, into memory that is something else's.
#[cfg(windows)]
pub(crate) fn passed_the_stack(stack: u64, here: u64) -> bool {
    /// What the host's handler takes itself below `here`.
    const HANDLER: u64 = 2 << 10;
    crate::interrupt::stack_start(stack).is_some_and(|start| here.saturating_sub(HANDLER) < start)
}

/// The `length` bytes of the kernel's own at `at`, for as long as its call lasts.
///
/// # Safety
///
/// The kernel keeps them and does not write them until its call returns.
unsafe fn given<'a>(at: *const u8, length: u64) -> &'a [u8] {
    ready(at, length);
    // SAFETY: the caller's contract.
    unsafe { std::slice::from_raw_parts(at, length as usize) }
}

/// As [`given`], for bytes the host writes.
///
/// # Safety
///
/// The kernel keeps them and does not use them until its call returns.
unsafe fn room<'a>(at: *mut u8, length: u64) -> &'a mut [u8] {
    ready(at, length);
    // SAFETY: the caller's contract.
    unsafe { std::slice::from_raw_parts_mut(at, length as usize) }
}

kernel_abi! {
fn folder_find(name: *const u8, length: u64) -> i64 {
    with_folders(|folders| {
        // SAFETY: the kernel passes bytes it keeps until this returns.
        let name = unsafe { given(name, length) };
        folders
            .find(&String::from_utf8_lossy(name))
            .map(|number| number as u64)
    })
}
}

kernel_abi! {
fn folder_space(
    folder: u64,
    path: *const u8,
    length: u64,
    total: *mut u64,
    free: *mut u64,
) -> i64 {
    with_folders(|folders| {
        // SAFETY: the kernel passes bytes it keeps until this returns.
        let space = folders.space(folder as usize, unsafe { given(path, length) })?;
        // SAFETY: the kernel passes two words of its own to be written.
        unsafe {
            *total = space.0;
            *free = space.1;
        }
        Ok(0)
    })
}
}

kernel_abi! {
fn file_look(folder: u64, path: *const u8, length: u64, about: *mut About) -> i64 {
    with_folders(|folders| {
        // SAFETY: the kernel passes bytes it keeps until this returns.
        let found = folders.look(folder as usize, unsafe { given(path, length) })?;
        // SAFETY: the kernel passes a structure of its own to be written.
        unsafe { *about = found };
        Ok(0)
    })
}
}

kernel_abi! {
fn file_open(
    folder: u64,
    path: *const u8,
    length: u64,
    how: u64,
    about: *mut About,
    open: *mut u64,
) -> i64 {
    with_folders(|folders| {
        // SAFETY: the kernel passes bytes it keeps until this returns.
        let path = unsafe { given(path, length) };
        let (number, found) = folders.open(folder as usize, path, how as u32)?;
        // SAFETY: the kernel passes a structure and a word of its own to be written.
        unsafe {
            *about = found;
            *open = number;
        }
        Ok(0)
    })
}
}

kernel_abi! {
fn file_close(open: u64) {
    with_folders(|folders| {
        folders.close(open);
        Ok(0)
    });
}
}

kernel_abi! {
fn file_about(open: u64, about: *mut About) -> i64 {
    with_folders(|folders| {
        let found = folders.about(open)?;
        // SAFETY: the kernel passes a structure of its own to be written.
        unsafe { *about = found };
        Ok(0)
    })
}
}

kernel_abi! {
fn file_read(open: u64, at: u64, bytes: *mut u8, length: u64) -> i64 {
    with_folders(|folders| {
        // SAFETY: the kernel passes room of its own that nothing else uses meanwhile.
        let read = folders.read(open, at, unsafe { room(bytes, length) })?;
        Ok(read as u64)
    })
}
}

/// A place that the host reads into, as the kernel has it (`struct hosted_part`).
#[repr(C)]
struct Part {
    at: *mut u8,
    length: u64,
}

kernel_abi! {
fn file_read_parts(open: u64, at: u64, parts: *const Part, count: u64) -> i64 {
    with_folders(|folders| {
        // SAFETY: the kernel passes that many of its own and keeps them until this returns.
        let parts = unsafe { std::slice::from_raw_parts(parts, count as usize) };
        let mut parts: Vec<IoSliceMut<'_>> = (parts.iter())
            // SAFETY: each is room of the kernel's own that nothing else uses meanwhile.
            .map(|part| IoSliceMut::new(unsafe { room(part.at, part.length) }))
            .collect();
        Ok(folders.read_parts(open, at, &mut parts)? as u64)
    })
}
}

kernel_abi! {
fn file_list(open: u64, from: u64, names: *mut u8, length: u64) -> i64 {
    with_folders(|folders| {
        // SAFETY: the kernel passes room of its own that nothing else uses meanwhile.
        let written = folders.list(open, from, unsafe { room(names, length) })?;
        Ok(written as u64)
    })
}
}

kernel_abi! {
fn file_write(open: u64, at: u64, bytes: *const u8, length: u64) -> i64 {
    with_folders(|folders| {
        // SAFETY: the kernel passes bytes it keeps until this returns.
        let written = folders.write(open, at, unsafe { given(bytes, length) })?;
        Ok(written as u64)
    })
}
}

kernel_abi! {
fn file_resize(open: u64, size: u64) -> i64 {
    with_folders(|folders| folders.resize(open, size).map(|()| 0))
}
}

kernel_abi! {
fn file_sector(open: u64) -> i64 {
    with_folders(|folders| folders.sector(open))
}
}

kernel_abi! {
fn file_sync(open: u64) -> i64 {
    let started = std::time::Instant::now();
    let synced = with_folders(|folders| folders.sync(open).map(|()| 0));
    FILE_SYNCS.add(started.elapsed());
    synced
}
}

/// How long the host takes to put a file of a folder or a disk on its disk: an fsync of the
/// guest, or a flush of its disks.
static FILE_SYNCS: crate::tally::Tally = crate::tally::Tally::new("host file sync us");

kernel_abi! {
fn file_make(
    folder: u64,
    path: *const u8,
    length: u64,
    kind: u64,
    about: *mut About,
) -> i64 {
    with_folders(|folders| {
        // SAFETY: the kernel passes bytes it keeps until this returns.
        let path = unsafe { given(path, length) };
        let made = folders.make(folder as usize, path, kind as u32)?;
        // SAFETY: the kernel passes a structure of its own to be written.
        unsafe { *about = made };
        Ok(0)
    })
}
}

kernel_abi! {
fn file_remove(folder: u64, path: *const u8, length: u64, kind: u64) -> i64 {
    with_folders(|folders| {
        // SAFETY: the kernel passes bytes it keeps until this returns.
        let path = unsafe { given(path, length) };
        folders
            .remove(folder as usize, path, kind as u32)
            .map(|()| 0)
    })
}
}

kernel_abi! {
fn file_rename(
    folder: u64,
    from: *const u8,
    from_length: u64,
    to: *const u8,
    to_length: u64,
    replace: u64,
) -> i64 {
    with_folders(|folders| {
        // SAFETY: the kernel passes bytes it keeps until this returns.
        let (from, to) = unsafe { (given(from, from_length), given(to, to_length)) };
        folders
            .rename(folder as usize, from, to, replace != 0)
            .map(|()| 0)
    })
}
}

kernel_abi! {
fn file_set_times(
    folder: u64,
    path: *const u8,
    length: u64,
    id: u64,
    read: i64,
    changed: i64,
) -> i64 {
    with_folders(|folders| {
        // SAFETY: the kernel passes bytes it keeps until this returns.
        let path = unsafe { given(path, length) };
        // The least number says that the time is to stay.
        let [read, changed] = [read, changed].map(|time| (time != i64::MIN).then_some(time));
        folders
            .set_times(folder as usize, path, id, read, changed)
            .map(|()| 0)
    })
}
}

kernel_abi! {
fn file_set_read_only(
    folder: u64,
    path: *const u8,
    length: u64,
    id: u64,
    on: u64,
) -> i64 {
    with_folders(|folders| {
        // SAFETY: the kernel passes bytes it keeps until this returns.
        let path = unsafe { given(path, length) };
        folders
            .set_read_only(folder as usize, path, id, on != 0)
            .map(|()| 0)
    })
}
}

kernel_abi! {
fn file_is_spelled(folder: u64, path: *const u8, length: u64) -> i64 {
    with_folders(|folders| {
        // SAFETY: the kernel passes bytes it keeps until this returns.
        let path = unsafe { given(path, length) };
        folders.is_spelled(folder as usize, path).map(u64::from)
    })
}
}

kernel_abi! {
fn file_links(folder: u64, drives: *const u8, length: u64) -> i64 {
    with_folders(|folders| {
        // SAFETY: the kernel passes bytes it keeps until this returns.
        let drives = unsafe { given(drives, length) };
        folders.show_links(folder as usize, drives).map(|()| 0)
    })
}
}

kernel_abi! {
fn file_link_read(folder: u64, path: *const u8, length: u64, text: *mut u8, capacity: u64) -> i64 {
    with_folders(|folders| {
        // SAFETY: the kernel passes bytes it keeps until this returns.
        let path = unsafe { given(path, length) };
        let found = folders.link_text(folder as usize, path)?;
        // SAFETY: the kernel passes room of its own that nothing else uses meanwhile.
        let into = unsafe { room(text, capacity) };
        let into = into.get_mut(..found.len()).ok_or(dsx_files::errno::ENAMETOOLONG)?;
        into.copy_from_slice(found.as_bytes());
        Ok(found.len() as u64)
    })
}
}

kernel_abi! {
fn file_link_make(
    folder: u64,
    path: *const u8,
    length: u64,
    text: *const u8,
    text_length: u64,
    about: *mut About,
) -> i64 {
    with_folders(|folders| {
        // SAFETY: the kernel passes bytes it keeps until this returns.
        let (path, text) = unsafe { (given(path, length), given(text, text_length)) };
        let made = folders.make_link(folder as usize, path, text)?;
        // SAFETY: the kernel passes a structure of its own to be written.
        unsafe { *about = made };
        Ok(0)
    })
}
}

kernel_abi! {
fn file_link(folder: u64, from: *const u8, from_length: u64, to: *const u8, to_length: u64) -> i64 {
    with_folders(|folders| {
        // SAFETY: the kernel passes bytes it keeps until this returns.
        let (from, to) = unsafe { (given(from, from_length), given(to, to_length)) };
        folders.link(folder as usize, from, to).map(|()| 0)
    })
}
}

kernel_abi! {
fn file_reserve(open: u64, at: u64, length: u64) -> i64 {
    with_folders(|folders| folders.reserve(open, at, length).map(|()| 0))
}
}

kernel_abi! {
fn file_clear(open: u64, at: u64, length: u64) -> i64 {
    with_folders(|folders| folders.clear(open, at, length))
}
}

kernel_abi! {
fn file_fill(open: u64, at: u64, length: u64) -> i64 {
    with_folders(|folders| folders.fill(open, at, length).map(|()| 0))
}
}

kernel_abi! {
fn file_skip(open: u64, from: u64, at: u64, length: u64) -> i64 {
    with_folders(|folders| folders.skip(open, from, at, length).map(|()| 0))
}
}

kernel_abi! {
fn file_hole(open: u64, at: u64, length: u64, past: *mut u64) -> i64 {
    with_folders(|folders| {
        let hole = folders.hole(open, at, length)?;
        // SAFETY: the kernel passes a word of its own to be written.
        unsafe { *past = hole.end };
        Ok(hole.start)
    })
}
}

/// The interrupt that tells the kernel that a piece of a file came that it asked for, or did not.
const IRQ_PIECES: u64 = 2097152;

kernel_abi! {
fn file_comes(open: u64) -> i64 {
    with_folders(|folders| folders.comes(open).map(u64::from))
}
}

kernel_abi! {
fn file_ready(open: u64, at: u64, length: u64, asked: *mut u64) -> i64 {
    with_folders(|folders| {
        // SAFETY: the kernel passes a word of its own that nothing else uses meanwhile.
        let ready = folders.ready(open, at, length, unsafe { &mut *asked })?;
        Ok(ready.map_or(0, |compared| compared + 1))
    })
}
}

/// The interrupt that tells the kernel that pieces of a file are to go.
const IRQ_GOES: u64 = 4194304;

kernel_abi! {
fn file_goes(open: u64, pieces: *mut u64, capacity: u64) -> i64 {
    with_folders(|folders| {
        // SAFETY: the kernel passes room of its own for so many numbers, which nothing else uses meanwhile.
        let pieces = unsafe { std::slice::from_raw_parts_mut(pieces, capacity as usize) };
        folders.goes(open, pieces).map(|count| count as u64)
    })
}
}

kernel_abi! {
fn file_left(open: u64, piece: u64, gone: u64) {
    with_folders(|folders| folders.left(open, piece, gone != 0).map(|()| 0));
}
}

kernel_abi! {
fn file_used(open: u64, piece: u64, ends: u64) {
    with_folders(|folders| folders.used(open, piece, ends != 0).map(|()| 0));
}
}

kernel_abi! {
fn file_waits(open: u64, number: u64, seen: u64, how: u64, name: *const u8) -> i64 {
    // SAFETY: the kernel passes text of its own that ends with a zero, which nothing changes meanwhile.
    let name = unsafe { std::ffi::CStr::from_ptr(name.cast()) };
    with_folders(|folders| {
        let closes = folders.waits(open, (number, seen), how, name.to_bytes())?;
        Ok(closes.into())
    })
}
}

kernel_abi! {
fn room_want(open: u64, folder: u64, bytes: u64) -> i64 {
    with_folders(|folders| folders.want_room(open, folder as usize, bytes))
}
}

kernel_abi! {
fn room_made(number: u64) -> i64 {
    let made = with_folders(|folders| {
        let made = folders.room_made(number);
        Ok(made.map_or(0, |made| if made { 1 } else { 2 }))
    });
    // One that nobody knows was not made.
    if made == 1 || made == 0 {
        made
    } else {
        -1
    }
}
}

/// The pages of files the kernel in this process has, found the same way as its output.
static SHOWN: AtomicPtr<Shown> = AtomicPtr::new(std::ptr::null_mut());

fn shown() -> Option<&'static Shown> {
    // SAFETY: `SHOWN` points at the value that the `run_with` the calling thread is inside
    // keeps until the kernel has halted.
    unsafe { SHOWN.load(Ordering::Acquire).as_ref() }
}

kernel_abi! {
fn file_show(open: u64, name: u64, from: u64, at: u64, write: u64) -> i64 {
    with_folders(|folders| {
        folders.with_file(open, |file| match shown() {
            Some(shown) => shown.show(name, file, from, at, write != 0),
            None => Err(io::ErrorKind::Unsupported.into()),
        })
    })
}
}

kernel_abi! {
fn file_hide(at: u64) {
    if let (Some(shown), Some(spaces)) = (shown(), spaces()) {
        // The host takes a view of its own away whenever it is asked. Should it not, showing
        // the next file in this place fails for the same reason, and the kernel hears that.
        let _ = shown.hide(at, spaces);
    }
}
}

kernel_abi! {
fn fault_continue(from: u64, to: u64, at: u64) {
    crate::fault::go_on(from, to, at);
}
}

kernel_abi! {
fn memory_try(to: u64, from: u64, length: u64) -> u64 {
    // The host refuses the copy of what is not there yet.
    ready(from as *const u8, length);
    ready(to as *const u8, length);
    crate::fault::try_copy(to, from, length).into()
}
}

kernel_abi! {
fn fault_entry(at: u64) {
    crate::interrupt::take_touches();
    crate::fault::ask_at(at);
}
}

kernel_abi! {
fn interrupt_entry(entry: u64, on: u64, out: u64, flags: u64, ret: u64) {
    crate::interrupt::told(entry, on, out, flags, ret);
}
}

/// The range of addresses the kernel maps its own memory in a second time, and the memory.
///
/// The kernel's code is code of this process, so an address the kernel maps a page at has to
/// show that page in this process: the kernel says so when it has changed its tables.
struct Mapped {
    window: Window,
    memory: Arc<Pool>,
}

static MAPPED: AtomicPtr<Mapped> = AtomicPtr::new(std::ptr::null_mut());

/// 1 when `act` was done to the `length` bytes from `address` of the kernel's own mappings.
fn own_memory(
    address: u64,
    length: u64,
    act: impl FnOnce(&dsx_memory::Window, u64, u64) -> std::io::Result<()>,
) -> u64 {
    let done = mapped().is_some_and(|mapped| {
        address
            .checked_sub(mapped.window.address() as u64)
            .is_some_and(|at| act(&mapped.window, at, length).is_ok())
    });
    u64::from(done)
}

fn mapped() -> Option<&'static Mapped> {
    // SAFETY: `MAPPED` points at the value that the `run_with` the calling thread is inside
    // keeps until the kernel has halted.
    unsafe { MAPPED.load(Ordering::Acquire).as_ref() }
}

/// Whether the page at `address`, of a host file shown to the kernel, is a page of zeros now,
/// after the host refused a touch of it because a program of the host cut the file short. The
/// same touch is then done again. A fault's handler calls it: it takes no lock and allocates
/// nothing.
#[cfg(unix)]
pub(crate) fn zero_cut_page(address: u64) -> bool {
    mapped().is_some_and(|mapped| mapped.memory.zero_cut_page(address))
}

kernel_abi! {
/// 1 when the `pages` pages of the kernel's memory from byte `at` are at `address` now, 0
/// when the host could not put them there or the kernel asked for what it does not have.
fn kernel_map(address: u64, pages: u64, at: u64, access: u32) -> u64 {
    let Some(mapped) = mapped() else {
        return 0;
    };
    let shown = address
        .checked_sub(mapped.window.address() as u64)
        .zip(pages.checked_mul(dsx_memory::PAGE))
        .is_some_and(|(place, len)| {
            let access = Access {
                read: true,
                write: access & ACCESS_WRITE != 0,
                execute: access & ACCESS_EXECUTE != 0,
            };
            // A touch through the window is not one the pool hears of.
            note_refusal(mapped.memory.commit(at, len).and_then(|()| {
                (mapped.window).show(place, &mapped.memory, at, len, access)
            }))
            .is_ok()
        });
    u64::from(shown)
}
}

kernel_abi! {
/// # Safety
///
/// `held` is room for `pages` bytes of the kernel's own, valid until this returns.
unsafe fn memory_held(at: u64, pages: u64, held: *mut u8) {
    // SAFETY: the caller's contract.
    let held = unsafe { std::slice::from_raw_parts_mut(held, pages as usize) };
    match mapped() {
        Some(mapped) => mapped.memory.pages_held(at, held),
        None => held.fill(0),
    }
    held_by_others(
        &HELD.lock().unwrap_or_else(|held| held.into_inner()),
        at,
        held,
    );
}
}

kernel_abi! {
/// 1 when the host has back the memory of the kernel's `len` bytes from byte `at`.
fn memory_free(at: u64, len: u64) -> u64 {
    let Some(mapped) = mapped() else {
        return 0;
    };
    #[cfg(windows)]
    {
        let Ok(gone) = mapped.memory.give_back(at, len) else {
            return 0;
        };
        // The processes that have one of those pieces let go of it too, and each of its own pages
        // that went: no piece is behind those.
        if let Some(spaces) = spaces() {
            spaces.pieces_gone(&gone);
        }
        #[cfg(feature = "counts")]
        crate::pressure::trial::memory_given_back(&mapped.memory, at, len);
        1
    }
    #[cfg(target_os = "macos")]
    {
        u64::from(give_back_from_all(&mapped.memory, at, len))
    }
    #[cfg(target_os = "linux")]
    u64::from(mapped.memory.discard(at, len).is_ok())
}
}

kernel_abi! {
/// 1 when the host has the memory of the kernel's `len` bytes from byte `at`, which the kernel goes on
/// using. It is called under a spinlock: nothing here waits for a guest process.
fn memory_empty(at: u64, len: u64) -> u64 {
    mapped().map_or(0, |mapped| u64::from(mapped.memory.empty(at, len).is_ok()))
}
}

kernel_abi! {
/// Takes the pieces away that hold nothing, each a pair of words: where it is, and which of its pages
/// are elsewhere. The second word of each that went is 0 then. How many went.
///
/// # Safety
///
/// `pieces` is `count` pairs of words of the kernel's own, valid until this returns.
unsafe fn pieces_away(pieces: *mut u64, count: u64) -> u64 {
    // SAFETY: the caller's contract.
    let pieces = unsafe { std::slice::from_raw_parts_mut(pieces.cast::<[u64; 2]>(), count as usize) };
    #[cfg(windows)]
    {
        let (Some(mapped), Some(spaces)) = (mapped(), spaces()) else {
            return 0;
        };
        spaces.pieces_away(pieces, &mut |at| {
            mapped.memory.give_back(at, dsx_memory::VIEW).ok()
        })
    }
    // Other hosts set nothing aside for a page that nothing is in.
    #[cfg(not(windows))]
    {
        let _ = pieces;
        0
    }
}
}

kernel_abi! {
/// The kernel's `length` bytes from byte `at`, whole pieces, are not the kernel's memory any
/// more: who holds those pieces still keeps what is in them, and the kernel gets new pieces there
/// when it touches them again.
fn memory_retire(at: u64, length: u64) {
    let Some(mapped) = mapped() else {
        return;
    };
    #[cfg(windows)]
    {
        let Ok(gone) = mapped.memory.retire(at, length) else {
            return;
        };
        // The processes that have one of those pieces let go of it too.
        if let (Some(spaces), false) = (spaces(), gone.is_empty()) {
            spaces.pieces_gone(&gone);
        }
    }
    // As on Windows, for those that were not lent.
    #[cfg(target_os = "macos")]
    if !give_back_from_all(&mapped.memory, at, length) {
        return;
    }
    // A piece that was lent is the pool's again, and the file it was in goes once every guest
    // process has let go of it: its descriptor's number is how they know it. Any other piece's
    // pages go back to the host, and read as zeros.
    #[cfg(unix)]
    {
        use std::os::fd::AsRawFd;
        let Ok(gone) = mapped.memory.retire(at, length) else {
            return;
        };
        if let (Some(spaces), false) = (spaces(), gone.is_empty()) {
            for file in &gone {
                spaces.forget_file(file.as_raw_fd() as u32);
            }
        }
        drop(gone);
    }
}
}

kernel_abi! {
/// Has `length` bytes of the kernel's memory from byte `at` be there before it touches them. 0 when
/// the host has no more memory to give.
fn memory_commit(at: u64, length: u64) -> u64 {
    mapped().map_or(1, |mapped| {
        u64::from(promised(&mapped.memory.commit(at, length)))
    })
}
}

/// What `memory_room` says.
const ROOM_NONE: u64 = 0;
const ROOM_THERE: u64 = 1;
const ROOM_COMING: u64 = 2;

kernel_abi! {
fn memory_room(length: u64) -> u64 {
    // Said first: a process that ends from here on is news to the kernel.
    NO_ROOM.store(true, Ordering::Release);
    if note_room(dsx_memory::refusal::has_room(length)) {
        ROOM_THERE
    } else if spaces().is_some_and(|spaces| spaces.leaving()) {
        ROOM_COMING
    } else {
        ROOM_NONE
    }
}
}

kernel_abi! {
fn memory_ended(pid: u64, adj: i64, name: *const u8, length: u64) {
    ready(name, length);
    // SAFETY: the kernel gives `length` bytes of its own, which nothing changes during the call.
    let name = unsafe { std::slice::from_raw_parts(name, length as usize) };
    eprintln!(
        "the host has no more memory: the guest ended {} (process {pid}, oom_score_adj {adj}) to \
         make room",
        String::from_utf8_lossy(name)
    );
}
}

kernel_abi! {
/// 1 when the host's own source of random bytes filled `words`.
fn random(words: *mut u64, count: u64) -> u64 {
    let Some(len) = usize::try_from(count)
        .ok()
        .and_then(|count| count.checked_mul(size_of::<u64>()))
    else {
        return 0;
    };
    // SAFETY: the kernel gives `count` words of its own memory that nothing else uses during
    // the call, and any bytes are a word.
    let bytes = unsafe { room(words.cast::<u8>(), len as u64) };
    u64::from(getrandom::getrandom(bytes).is_ok())
}
}

kernel_abi! {
fn kernel_unmap(address: u64, pages: u64) {
    let Some(mapped) = mapped() else {
        return;
    };
    if let Some((place, len)) = address
        .checked_sub(mapped.window.address() as u64)
        .zip(pages.checked_mul(dsx_memory::PAGE))
    {
        // A range that is not in the window has nothing shown in it.
        let _ = mapped.window.hide(place, len);
    }
}
}

kernel_abi! {
fn kernel_own(address: u64, length: u64) -> u64 {
    own_memory(address, length, |window, at, len| {
        #[cfg(all(windows, feature = "counts"))]
        crate::pressure::trial::records_are(window, at, len);
        note_refusal(window.own(at, len))
    })
}
}

kernel_abi! {
fn kernel_commit(address: u64, length: u64) -> u64 {
    if cfg!(feature = "counts") {
        use std::sync::atomic::AtomicU64;
        static CALLS: AtomicU64 = AtomicU64::new(0);
        static PAGES: AtomicU64 = AtomicU64::new(0);
        let calls = CALLS.fetch_add(1, Ordering::Relaxed) + 1;
        let pages = length / dsx_memory::PAGE;
        let pages = PAGES.fetch_add(pages, Ordering::Relaxed) + pages;
        // Nearly every call is for the records of 4 MiB of memory used for the first time.
        if calls % 64 == 0 {
            eprintln!("host pages committed for the kernel's records: {pages} in {calls} calls");
        }
    }
    own_memory(address, length, |window, at, len| {
        let done = window.commit(at, len);
        promised(&done);
        done
    })
}
}

kernel_abi! {
fn kernel_free(address: u64, length: u64) -> u64 {
    #[cfg(any(windows, target_os = "macos"))]
    let free = |window: &Window, at, len| {
        let Some(mapped) = mapped() else {
            return Ok(());
        };
        let gone = window.give_back(&mapped.memory, at, len)?;
        // The processes that have one of those pieces let go of it, as in `memory_free`.
        if let (Some(spaces), false) = (spaces(), gone.is_empty()) {
            spaces.pieces_gone(&gone);
        }
        #[cfg(all(windows, feature = "counts"))]
        crate::pressure::trial::given_back(address, length);
        Ok(())
    };
    #[cfg(not(any(windows, target_os = "macos")))]
    let free = Window::discard;
    own_memory(address, length, free)
}
}

kernel_abi! {
fn kernel_apart(address: u64, length: u64) -> u64 {
    #[cfg(windows)]
    return own_memory(address, length, |window, at, len| {
        let (Some(mapped), Some(spaces)) = (mapped(), spaces()) else {
            return Ok(());
        };
        // As in `kernel_free`, with what is in them still there.
        let gone = window.apart(&mapped.memory, at, len)?;
        if !gone.is_empty() {
            spaces.pieces_gone(&gone);
        }
        Ok(())
    });
    #[cfg(not(windows))]
    {
        let _ = (address, length);
        0
    }
}
}

kernel_abi! {
/// It is called under a spinlock: nothing here waits for a guest process or takes a lock.
fn kernel_empty(address: u64, length: u64) -> u64 {
    #[cfg(windows)]
    return own_memory(address, length, |window, at, len| {
        window.empty(at, len)?;
        #[cfg(feature = "counts")]
        crate::pressure::trial::given_back(address, length);
        Ok(())
    });
    #[cfg(not(windows))]
    {
        let _ = (address, length);
        0
    }
}
}

/// The calls that the kernel has made aside (`HOSTED_ASIDE_*`).
const ASIDE_MEMORY_FREE: u64 = 0;
const ASIDE_MEMORY_RETIRE: u64 = 1;
const ASIDE_KERNEL_FREE: u64 = 2;
const ASIDE_KERNEL_APART: u64 = 3;
const ASIDE_PIECES_AWAY: u64 = 4;
const ASIDE_OWNERS_FREE: u64 = 5;

/// One of them, as the kernel has it (`struct hosted_aside`).
#[repr(C)]
#[derive(Clone, Copy)]
struct Aside {
    what: u64,
    at: u64,
    length: u64,
    result: u64,
}

impl Aside {
    /// # Safety
    ///
    /// What the kernel asks for keeps to what the call it names asks.
    unsafe fn made(&self) -> u64 {
        let Self { at, length, .. } = *self;
        match self.what {
            ASIDE_MEMORY_FREE => return memory_free(at, length),
            ASIDE_MEMORY_RETIRE => memory_retire(at, length),
            ASIDE_KERNEL_FREE => return kernel_free(at, length),
            ASIDE_KERNEL_APART => return kernel_apart(at, length),
            // SAFETY: the caller's contract.
            ASIDE_PIECES_AWAY => return unsafe { pieces_away(at as *mut u64, length) },
            ASIDE_OWNERS_FREE => page_owners_free(at, length),
            _ => {}
        }
        0
    }
}

kernel_abi! {
/// # Safety
///
/// `calls` is `count` of them and `done` a word, all of the kernel's own, valid until `done` is 1, or until this
/// returns when it does not keep `task`.
unsafe fn memory_aside(calls: *mut u64, count: u64, done: *mut u64, task: u64) -> u64 {
    let Some(spaces) = spaces() else {
        // SAFETY: the caller's contract.
        let calls = unsafe { std::slice::from_raw_parts_mut(calls.cast::<Aside>(), count as usize) };
        for call in calls {
            // SAFETY: as above.
            call.result = unsafe { call.made() };
        }
        return WAIT_ASKED;
    };
    let (calls, done) = (calls as usize, done as usize);
    crate::aside::does(move || {
        // SAFETY: the caller's contract: the task sleeps, and what is here is its own.
        let calls = unsafe { std::slice::from_raw_parts_mut(calls as *mut Aside, count as usize) };
        for call in calls {
            // SAFETY: as above.
            call.result = unsafe { call.made() };
        }
        // SAFETY: as above. Nothing of the task's is used after.
        unsafe { AtomicU64::from_ptr(done as *mut u64) }.store(1, Ordering::Release);
        spaces.wakes(task);
    });
    WAIT_KEPT
}
}

kernel_abi! {
fn file_rest(at: u64, length: u64) {
    if cfg!(feature = "counts") {
        use std::sync::atomic::AtomicU64;
        static CALLS: AtomicU64 = AtomicU64::new(0);
        static PAGES: AtomicU64 = AtomicU64::new(0);
        let calls = CALLS.fetch_add(1, Ordering::Relaxed) + 1;
        let pages = length / dsx_memory::PAGE;
        let pages = PAGES.fetch_add(pages, Ordering::Relaxed) + pages;
        if calls % 4096 == 0 {
            eprintln!("host file pages let go after a read: {pages} in {calls} calls");
        }
    }
    if let Some(mapped) = mapped() {
        // Pages the host keeps for this process are as good to the kernel as those it does not.
        let _ = mapped.memory.rest_file(at, length);
    }
}
}

kernel_abi! {
fn file_soon(at: u64, length: u64) {
    if let Some(mapped) = mapped() {
        // Without it each page comes from the disk as it is touched.
        let _ = mapped.memory.file_soon(at, length);
    }
}
}

kernel_abi! {
fn space_open(queue_at: u64, queue_pages: u64) -> u64 {
    // A space is never 0 to the kernel, so a host's own numbering goes up by one.
    spaces()
        .and_then(|spaces| spaces.open(queue_at, queue_pages))
        .and_then(|space| space.checked_add(1))
        .unwrap_or(0)
}
}

kernel_abi! {
fn space_close(space: u64, shared: u64) -> u64 {
    match (spaces(), space.checked_sub(1)) {
        (Some(spaces), Some(space)) => u64::from(spaces.close(space, shared != 0)),
        // No process has anything of it.
        _ => 1,
    }
}
}

/// The interrupt that tells the kernel that the host knows more of its programs
/// ([`space_program`]). Its first processor takes it.
const IRQ_PROGRAM: u64 = 524288;

/// The longest name a process goes by, in bytes.
const NAME_ROOM: u64 = 255;

kernel_abi! {
fn space_program(space: u64, name: *const u8, length: u64) -> u64 {
    let (Some(spaces), Some(space)) = (spaces(), space.checked_sub(1)) else {
        return 0;
    };
    if length > NAME_ROOM {
        return 0;
    }
    // SAFETY: the kernel passes that many bytes of its own, which stay during the call.
    let name = unsafe { std::slice::from_raw_parts(name, length as usize) };
    // No program has a name that is no text.
    u64::from(!std::str::from_utf8(name).map_or(true, |name| spaces.named(space, name)))
}
}

kernel_abi! {
fn space_begins(space: u64, maker: u64, name: *const u8, length: u64) -> u64 {
    let (Some(spaces), Some(space), Some(maker)) =
        (spaces(), space.checked_sub(1), maker.checked_sub(1))
    else {
        return 0;
    };
    let name = match length {
        0 => None,
        1..=NAME_ROOM => {
            // SAFETY: the kernel passes that many bytes of its own, which stay during the call.
            let name = unsafe { std::slice::from_raw_parts(name, length as usize) };
            std::str::from_utf8(name).ok()
        }
        _ => None,
    };
    // One that goes by what no program has is not known here: it is no process without a name.
    if name.is_none() && length != 0 {
        return 0;
    }
    u64::from(spaces.begins(space, maker, name))
}
}

kernel_abi! {
fn space_leaves(space: u64, maker: u64) -> u64 {
    let (Some(spaces), Some(space), Some(maker)) =
        (spaces(), space.checked_sub(1), maker.checked_sub(1))
    else {
        return 0;
    };
    u64::from(spaces.leaves(space, maker))
}
}

kernel_abi! {
fn space_waits(maker: u64) {
    if let (Some(spaces), Some(maker)) = (spaces(), maker.checked_sub(1)) {
        spaces.waits(maker);
    }
}
}

/// The host's memory runs `low`, or does no more ([`Spaces::memory_low`]).
#[cfg_attr(not(any(windows, target_os = "macos")), allow(dead_code))]
pub(crate) fn memory_low(low: bool) {
    if let Some(spaces) = spaces() {
        spaces.memory_low(low);
    }
}

/// The interrupt that tells the kernel that queues of closed spaces are its own again
/// ([`queues_free`]). Its first processor takes it.
const IRQ_QUEUE: u64 = 131072;

kernel_abi! {
fn queues_free(queues: *mut u64, capacity: u64) -> u64 {
    let Some(spaces) = spaces() else {
        return 0;
    };
    // SAFETY: the kernel passes room of its own for `capacity` words, which nothing else uses
    // meanwhile.
    let queues = unsafe { std::slice::from_raw_parts_mut(queues, capacity as usize) };
    spaces.free_queues(queues) as u64
}
}

/// The interrupt that tells the kernel that processes are gone whose spaces it has not closed
/// ([`spaces_gone`]). Its first processor takes it.
const IRQ_GONE: u64 = 1048576;

kernel_abi! {
fn spaces_gone(gone: *mut u64, capacity: u64) -> u64 {
    let Some(spaces) = spaces() else {
        return 0;
    };
    // SAFETY: the kernel passes room of its own for `capacity` words, which nothing else uses
    // meanwhile.
    let gone = unsafe { std::slice::from_raw_parts_mut(gone, capacity as usize) };
    let count = spaces.gone(gone);
    for space in &mut gone[..count] {
        // As the kernel knows it ([`space_open`]).
        *space += 1;
    }
    count as u64
}
}

kernel_abi! {
fn processor_doing(processor: u64, text: *mut u8, capacity: u64) -> u64 {
    let index = processor as usize;
    let waiting = time()
        .filter(|time| index < time.processors())
        .map_or(0, |time| {
            // SAFETY: the words of all the processors lie side by side, and stay while the kernel runs.
            unsafe { &*time.pending().add(index) }.load(Ordering::SeqCst)
        });
    let doing = spaces().map_or_else(String::new, |spaces| spaces.doing(index));
    let word = time().map_or(0, |time| time.noted(index).load(Ordering::Relaxed));
    let waits = crate::waits::told(word).map_or_else(String::new, |(process, wait)| {
        format!("it waits for host process {process} to {}, ", wait.says())
    });
    let lock = (locks().and_then(|locks| locks.sleeps_for(index)))
        .map_or_else(String::new, |lock| lock + ", ");
    let mut says = format!("interrupts {waiting:#x} wait; {lock}{waits}{doing}");
    // The kernel has little room, and its console may leave out what it says of this.
    #[cfg(windows)]
    if let Some(stands) = crate::interrupt::stands(index) {
        eprintln!("hosted: processor {index}'s thread: {stands}; {says}");
    }
    // The kernel shows letters, and as many as it has room for.
    says.retain(|letter| letter.is_ascii());
    says.truncate(capacity as usize);
    // SAFETY: the kernel passes room of its own.
    unsafe { told(&says, text, capacity) as u64 }
}
}

kernel_abi! {
fn page_said(space: u64, address: u64, at: u64, text: *mut u8, capacity: u64) -> u64 {
    let (Some(spaces), Some(space)) = (spaces(), space.checked_sub(1)) else {
        return 0;
    };
    let mut says = spaces.page_said(space, address, at);
    says.retain(|letter| letter.is_ascii());
    // What was done last is at the end.
    let over = says.len().saturating_sub(capacity as usize);
    // SAFETY: the kernel passes room of its own.
    unsafe { told(&says[over..], text, capacity) as u64 }
}
}

kernel_abi! {
fn space_state(space: u64, state: u64) {
    if let (Some(spaces), Some(space)) = (spaces(), space.checked_sub(1)) {
        spaces.state(space, State::of(state));
    }
}
}

kernel_abi! {
fn page_bring(at: u64, thread: u64) {
    if let Some(spaces) = spaces() {
        spaces.bring(at, thread.checked_sub(1));
    }
}
}

kernel_abi! {
fn page_reach(at: u64, bytes: *mut u8, length: u64, write: u64) -> u64 {
    let Some(spaces) = spaces() else {
        return 0;
    };
    // The bytes are the kernel's, which it keeps and does not otherwise use during the call.
    ready(bytes, length);
    // SAFETY: the kernel passes `length` bytes of its own at `bytes`, for reading or writing as
    // `write` says.
    unsafe { spaces.own_run(at, bytes, length, write != 0) }
}
}

kernel_abi! {
fn page_copy(to: u64, from: u64, thread: u64) -> u64 {
    let Some(spaces) = spaces() else {
        return 0;
    };
    u64::from(match thread.checked_sub(1) {
        Some(thread) => spaces.own_copy(to, from, thread),
        None => spaces.own_copy_beside(to, from),
    })
}
}

kernel_abi! {
fn page_copy_for(to: u64, from: u64, space: u64) -> u64 {
    let (Some(spaces), Some(space)) = (spaces(), space.checked_sub(1)) else {
        return 0;
    };
    u64::from(spaces.own_copy_for(to, from, space))
}
}

kernel_abi! {
fn page_home(at: u64, space: u64, guest: u64) -> u64 {
    let (Some(spaces), Some(space)) = (spaces(), space.checked_sub(1)) else {
        return 0;
    };
    u64::from(spaces.own_home(at, space, guest))
}
}

kernel_abi! {
fn piece_own(at: u64, space: u64) {
    if let Some(spaces) = spaces() {
        spaces.own_piece(at, space.checked_sub(1));
    }
}
}

kernel_abi! {
fn user_word(
    thread: u64,
    address: u64,
    op: u64,
    operand: u64,
    expected: u64,
) -> u64 {
    let (Some(spaces), Some(thread)) = (spaces(), thread.checked_sub(1)) else {
        return 0;
    };
    let Ok(op) = u32::try_from(op) else {
        return 0;
    };
    spaces
        .user_word(thread, address, op, operand as u32, expected as u32)
        .map_or(0, |old| 1 << 32 | u64::from(old))
}
}

kernel_abi! {
fn page_drop(at: u64, pages: u64) {
    if let Some(spaces) = spaces() {
        spaces.drop_pages(at, pages);
    }
}
}

kernel_abi! {
fn page_behind(pages: *const u64, count: u64) {
    if let Some(spaces) = spaces() {
        // SAFETY: the kernel passes that many words of its own, which stay as they are for the call.
        spaces.left_behind(unsafe { std::slice::from_raw_parts(pages, count as usize) });
    }
}
}

kernel_abi! {
fn page_rest(at: u64, length: u64) {
    if let Some(mapped) = mapped() {
        // Pages the host keeps for this process are as good to the kernel as those it does not.
        let _ = mapped.memory.rest(at, length);
    }
}
}

kernel_abi! {
/// 1 when the entry of the page at `at` can be written.
fn page_owners_ready(at: u64) -> u64 {
    u64::from(
        spaces()
            .and_then(|spaces| spaces.owners())
            .is_some_and(|owners| owners.ready(at)),
    )
}
}

kernel_abi! {
/// How many parts of the entries are to go.
fn page_owners_leave(at: u64, length: u64) -> u64 {
    spaces()
        .and_then(|spaces| spaces.owners())
        .map_or(0, |owners| owners.leave(at, length))
}
}

kernel_abi! {
fn page_owners_free(at: u64, length: u64) {
    if let Some(spaces) = spaces() {
        spaces.free_owners(at, length);
    }
}
}

kernel_abi! {
fn space_map(space: u64, guest: u64, pages: u64, at: u64, access: u32) {
    if let (Some(spaces), Some(space)) = (spaces(), space.checked_sub(1)) {
        let access = Access {
            read: access & ACCESS_READ != 0,
            write: access & ACCESS_WRITE != 0,
            execute: access & ACCESS_EXECUTE != 0,
        };
        spaces.map(space, guest, pages, at, access);
    }
}
}

kernel_abi! {
fn space_unmap(space: u64, guest: u64, pages: u64) {
    if let (Some(spaces), Some(space)) = (spaces(), space.checked_sub(1)) {
        spaces.unmap(space, guest, pages);
    }
}
}

kernel_abi! {
fn space_read_only(space: u64, guest: u64, pages: u64) {
    if let (Some(spaces), Some(space)) = (spaces(), space.checked_sub(1)) {
        spaces.read_only(space, guest, pages);
    }
}
}

kernel_abi! {
fn space_settle(space: u64) {
    if let (Some(spaces), Some(space)) = (spaces(), space.checked_sub(1)) {
        spaces.settle(space);
    }
}
}

kernel_abi! {
fn space_pass(from: u64, to: u64, thread: u64) {
    if let (Some(spaces), Some(from), Some(to), Some(thread)) = (
        spaces(),
        from.checked_sub(1),
        to.checked_sub(1),
        thread.checked_sub(1),
    ) {
        spaces.pass(from, to, thread);
    }
}
}

kernel_abi! {
fn guest_open(space: u64) -> u64 {
    spaces()
        .zip(space.checked_sub(1))
        .and_then(|(spaces, space)| spaces.thread_open(space))
        .and_then(|thread| thread.checked_add(1))
        .unwrap_or(0)
}
}

kernel_abi! {
fn inside_maps(start: u64, count: u64, tables: u64) -> u64 {
    let maps = crate::spaces::KernelMaps { start, count, tables };
    spaces().and_then(|spaces| spaces.kernel_maps(&maps)).unwrap_or(0)
}
}

kernel_abi! {
fn guest_inside(thread: u64, stack: u64, door: u64, enter: u64) -> u64 {
    let entrance = crate::spaces::Entrance { stack, door, enter };
    (spaces().zip(thread.checked_sub(1)))
        .is_some_and(|(spaces, thread)| spaces.enters(thread, entrance))
        .into()
}
}

kernel_abi! {
fn guest_close(thread: u64) {
    if let Some((spaces, thread)) = spaces().zip(thread.checked_sub(1)) {
        spaces.thread_close(thread);
    }
}
}

kernel_abi! {
/// # Safety
///
/// `registers` and `left` are the kernel's own, valid until this returns.
unsafe fn guest_run(
    thread: u64,
    registers: *mut Registers,
    how: u64,
    left: *mut LeftWords,
) {
    let why = match (spaces(), thread.checked_sub(1), time()) {
        (Some(spaces), Some(thread), Some(time)) => {
            // SAFETY: the kernel keeps the registers until this returns.
            let registers = unsafe { &mut *registers };
            let set = how & RUN_SET != 0;
            if how & RUN_NEAR != 0 {
                spaces.run_near(processor(), thread, registers, set, time.waiting())
            } else {
                spaces.run(processor(), thread, registers, set, time.waiting())
            }
        }
        _ => Left::Gone,
    };
    let refused = matches!(why, Left::Refused { .. });
    let words = match why {
        Left::Syscall => LeftWords {
            reason: LEFT_SYSCALL,
            address: 0,
            detail: 0,
            until: 0,
        },
        Left::Memory { address, access } | Left::Refused { address, access } => LeftWords {
            reason: LEFT_MEMORY,
            address,
            detail: u64::from(
                (if refused { ACCESS_REFUSED } else { 0 }) |
                (if access.read { ACCESS_READ } else { 0 })
                    | (if access.write { ACCESS_WRITE } else { 0 })
                    | (if access.execute { ACCESS_EXECUTE } else { 0 }),
            ),
            until: 0,
        },
        #[cfg(target_arch = "x86_64")]
        Left::Fault { vector } => LeftWords {
            reason: LEFT_FAULT,
            address: 0,
            detail: vector,
            until: 0,
        },
        #[cfg(target_arch = "x86_64")]
        Left::Debug { status } => LeftWords {
            reason: LEFT_FAULT,
            address: status,
            detail: 1,
            until: 0,
        },
        #[cfg(target_arch = "aarch64")]
        Left::Fault { syndrome, address } => LeftWords {
            reason: LEFT_FAULT,
            address,
            detail: syndrome,
            until: 0,
        },
        Left::Interrupt => LeftWords {
            reason: LEFT_INTERRUPT,
            address: 0,
            detail: 0,
            until: 0,
        },
        Left::Gone => LeftWords {
            reason: LEFT_GONE,
            address: 0,
            detail: 0,
            until: 0,
        },
        Left::Broken {
            number,
            result,
            until,
        } => LeftWords {
            reason: LEFT_BROKEN,
            address: number,
            detail: result,
            until,
        },
        Left::Away => LeftWords {
            reason: LEFT_AWAY,
            address: 0,
            detail: 0,
            until: 0,
        },
        Left::RunsOn => LeftWords {
            reason: LEFT_RUNS_ON,
            address: 0,
            detail: 0,
            until: 0,
        },
        // The words the kernel gave are on the stack that the code left behind.
        Left::Inside => LeftWords {
            reason: LEFT_INSIDE,
            address: 0,
            detail: crate::interrupt::turn_off(left as u64).into(),
            until: 0,
        },
    };
    // SAFETY: the kernel gave a place of its own for the answer.
    unsafe { left.write(words) };
}
}

kernel_abi! {
/// # Safety
///
/// `registers` are the kernel's own, valid until this returns.
unsafe fn guest_registers(thread: u64, registers: *mut Registers) -> u64 {
    match (spaces(), thread.checked_sub(1)) {
        // SAFETY: the kernel keeps the registers until this returns.
        (Some(spaces), Some(thread)) => {
            match spaces.registers(thread, unsafe { &mut *registers }) {
                Told::Nothing => 0,
                Told::All => 1,
                Told::Waits => 2,
                Told::Held => 3,
            }
        }
        _ => 0,
    }
}
}

kernel_abi! {
/// The area's length, or 0 when there is none; `features` is written with the parts it has.
///
/// # Safety
///
/// `features` is the kernel's own word, valid until this returns.
unsafe fn guest_extended(
    thread: u64,
    at: u64,
    capacity: u64,
    features: *mut u64,
) -> u64 {
    let Some((len, parts)) = spaces()
        .zip(thread.checked_sub(1))
        .and_then(|(spaces, thread)| spaces.extended(thread, at, capacity))
    else {
        return 0;
    };
    // SAFETY: the kernel gave a place of its own for the answer.
    unsafe { features.write(parts) };
    len
}
}

kernel_abi! {
fn guest_set_extended(thread: u64, at: u64, len: u64) -> u64 {
    match (spaces(), thread.checked_sub(1)) {
        (Some(spaces), Some(thread)) => u64::from(spaces.set_extended(thread, at, len)),
        _ => 0,
    }
}
}

kernel_abi! {
fn guest_debug(thread: u64, registers: *const u64) -> u64 {
    // SAFETY: the kernel gives DEBUG_WORDS words in its own memory, which it does not change
    // during the call.
    let words = unsafe { std::slice::from_raw_parts(registers, DEBUG_WORDS) };
    match (spaces(), thread.checked_sub(1)) {
        (Some(spaces), Some(thread)) => {
            u64::from(spaces.set_debug(thread, words.try_into().expect("DEBUG_WORDS words")))
        }
        _ => 0,
    }
}
}

kernel_abi! {
/// An x86-64 kernel reads its processor with `cpuid` itself, so the host writes no ID
/// registers for it.
#[cfg(target_arch = "x86_64")]
fn processor_ids(_ids: *mut u64) -> u64 {
    0
}
}

kernel_abi! {
/// An ARM64 kernel cannot read the ID registers of its processor itself: on Windows and macOS a
/// program of the host may not, so the host writes the 64 of them (op0 3, op1 0, CRn 0), each at
/// CRm * 8 + op2, as it learns them (`crate::ids`), with 0 for what it cannot.
#[cfg(target_arch = "aarch64")]
fn processor_ids(ids: *mut u64) -> u64 {
    let mut known = crate::ids::read();
    if let Some((breakpoints, watchpoints)) = spaces().and_then(|spaces| spaces.breakpoints()) {
        known[crate::ids::DEBUG] = crate::ids::debug(breakpoints, watchpoints);
    }
    // SAFETY: the kernel gives room for 64 words of its own, which nothing else uses during
    // the call.
    unsafe { std::ptr::copy_nonoverlapping(known.as_ptr(), ids, known.len()) };
    known.len() as u64
}
}

kernel_abi! {
/// An x86-64 processor fetches what was written: nothing is left to do.
#[cfg(target_arch = "x86_64")]
fn code_written(_at: u64, _length: u64) {}
}

kernel_abi! {
/// An ARM64 processor fetches instructions apart from what its writes leave in its caches: the
/// bytes are cleaned to where instructions are fetched from and the instructions there
/// forgotten, at every processor, as the host has a program do for code it wrote.
#[cfg(target_arch = "aarch64")]
fn code_written(at: u64, length: u64) {
    crate::code::written(at as usize, length as usize);
}
}

kernel_abi! {
fn pass_file(thread: u64, fd: u64, open: u64, rights: u64) -> i64 {
    let (Some(spaces), Some(thread)) = (spaces(), thread.checked_sub(1)) else {
        return NOT_PASSED;
    };
    let mut passed = NOT_PASSED;
    let found = with_folders(|folders| {
        folders.with_file(open, |file| {
            passed = spaces.pass_file(thread, fd, file, rights as u8);
            Ok(0)
        })
    });
    if found < 0 {
        found
    } else {
        passed
    }
}
}

/// EOPNOTSUPP negated: the host passes no call of this process.
const NOT_PASSED: i64 = -95;

kernel_abi! {
fn pass_rights(space: u64, fd: u64, rights: u64) {
    if let (Some(spaces), Some(space)) = (spaces(), space.checked_sub(1)) {
        spaces.pass_rights(space, fd, rights as u8);
    }
}
}

kernel_abi! {
fn pass_close(thread: u64, fd: u64) {
    if let (Some(spaces), Some(thread)) = (spaces(), thread.checked_sub(1)) {
        spaces.pass_close(thread, fd);
    }
}
}

kernel_abi! {
fn pass_command(space: u64, fd: u64, command: u64) -> u64 {
    match (spaces(), space.checked_sub(1)) {
        (Some(spaces), Some(space)) => u64::from(spaces.pass_command(space, fd, command as u32)),
        _ => 0,
    }
}
}

/// What the kernel's `pass_narrow` names besides the calls themselves (`HOSTED_NARROW_*`).
const NARROW_ALL: u64 = 1;
const NARROW_MONOTONIC: u64 = 2;

/// The most instructions a classic BPF program has (`BPF_MAXINSNS`).
const FILTER_MOST: u64 = 4096;

kernel_abi! {
fn pass_judge(program: *const u64, length: u64, narrowed: *mut u64) -> u64 {
    let mut judged = [0; NARROWED_WORDS];
    let all = match spaces() {
        Some(spaces) if length <= FILTER_MOST => {
            // SAFETY: the kernel passes `length` instructions of its own, which it does not
            // change during the call.
            let program = unsafe { std::slice::from_raw_parts(program, length as usize) };
            spaces.pass_judge(program, &mut judged)
        }
        _ => true,
    };
    // SAFETY: the kernel passes room of its own for NARROWED_WORDS words.
    unsafe { std::ptr::copy_nonoverlapping(judged.as_ptr(), narrowed, NARROWED_WORDS) };
    u64::from(all)
}
}

kernel_abi! {
fn pass_narrow(thread: u64, narrowed: *const u64, ways: u64, all_threads: u64) {
    // SAFETY: the kernel passes NARROWED_WORDS words of its own, which it does not change
    // during the call.
    let words = unsafe { &*narrowed.cast::<[u64; NARROWED_WORDS]>() };
    if let (Some(spaces), Some(thread)) = (spaces(), thread.checked_sub(1)) {
        let (all, monotonic) = (ways & NARROW_ALL != 0, ways & NARROW_MONOTONIC != 0);
        spaces.pass_narrow(thread, words, all, monotonic, all_threads != 0);
    }
}
}

kernel_abi! {
fn space_barriers(space: u64, barriers: u64) {
    if let (Some(spaces), Some(space)) = (spaces(), space.checked_sub(1)) {
        spaces.register_barriers(space, barriers);
    }
}
}

kernel_abi! {
fn space_stop(space: u64) {
    if let (Some(spaces), Some(space)) = (spaces(), space.checked_sub(1)) {
        spaces.stop(space);
    }
}
}

kernel_abi! {
fn space_host(space: u64, address: u64) {
    if let (Some(spaces), Some(space)) = (spaces(), space.checked_sub(1)) {
        spaces.place_host(space, address);
    }
}
}

kernel_abi! {
fn guest_host_pages(thread: u64, address: u64) -> u64 {
    match (spaces(), thread.checked_sub(1)) {
        (Some(spaces), Some(thread)) => u64::from(spaces.place_thread_host(thread, address)),
        _ => 0,
    }
}
}

kernel_abi! {
fn guest_pages_free(space: u64) -> u64 {
    (spaces().zip(space.checked_sub(1)))
        .and_then(|(spaces, space)| spaces.free_thread_pages(space))
        .unwrap_or(0)
}
}

/// The interrupt that tells the kernel a thread that was away asked for something: the task
/// that waits for it runs again ([`guests_woken`]). Its first processor takes it.
const IRQ_GUEST: u64 = 2048;

/// What the kernel's `guest_wait` returns.
const WAIT_KEPT: u64 = 0;
const WAIT_ASKED: u64 = 1;
const WAIT_HELD: u64 = 2;

impl Waited {
    /// As the kernel has it.
    fn word(self) -> u64 {
        match self {
            Waited::Kept => WAIT_KEPT,
            Waited::Asked => WAIT_ASKED,
            Waited::Held => WAIT_HELD,
        }
    }
}

/// What the kernel's `space_wait` waits for (`HOSTED_SPACE_*`).
const SPACE_OUT: u64 = 0;
const SPACE_LEFT: u64 = 1;

kernel_abi! {
fn space_wait(space: u64, until: u64, task: u64) -> u64 {
    let until = match until {
        SPACE_OUT => Until::Out,
        SPACE_LEFT => Until::Left,
        _ => return WAIT_ASKED,
    };
    match (spaces(), space.checked_sub(1)) {
        (Some(spaces), Some(space)) => spaces.wait_space(space, until, task).word(),
        _ => WAIT_ASKED,
    }
}
}

kernel_abi! {
fn space_wait_over(task: u64) -> u64 {
    u64::from(spaces().is_some_and(|spaces| spaces.wait_space_no_more(task)))
}
}

kernel_abi! {
fn page_of_zeros(at: u64) {
    if let Some(spaces) = spaces() {
        spaces.zeros_at(at);
    }
}
}

kernel_abi! {
fn guest_wait(thread: u64, task: u64) -> u64 {
    let waited = match (spaces(), thread.checked_sub(1)) {
        (Some(spaces), Some(thread)) => spaces.wait(thread, task),
        _ => Waited::Asked,
    };
    waited.word()
}
}

kernel_abi! {
/// # Safety
///
/// `bytes` are `length` bytes of the kernel's own, which nothing else uses until this returns.
unsafe fn guest_input(thread: u64, address: u64, bytes: *mut u8, length: u64) -> u64 {
    const NOTHING: u64 = 2;
    let (Some(spaces), Some(thread)) = (spaces(), thread.checked_sub(1)) else {
        return NOTHING;
    };
    // SAFETY: the caller's contract.
    let bytes = unsafe { std::slice::from_raw_parts_mut(bytes, length as usize) };
    spaces
        .input(thread, address, bytes)
        .map_or(NOTHING, u64::from)
}
}

kernel_abi! {
fn guest_unwait(thread: u64, task: u64) -> u64 {
    let kept = (spaces().zip(thread.checked_sub(1)))
        .is_some_and(|(spaces, thread)| spaces.unwait(thread, task));
    kept.into()
}
}

kernel_abi! {
/// # Safety
///
/// `times` are two words of the kernel's own, valid until this returns.
unsafe fn guest_ran(thread: u64, times: *mut u64) {
    let ran = match (spaces(), thread.checked_sub(1)) {
        (Some(spaces), Some(thread)) => spaces.ran(thread),
        _ => [0; 2],
    };
    // SAFETY: the caller's contract.
    unsafe { times.cast::<[u64; 2]>().write(ran) };
}
}

kernel_abi! {
/// # Safety
///
/// `times` are two words of the kernel's own, valid until this returns.
unsafe fn guest_runs(thread: u64, times: *mut u64) {
    let runs = match (spaces(), thread.checked_sub(1)) {
        (Some(spaces), Some(thread)) => spaces.runs(thread),
        _ => [0; 2],
    };
    // SAFETY: the caller's contract.
    unsafe { times.cast::<[u64; 2]>().write(runs) };
}
}

kernel_abi! {
fn guest_take(thread: u64) {
    if let (Some(spaces), Some(thread)) = (spaces(), thread.checked_sub(1)) {
        spaces.take(thread);
    }
}
}

kernel_abi! {
fn guests_woken(tasks: *mut u64, capacity: u64) -> u64 {
    let Some(spaces) = spaces() else {
        return 0;
    };
    // SAFETY: the kernel passes room of its own for `capacity` words, which nothing else uses
    // meanwhile.
    let tasks = unsafe { std::slice::from_raw_parts_mut(tasks, capacity as usize) };
    spaces.woken(tasks) as u64
}
}

kernel_abi! {
fn guest_clock(thread: u64) -> u64 {
    match (spaces(), thread.checked_sub(1)) {
        (Some(spaces), Some(thread)) => spaces.clock(thread),
        _ => 0,
    }
}
}

kernel_abi! {
fn guest_alarm(thread: u64, owner: u64, at: u64) -> i64 {
    match (spaces(), thread.checked_sub(1)) {
        (Some(spaces), Some(thread)) => spaces.alarm(thread, owner, at),
        _ => crate::spaces::NOT_SUPPORTED,
    }
}
}

kernel_abi! {
fn guests_rung(owners: *mut u64, capacity: u64) -> u64 {
    let Some(spaces) = spaces() else {
        return 0;
    };
    // SAFETY: the kernel passes room of its own for `capacity` words, which nothing else uses
    // meanwhile.
    let owners = unsafe { std::slice::from_raw_parts_mut(owners, capacity as usize) };
    spaces.rung(owners) as u64
}
}

kernel_abi! {
fn guest_keys(thread: u64, keys: *const u64, enabled: u64) -> u64 {
    // SAFETY: the kernel gives KEY_WORDS words in its own memory, which it does not change
    // during the call.
    let words = unsafe { std::slice::from_raw_parts(keys, KEY_WORDS) };
    match (spaces(), thread.checked_sub(1)) {
        (Some(spaces), Some(thread)) => u64::from(spaces.set_keys(
            thread,
            words.try_into().expect("KEY_WORDS words"),
            enabled,
        )),
        _ => 0,
    }
}
}

kernel_abi! {
fn guest_vector_length() -> u64 {
    spaces().map_or(0, |spaces| spaces.vector_length())
}
}

kernel_abi! {
fn breakpoints() -> u64 {
    u64::from(!matches!(
        spaces().and_then(|spaces| spaces.breakpoints()),
        Some((0, 0))
    ))
}
}

kernel_abi! {
fn pass_tagged(thread: u64, on: u64) -> u64 {
    match (spaces(), thread.checked_sub(1)) {
        (Some(spaces), Some(thread)) => u64::from(spaces.pass_tagged(thread, on != 0)),
        _ => 0,
    }
}
}

kernel_abi! {
/// 1 when the kernel's code in the `len` bytes of its memory from byte `at`, which it frees
/// once it has started, may be written as the rest of its memory is.
fn code_free(at: u64, len: u64) -> u64 {
    mapped().map_or(0, |mapped| u64::from(mapped.memory.free_code(at, len).is_ok()))
}
}

/// An interrupt waits for the kernel's `processor`: a thread whose code runs on it is brought
/// back for it, and the processor is brought to it if it runs the kernel's own code. The
/// kernel's timer calls this from its own thread.
pub(crate) fn interrupted(processor: usize) {
    if let Some(spaces) = spaces() {
        spaces.interrupt(processor);
    }
    crate::interrupt::reach(processor);
}

/// Says that `processor` waits for a host process of the guest, as `word` has it ([`crate::waits`]),
/// and did not follow a timer up for `time`. No test of the kernel and no boot may have this line,
/// so the checks look for how it begins (`.github/scripts/kernel/stands-still.sh`): when it is the
/// kernel's side that lost the process's word, the process's end would only hide that.
pub(crate) fn stands_still(processor: usize, word: u64, interrupts: u64, time: Duration) {
    if let Some((process, wait)) = crate::waits::told(word) {
        eprintln!(
            "hosted: a processor stands still: {processor} waits {} s for the host process {process} of \
             a guest process to {}, and interrupts {interrupts:#x} wait for it",
            time.as_secs(),
            wait.says()
        );
        // After the line, which is there whatever comes of this.
        let known = spaces().map_or_else(String::new, |spaces| spaces.silent(process));
        if !known.is_empty() {
            eprintln!("hosted: of the host process {process}: {known}");
        }
    }
}

/// Ends the process that `word` says a processor waited for all of `time`: the processor goes on then.
pub(crate) fn end_silent(word: u64, time: Duration) {
    let (Some(spaces), Some((process, wait))) = (spaces(), crate::waits::told(word)) else {
        return;
    };
    eprintln!(
        "hosted: the host process {process} of a guest process was to {} for {} s and is ended{}",
        wait.says(),
        time.as_secs(),
        match spaces.end_silent(process) {
            true => "",
            false => ", but it is not known any more",
        }
    );
}

/// Where the processors of the kernel that runs sleep for each other's locks.
pub(crate) fn locks() -> Option<&'static Seats> {
    time().map(Shared::locks)
}

/// The variable of the kernel's process that has programs' threads carry processors, with `on`. Off until that is
/// measured to bring more than it takes: Android started one to four seconds later with it.
pub const IDLE_CARRIED: &str = "DSX_IDLE_CARRIED";

/// Whether a program's thread that sleeps in its compartment may sleep in its processor's place: where the
/// kernel's code there goes on by itself behind the way out, and a thread sleeps on two events at once.
fn idle_carried() -> bool {
    cfg!(all(windows, target_arch = "x86_64"))
        && std::env::var_os(IDLE_CARRIED).is_some_and(|said| said == "on")
}

/// What the kernel's `processor` sleeps on, for its thread to wait on beside the word of a program's thread that
/// may carry it (`dsx_syscall::Channel::reply_and_next_beside`). `None` where no thread does.
pub fn ring_of(processor: usize) -> Option<usize> {
    time().and_then(|time| time.ring_of(processor))
}

/// The thread of `processor` went on with what a program's thread had left in its place, and that one may wait for
/// its ring for as long as `waits` says so (`dsx_syscall::Channel::leaves_beside`). The next has another ring.
pub fn leaves_near(processor: usize, waits: crate::time::Waits) {
    if let Some(time) = time() {
        time.leaves_near(processor, waits);
    }
}

/// Ends the host process `process`, whose thread holds a lock of the kernel's and does not come out of
/// the kernel's code, though the host was asked to run it for twice [`crate::time::LONG`].
pub(crate) fn end_holder(process: u32) {
    let word = u64::from(process) << 8 | crate::waits::Wait::Lock as u64;
    end_silent(word, 2 * crate::time::LONG);
}

kernel_abi! {
fn lock_wait(word: *const AtomicU32, value: u32, holder: u64, how: u64) {
    let Some(time) = time() else {
        return;
    };
    let pending = (how & 1 != 0).then(|| time.waiting());
    // SAFETY: the kernel passes the word of a lock of its own, which is there while it waits for it.
    let word = unsafe { &*word };
    (time.locks()).wait(processor(), (word, value), holder, pending, how & 2 != 0);
}
}

kernel_abi! {
/// The word is only compared, as in [`lock_kick`].
fn lock_got(word: *const AtomicU32) -> u64 {
    locks().map_or(0, |locks| locks.got(processor(), word)).into()
}
}

kernel_abi! {
/// The word is only compared: its lock may be gone.
fn lock_kick(word: *const AtomicU32, who: u64) {
    if let Some(locks) = locks() {
        locks.kick(word, who);
    }
}
}

kernel_abi! {
fn processor_run(processor: u64) -> u64 {
    let locks = locks().zip(usize::try_from(processor).ok());
    u64::from(locks.is_some_and(|(locks, processor)| locks.runs(processor)))
}
}

kernel_abi! {
fn lock_spun() {
    if let Some(locks) = locks() {
        locks.spun(processor());
    }
}
}

/// The code the kernel halted with, from whichever processor halted it, with
/// [`HALT_SAID`] set. 0 until a processor halts.
static HALTED: AtomicU64 = AtomicU64::new(0);
/// The stack pointer the kernel halted with, until it is told.
static HALT_STACK: AtomicU64 = AtomicU64::new(0);
const HALT_SAID: u64 = 1 << 32;

/// What the thread of a processor that stopped leaves the kernel with. The kernel's halt
/// code is what [`HALTED`] holds.
const STOPPED: i32 = i32::MIN;

/// The table the kernel was entered with, for the threads of the processors it starts.
static TABLE: AtomicPtr<HostTable> = AtomicPtr::new(std::ptr::null_mut());

/// The threads of the processors after the first, for `run` to wait for when the kernel
/// ends.
static STARTED: Mutex<Vec<JoinHandle<()>>> = Mutex::new(Vec::new());

fn processor_threads() -> std::sync::MutexGuard<'static, Vec<JoinHandle<()>>> {
    STARTED.lock().unwrap_or_else(|held| held.into_inner())
}

kernel_abi! {
/// Called on a task's stack of the kernel: it takes no lock and calls nothing that could
/// need more of it.
fn halt(code: i32) -> ! {
    let said = HALTED.compare_exchange(
        0,
        HALT_SAID | u64::from(code as u32),
        Ordering::AcqRel,
        Ordering::Acquire,
    );
    if said.is_ok() {
        // This frame is on the stack of the kernel's task that halts.
        HALT_STACK.store(std::ptr::from_ref(&code) as u64, Ordering::Release);
    }
    // SAFETY: only the kernel calls this, on a thread that `kernel_enter` took into it, and
    // the stack pointer is the one that call left for this thread.
    unsafe { kernel_leave(code, entered_from()) }
}
}

kernel_abi! {
fn processor_stop() -> ! {
    // SAFETY: as for `halt`.
    unsafe { kernel_leave(STOPPED, entered_from()) }
}
}

/// Who hears of a fault in the kernel's code ([`Options::on_fault`]), until it is told.
static ON_FAULT: Mutex<Option<fn(Fault)>> = Mutex::new(None);

/// Who hears of the kernel's halt.
static ON_HALT: Mutex<Option<OnHalt>> = Mutex::new(None);

/// Tells of the kernel's fault or its halt, if that is why the calling thread left the kernel.
fn tell_end() {
    let stack = HALT_STACK.swap(0, Ordering::AcqRel);
    if stack != 0 {
        let told = (ON_HALT.lock().unwrap_or_else(|held| held.into_inner())).take();
        if let Some(told) = told {
            told(HALTED.load(Ordering::Acquire) as u32 as i32, stack);
        }
    }
    if let Some(fault) = crate::fault::taken_here() {
        let told = (ON_FAULT.lock().unwrap_or_else(|held| held.into_inner())).take();
        if let Some(told) = told {
            told(fault);
        }
    }
}

kernel_abi! {
fn processor_start(processor: u64, entry: u64) -> u64 {
    let table = TABLE.load(Ordering::Acquire) as usize;
    let count = time().map_or(0, Shared::processors);
    if table == 0 || processor == 0 || processor >= count as u64 {
        return 0;
    }
    if let Some(time) = time() {
        time.works(true);
    }
    let spawned = std::thread::Builder::new()
        .name(format!("kernel processor {processor}"))
        .spawn(move || {
            let _placed = crate::processors::place(processor as usize);
            set_processor(processor as usize);
            let begun = crate::interrupt::begin(processor as usize);
            if let Some(time) = time() {
                crate::waits::noting_in(time.noted(processor as usize), || {
                    // SAFETY: `entry` is the kernel's, and the table and all it points at live
                    // until `run` has waited for this thread.
                    unsafe { kernel_enter(entry, table as *const HostTable) }
                });
            }
            drop(begun);
            tell_end();
        });
    match spawned {
        Ok(thread) => {
            processor_threads().push(thread);
            1
        }
        Err(_) => {
            if let Some(time) = time() {
                time.works(false);
            }
            0
        }
    }
}
}

kernel_abi! {
fn interrupt_send(processor: u64, interrupts: u64) {
    if let Some(time) = time() {
        time.raise(processor as usize, interrupts);
    }
}
}

kernel_abi! { extern {
    /// Calls `entry` with `table` and comes back when the kernel halts, with its code.
    fn kernel_enter(entry: u64, table: *const HostTable) -> i32;
    /// Returns from the `kernel_enter` that this thread is inside, with `code`. `stack` is
    /// what that call told `entered_at`.
    fn kernel_leave(code: i32, stack: u64) -> !;
} }

// The kernel calls the host from whichever of its tasks runs, on that task's stack: a few
// pages of the kernel's own memory, which the host knows nothing of and which hold far less
// than a call into the host may need. So each call the table offers moves to the host
// thread's own stack first, below where it stood when it entered the kernel, and back when
// the call returns. The arguments are in registers and stay there. Calls do not nest: the
// host never calls the kernel back. The processor counts as in the host from the start of the
// call, and it goes back into the kernel's code through `dsx_kernel_back`, which takes the
// interrupts that came meanwhile (`crate::interrupt`).
//
// A caller that is on the host thread's stack already stays where it is: the kernel's first
// instructions run there, before it has a stack of its own, and moving up would overwrite
// what the caller has on it. The kernel's own stacks are in its memory, which is not within
// this distance below the host thread's stack.
const ON_THE_HOSTS_STACK: u64 = 1 << 20;

#[cfg(target_arch = "x86_64")]
macro_rules! on_the_hosts_stack {
    ($($from_kernel:ident => $answer:ident;)*) => {$(
        global_asm!(
            ".globl {from_kernel}",
            "{from_kernel}:",
            "push rbp",
            "mov rbp, rsp",
            // The arguments wait on the task's stack while the thread's own word is read.
            "push rdi",
            "push rsi",
            "push rdx",
            "push rcx",
            "push r8",
            "push r9",
            // Where the kernel's frame is.
            "mov rdi, rbp",
            "call {entered}",
            "pop r9",
            "pop r8",
            "pop rcx",
            "pop rdx",
            "pop rsi",
            "pop rdi",
            "mov r11, rax",
            "sub r11, rsp",
            "cmp r11, {near}",
            "jb 2f",
            "mov rsp, rax",
            "2:",
            "and rsp, -16",
            "call {answer}",
            "mov rsp, rbp",
            "pop rbp",
            "jmp {back}",
            from_kernel = sym $from_kernel,
            answer = sym $answer,
            entered = sym crate::interrupt::call_entered,
            back = sym crate::interrupt::dsx_kernel_back,
            near = const ON_THE_HOSTS_STACK,
        );
    )*};
}

// On ARM64 the call came with `bl` or `blr`, so where it goes back to is in the link register,
// which waits on the task's stack with the frame pointer, and goes to `dsx_kernel_back` in x15:
// the kernel's code never uses x15 (it is built with that register fixed), nor x18, which stays
// the host's own.
#[cfg(target_arch = "aarch64")]
macro_rules! on_the_hosts_stack {
    ($($from_kernel:ident => $answer:ident;)*) => {$(
        global_asm!(
            ".globl {from_kernel}",
            "{from_kernel}:",
            "stp x29, x30, [sp, #-16]!",
            "mov x29, sp",
            // The arguments wait on the task's stack while the thread's own word is read.
            "stp x0, x1, [sp, #-64]!",
            "stp x2, x3, [sp, #16]",
            "stp x4, x5, [sp, #32]",
            "stp x6, x7, [sp, #48]",
            // Where the kernel's frame is.
            "mov x0, x29",
            "bl {entered}",
            "mov x9, x0",
            "ldp x2, x3, [sp, #16]",
            "ldp x4, x5, [sp, #32]",
            "ldp x6, x7, [sp, #48]",
            "ldp x0, x1, [sp], #64",
            "mov x10, sp",
            "sub x11, x9, x10",
            "mov x12, #{near}",
            "cmp x11, x12",
            "b.lo 2f",
            "mov x10, x9",
            "2:",
            "and sp, x10, #-16",
            "bl {answer}",
            "mov sp, x29",
            "ldp x29, x30, [sp], #16",
            "mov x15, x30",
            "b {back}",
            from_kernel = sym $from_kernel,
            answer = sym $answer,
            entered = sym crate::interrupt::call_entered,
            back = sym crate::interrupt::dsx_kernel_back,
            near = const ON_THE_HOSTS_STACK,
        );
    )*};
}
// The table, the calls that move to the host thread's stack and `host_table!`, which fills
// them in, are generated from host_table.calls when this crate builds.
include!(concat!(env!("OUT_DIR"), "/host_table.rs"));

// The kernel does not return, so leaving it is putting the stack pointer back to where
// `kernel_enter` had it and returning from there. The registers a System V function must keep
// are pushed before the call and popped after it. The stack is 16 bytes aligned at the call,
// as the kernel's code expects.
#[cfg(target_arch = "x86_64")]
global_asm!(
    ".globl {enter}",
    "{enter}:",
    "push rbp",
    "push rbx",
    "push r12",
    "push r13",
    "push r14",
    "push r15",
    // The thread remembers where its stack is now: the entry and the table wait meanwhile.
    "push rdi",
    "push rsi",
    "sub rsp, 8",
    "lea rdi, [rsp + 24]",
    "call {at}",
    "add rsp, 8",
    "pop rsi",
    "pop rdi",
    "mov rax, rdi",
    "mov rdi, rsi",
    "sub rsp, 8",
    "call rax",
    "ud2",
    ".globl {leave}",
    "{leave}:",
    "mov eax, edi",
    "mov rsp, rsi",
    "pop r15",
    "pop r14",
    "pop r13",
    "pop r12",
    "pop rbx",
    "pop rbp",
    "ret",
    enter = sym kernel_enter,
    leave = sym kernel_leave,
    at = sym entered_at,
);

// On ARM64 the registers an AAPCS64 function must keep are x19 to x29, the link register and
// the low halves of v8 to v15. They are stored before the call and loaded after it, with the
// entry and the table beside them while the thread says where its stack is. The stack is 16
// bytes aligned at the call. x18 is the host's own on Windows and macOS, and the kernel's code
// never touches it.
#[cfg(target_arch = "aarch64")]
global_asm!(
    ".globl {enter}",
    "{enter}:",
    "sub sp, sp, #176",
    "stp x19, x20, [sp, #0]",
    "stp x21, x22, [sp, #16]",
    "stp x23, x24, [sp, #32]",
    "stp x25, x26, [sp, #48]",
    "stp x27, x28, [sp, #64]",
    "stp x29, x30, [sp, #80]",
    "stp d8, d9, [sp, #96]",
    "stp d10, d11, [sp, #112]",
    "stp d12, d13, [sp, #128]",
    "stp d14, d15, [sp, #144]",
    "stp x0, x1, [sp, #160]",
    "mov x0, sp",
    "bl {at}",
    "ldp x9, x0, [sp, #160]",
    "mov x29, #0",
    "blr x9",
    "brk #0x3e8",
    ".globl {leave}",
    "{leave}:",
    "mov sp, x1",
    "ldp x19, x20, [sp, #0]",
    "ldp x21, x22, [sp, #16]",
    "ldp x23, x24, [sp, #32]",
    "ldp x25, x26, [sp, #48]",
    "ldp x27, x28, [sp, #64]",
    "ldp x29, x30, [sp, #80]",
    "ldp d8, d9, [sp, #96]",
    "ldp d10, d11, [sp, #112]",
    "ldp d12, d13, [sp, #128]",
    "ldp d14, d15, [sp, #144]",
    "add sp, sp, #176",
    "ret",
    enter = sym kernel_enter,
    leave = sym kernel_leave,
    at = sym entered_at,
);
/// Places the kernel in `file`, enters it, and returns how it ended. What the kernel prints
/// goes to `output` as it is printed.
///
/// The call does not return until the kernel halts or faults.
pub fn run(
    file: &[u8],
    options: &Options,
    output: &mut dyn FnMut(&[u8]),
) -> Result<Ended, StartError> {
    run_with(file.to_vec(), options.clone(), output, &NoSpaces)
}

/// As [`run`], on a host that keeps the address spaces of the guest's processes in `spaces`.
///
/// The bytes of `file` and of the first files are given up once the kernel's memory holds them,
/// before it is entered: nothing reads them again, however long the kernel runs.
pub fn run_with(
    file: Vec<u8>,
    options: Options,
    output: &mut dyn FnMut(&[u8]),
    spaces: &dyn Spaces,
) -> Result<Ended, StartError> {
    run_from(Source::Bytes(file), options, output, spaces)
}

/// As [`run_with`], with the kernel's image in `image`, an open file. The kernel's code and
/// read-only data are not copied: they are the host's cache of the file, shown where the image
/// puts them, which the host drops when nothing uses them and reads again when something does.
/// A page of them becomes this process's own only where it is written, as its relocations are.
/// Its writable parts are copied. When the kernel halts, it says how its image's pages are held.
pub fn run_image(
    image: &CodeFile,
    options: Options,
    output: &mut dyn FnMut(&[u8]),
    spaces: &dyn Spaces,
) -> Result<Ended, StartError> {
    run_from(Source::File(image), options, output, spaces)
}

/// Where the kernel's image is: bytes the caller read, or its file.
enum Source<'a> {
    Bytes(Vec<u8>),
    File(&'a CodeFile),
}

/// The runs of the image, whole pages of `grain` bytes each, that hold its code: each segment that
/// runs, its start rounded down and its end up. An error when a segment the kernel writes lies in
/// one of those pages, which a host that never lets memory be written and run at once could not
/// give both.
fn code_runs(segments: &[crate::image::Segment], grain: u64) -> io::Result<Vec<(u64, u64)>> {
    let mut runs: Vec<(u64, u64)> = Vec::new();
    for segment in segments
        .iter()
        .filter(|it| it.access.execute && it.size > 0)
    {
        let start = segment.address / grain * grain;
        let end = (segment.address + segment.size).next_multiple_of(grain);
        match runs.last_mut() {
            Some(last) if last.0 + last.1 >= start => last.1 = end.max(last.0 + last.1) - last.0,
            _ => runs.push((start, end - start)),
        }
    }
    let written = segments.iter().filter(|it| it.access.write && it.size > 0);
    for segment in written {
        let (start, end) = (segment.address, segment.address + segment.size);
        if runs.iter().any(|&(at, len)| start < at + len && at < end) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "the kernel's image has data it writes at {start:#x} in a page of {grain} \
                     bytes that holds its code: it was not built for this host's pages"
                ),
            ));
        }
    }
    Ok(runs)
}

/// Whether a guest process of `addresses` bytes of addresses has enough of them for its program
/// beside the `host_pages` pages that are the host's own there: at least half. A host may give a
/// process as few as 512 GiB, and the host's pages grow with the kernel's memory.
fn addresses_left(addresses: u64, host_pages: u64) -> Result<(), StartError> {
    let host = host_pages.saturating_mul(dsx_memory::PAGE);
    if host > addresses / 2 {
        return Err(StartError::TooFewAddresses { host, addresses });
    }
    Ok(())
}

/// Where the code of `image` and its read-only data are, in whole pages. Code in a segment of its own behind
/// those is what the kernel frees once it has started (macOS), and runs in no compartment.
fn constants(image: &Image<'_>) -> [Range<u64>; 2] {
    let whole = |execute: bool| {
        let parts = (image.segments().iter())
            .filter(|it| it.size > 0 && !it.access.write && it.access.execute == execute)
            .take(if execute { 1 } else { usize::MAX });
        let page = dsx_memory::PAGE;
        parts.fold(0..0, |all: Range<u64>, it| {
            let (from, to) = (it.address / page * page, it.address + it.size);
            match all.is_empty() {
                true => from..to.next_multiple_of(page),
                false => all.start.min(from)..all.end.max(to.next_multiple_of(page)),
            }
        })
    };
    [whole(true), whole(false)]
}

/// The code of `image` and its constants, where each compartment can be given them at once, with the pieces
/// at their start that are the file's as they are. `from_file` says where each piece of the image is there.
#[cfg(any(windows, target_os = "macos"))]
fn given_at_once(
    image: &Image<'_>,
    from_file: &[Option<u64>],
) -> Result<Option<dsx_memory::pool::Block>, ImageError> {
    let [code, constants] = constants(image);
    let Some(all) = dsx_memory::pool::constant_block(&code, &constants) else {
        return Ok(None);
    };
    let view = dsx_memory::VIEW;
    let piece = |at: u64| from_file.get((at / view) as usize).copied().flatten();
    let mut given = dsx_memory::pool::Block::of_memory(all);
    if let Some(from) = piece(given.all.start) {
        given.from = from;
        let end = image.first_moved()?.min(given.all.end);
        while given.file_end + view <= end
            && piece(given.file_end) == Some(from + (given.file_end - given.all.start))
        {
            given.file_end += view;
        }
    }
    Ok(Some(given))
}

/// Where the kernel's `memory` is, which begins at `address` with `image`.
fn place(image: &Image<'_>, address: u64, memory: &Pool) -> crate::spaces::KernelPlace {
    let len = memory.inside_len();
    let [code, constants] = constants(image);
    crate::spaces::KernelPlace {
        base: address,
        len: len - len % dsx_memory::VIEW,
        code,
        constants,
    }
}

fn run_from(
    source: Source<'_>,
    mut options: Options,
    output: &mut dyn FnMut(&[u8]),
    spaces: &dyn Spaces,
) -> Result<Ended, StartError> {
    // The compartments of the programs then reach all of the kernel's memory: it lies in one range of
    // addresses, in pieces that each can be given. Elsewhere what only the kernel's own process reads
    // is that process's alone.
    let inside = spaces.runs_kernel();
    let (bytes, image_file) = match &source {
        Source::Bytes(bytes) => (bytes.as_slice(), None),
        Source::File(code) => (code.bytes(), Some(*code)),
    };
    let image = Image::parse(bytes)?;
    if Some(image.machine()) != crate::image::Machine::HOST {
        return Err(ImageError::Processor(image.machine()).into());
    }
    // Without it the memory might begin where the kernel destroys what is on its disks.
    let block = image.block().ok_or(ImageError::NoBlock)?;
    let said = image.stacks();
    let span = image.span();
    let view = dsx_memory::VIEW;
    // Where each piece of the image comes from: a piece of its file, or a copy.
    #[cfg_attr(not(any(windows, target_os = "macos")), allow(unused_mut))]
    let mut from_file: Vec<Option<u64>> = (0..span as u64)
        .step_by(view as usize)
        .map(|at| image_file.and(image.file_piece(at, view)))
        .collect();
    // Each compartment has the kernel's code and its constants at once. The kernel never frees them, and
    // nothing else is in their pieces. All processes have the same bytes there, so of the file are only
    // the pieces before the first that this process writes an address in.
    #[cfg(any(windows, target_os = "macos"))]
    let given = match inside {
        true => {
            let given = given_at_once(&image, &from_file)?;
            let first = given.as_ref().map_or(0..0, |it| it.all.start..it.file_end);
            for (index, from) in from_file.iter_mut().enumerate() {
                if !first.contains(&(index as u64 * view)) {
                    *from = None;
                }
            }
            given
        }
        false => None,
    };
    let first_files = options.first_files.len();
    let first_files_room = first_files.next_multiple_of(dsx_memory::PAGE as usize);
    let needed = span.saturating_add(first_files_room);
    if needed >= options.memory {
        return Err(StartError::TooLittleMemory {
            image: needed,
            memory: options.memory,
        });
    }
    let command_line =
        CString::new(options.command_line.as_str()).map_err(|_| StartError::CommandLine)?;
    let folders = Folders::new(&options.folders).map_err(StartError::Folders)?;
    if let Some(connect) = &options.offered {
        (folders.follow(connect.clone())).map_err(StartError::Folders)?;
    }

    // The kernel's physical memory is a pool: what the kernel hands a process as a page is a
    // page of it, which that process's own view of the pool holds as well.
    // It begins where the kernel can use it: at a multiple of the kernel's largest block.
    let (len, room) = (options.memory as u64, options.file_room as u64);
    let map_range = options.map_range as u64;
    let beside = |memory: Pool| Ok((memory, Window::reserve(map_range)?));
    let memory = match &options.memory_in {
        #[cfg(target_os = "linux")]
        Some(folder) => Pool::for_kernel_in(len, room, block, folder).and_then(beside),
        #[cfg(any(windows, target_os = "macos"))]
        _ if inside => {
            // The table of who has which page is in the kernel's reach there too.
            let tables = crate::owners::Owners::table_len(len).next_multiple_of(dsx_memory::VIEW);
            // What the kernel maps begins and ends at a whole GiB of addresses, which its tables for
            // the compartments need: up to two more, of addresses alone.
            Pool::for_kernel_with_window(len, room, map_range + (2 << 30), tables, block)
        }
        _ => Pool::for_kernel(len, room, block).and_then(beside),
    };
    let (memory, window) = memory.map_err(StartError::Memory)?;
    let memory = Arc::new(memory);
    spaces.begin(&memory);
    let (user_start, user_end) = spaces.addresses();
    addresses_left(user_end - user_start, spaces.host_pages())?;
    #[cfg(any(windows, target_os = "macos"))]
    if let Some(given) = &given {
        (memory.commit_block(given, image_file)).map_err(StartError::Memory)?;
    }
    // The image's code and read-only data are pieces of its file; the rest is committed now,
    // and the rest of the memory when it is first touched.
    for (index, from) in from_file.iter().enumerate() {
        let at = index as u64 * view;
        let len = view.min(span as u64 - at);
        match (image_file, from) {
            // The programs' processes have them too, and they are there already.
            (Some(_), Some(_)) if inside => Ok(()),
            (Some(file), Some(from)) => memory.show_code(at, file, *from, view),
            _ => memory.commit(at, len),
        }
        .map_err(StartError::Memory)?;
    }
    let first_files_at = (options.memory - first_files_room) as u64;
    if first_files > 0 {
        memory
            .commit(first_files_at, first_files as u64)
            .and_then(|()| memory.write(first_files_at, &options.first_files))
            .map_err(StartError::Memory)?;
        options.first_files = Vec::new();
    }
    let mapped = Mapped {
        window,
        memory: Arc::clone(&memory),
    };
    // On a host that never lets memory be written and run at once, the code is sealed once its
    // addresses are filled in: whole pages of the host's, which hold no data the kernel writes.
    let sealed = match memory.code_grain() {
        Some(grain) => code_runs(image.segments(), grain).map_err(StartError::Memory)?,
        None => Vec::new(),
    };
    let address = memory.address(0) as u64;
    if inside && !spaces.kernel_inside(&place(&image, address, &memory)) {
        return Err(StartError::NoPlaceInside);
    }
    let shown = |at: u64| {
        from_file
            .get((at / view) as usize)
            .is_some_and(Option::is_some)
    };
    // SAFETY: the pool's view begins with `span` bytes that are committed or the image file's
    // copy-on-write pages, fewer than the pool has, that nothing else uses until the kernel is
    // entered. The pool is new, so what is not the file's holds zeros, and a page of the image
    // that starts as zeros is left for the kernel to touch first, or never.
    let placed = image.place_on_zeros(
        unsafe { std::slice::from_raw_parts_mut(memory.address(0), span) },
        address,
        view,
        shown,
    )?;
    // SAFETY: as above. The set that runs is behind the pieces that the programs have from the file already
    // ([`Image::first_moved`]).
    let whole = unsafe { std::slice::from_raw_parts_mut(memory.address(0), span) };
    image.uses_branches(whole, spaces.branches())?;
    drop(image);
    drop(source);
    // The pieces of the file may be run already.
    for (index, from) in from_file.iter().enumerate() {
        let at = index as u64 * view;
        if from.is_none() {
            (memory.allow_code(at, view.min(span as u64 - at))).map_err(StartError::Memory)?;
        }
    }
    for (at, len) in sealed {
        memory.seal_code(at, len).map_err(StartError::Memory)?;
    }

    let mut output = Output { write: output };
    let output: *mut Output<'_> = &mut output;
    if OUTPUT
        .compare_exchange(
            std::ptr::null_mut(),
            output.cast(),
            Ordering::AcqRel,
            Ordering::Acquire,
        )
        .is_err()
    {
        return Err(StartError::AlreadyRunning);
    }
    let map_start = mapped.window.address() as u64;
    let Some(stacks) = crate::interrupt::stacks_in(
        said,
        address..address + memory.len(),
        map_start..map_start + mapped.window.len(),
    ) else {
        OUTPUT.store(std::ptr::null_mut(), Ordering::Release);
        return Err(ImageError::Stacks(said).into());
    };
    // The kernel's first processor is this thread; it starts the others itself.
    let free = span as u64..first_files_at;
    let pending = Words::first_in(&memory, free, options.processors.max(1));
    let counter = spaces.counter();
    let started = pending.and_then(|pending| {
        // The kernel's code in the compartments asks for its times by the processor's counter, and says
        // there which processor sleeps.
        let asks = match inside {
            true => {
                let behind = pending.end(&memory)..first_files_at;
                let count = crate::asks::Asks::count(options.processors.max(1));
                let words = Words::first_in(&memory, behind, count)?;
                Some(crate::asks::Asks::new(words, counter))
            }
            false => None,
        };
        Time::carried(pending, asks, idle_carried())
    });
    let started = started.and_then(|time| {
        Watch::new(
            address..address + span as u64,
            map_start..map_start + mapped.window.len(),
            kernel_leave as *const () as u64,
        )
        .map(|watch| (time, watch))
    });
    let (time, watch) = match started {
        Ok(started) => started,
        Err(why) => {
            OUTPUT.store(std::ptr::null_mut(), Ordering::Release);
            return Err(StartError::Memory(why));
        }
    };
    // A processor that runs the kernel's own code is brought to its interrupts as they come.
    let interrupts = match crate::interrupt::Interrupts::new(
        stacks,
        address..address + span as u64,
        map_start..map_start + mapped.window.len(),
        time.shared().pending(),
        time.shared().processors(),
    ) {
        Ok(interrupts) => interrupts,
        Err(why) => {
            OUTPUT.store(std::ptr::null_mut(), Ordering::Release);
            return Err(StartError::Memory(why));
        }
    };
    if let Some(rings) = time.shared().rings_given() {
        if spaces.kernel_rings(&rings) {
            time.shared().rung_inside();
        }
    }
    TIME.store(
        std::ptr::from_ref(time.shared()).cast_mut(),
        Ordering::Release,
    );
    // SAFETY: the reference is only used through `SPACES`, which is cleared below before
    // this returns and `spaces` can end.
    let spaces: &'static dyn Spaces = unsafe { std::mem::transmute(spaces) };
    SPACES.store(std::ptr::from_ref(&spaces).cast_mut(), Ordering::Release);
    let counted = counter.and_then(|counter| {
        let time = time.share();
        Kept::new(counter, move || {
            time.slept();
            time.raise(0, IRQ_CLOCK);
        })
    });
    COUNTER.store(
        counted.as_ref().map_or(std::ptr::null_mut(), |kept| {
            std::ptr::from_ref(kept).cast_mut()
        }),
        Ordering::Release,
    );
    let table = host_table! {
        localhost: options.localhost.is_some().into(),
        memory_base: address,
        memory_size: memory.len(),
        vmalloc_start: mapped.window.address() as u64,
        vmalloc_end: mapped.window.address() as u64 + mapped.window.len(),
        command_line: command_line.as_ptr().cast(),
        pending: time.shared().pending(),
        user_start,
        user_end,
        processors: options.processors.max(1) as u64,
        file_room: memory.room(),
        page_owners: spaces.owners().map_or(0, |owners| owners.address()),
        page_owners_shift: u64::from(crate::owners::Owners::part().ilog2()),
        page_owners_there: spaces.owners().map_or(0, |owners| owners.there()),
        first_files: first_files_at,
        first_files_size: first_files as u64,
        memory_ready: memory.parts() as u64,
        passes: u64::from(spaces.passes()),
        host_pages: spaces.host_pages(),
        host_thread_pages: spaces.host_thread_pages(),
        counter_frequency: counted.as_ref().map_or(0, |kept| kept.counter().frequency),
        counter_slack: counted.as_ref().map_or(0, |kept| kept.counter().slack),
        host_clock: spaces.host_clock(),
        last_lines: options.last_lines,
        inside: inside.into(),
        timer_asks: time.shared().asks(),
        cleared_as_one: dsx_files::folder::CLEARED_AS_ONE,
        memory_tries: crate::fault::reports_are_long().into(),
        empties_for_all: Pool::EMPTIES_FOR_ALL.into(),
        kernel_undefined: cfg!(windows).into(),
        memory_waits: cfg!(windows).into(),
        carries: time.shared().ring_of_timer(),
    };
    let pages_of_files = Shown::new(memory.clone());
    SHOWN.store(
        std::ptr::from_ref(&pages_of_files).cast_mut(),
        Ordering::Release,
    );
    MAPPED.store(std::ptr::from_ref(&mapped).cast_mut(), Ordering::Release);
    folders.on_pieces({
        let time = time.share();
        move |news| {
            time.raise(
                0,
                match news {
                    PieceNews::Came => IRQ_PIECES,
                    PieceNews::Goes => IRQ_GOES,
                },
            )
        }
    });
    FOLDERS.store(std::ptr::from_ref(&folders).cast_mut(), Ordering::Release);
    let links = Links::new(&options.links, {
        let time = time.share();
        move || time.raise(0, IRQ_LINK)
    })
    .with_seeking({
        let time = time.share();
        move || time.raise(0, IRQ_NETWORK)
    })
    .with_served(&options.served, gather(&memory))
    .with_lending(lend(&memory))
    .with_loans(locate(&memory))
    .with_reaches(&options.reaches);
    let own = (options.keeps).map(|it| Arc::new(crate::guard::Own::new(it.ask())));
    let guard = own.clone().map(crate::guard::Guard::new);
    let links = match (options.keeps, guard) {
        (Some(crate::guard::Keeps::Everything(_)), Some(guard)) => links.with_guard(guard),
        (Some(crate::guard::Keeps::Connections(_)), Some(guard)) => {
            links.with_connection_guard(guard)
        }
        (Some(crate::guard::Keeps::Echoes(_)), Some(guard)) => links.with_echo_guard(guard),
        _ => links,
    };
    let links = match options.listening {
        Some(told) => links.with_listening(told),
        None => links,
    }
    .with_localhost(options.localhost);
    LINKS.store(std::ptr::from_ref(&links).cast_mut(), Ordering::Release);
    let networks = Networks::with_own(
        {
            let time = time.share();
            move || time.raise(0, IRQ_NETWORK)
        },
        own,
    );
    NETWORKS.store(std::ptr::from_ref(&networks).cast_mut(), Ordering::Release);
    let pressure = Pressure::new({
        let time = time.share();
        move || time.raise(0, IRQ_PRESSURE)
    });
    PRESSURE.store(std::ptr::from_ref(&pressure).cast_mut(), Ordering::Release);
    let gpu = Gpu::new({
        let time = time.share();
        move || time.raise(0, IRQ_DEVICE)
    });
    GPU.store(std::ptr::from_ref(&gpu).cast_mut(), Ordering::Release);
    spaces.on_wake(Box::new({
        let time = time.share();
        move || time.raise(0, IRQ_GUEST)
    }));
    spaces.on_free_queue(Box::new({
        let time = time.share();
        move || time.raise(0, IRQ_QUEUE)
    }));
    spaces.on_named(Box::new({
        let time = time.share();
        move || time.raise(0, IRQ_PROGRAM)
    }));
    spaces.on_gone(Box::new({
        let time = time.share();
        move || time.raise(0, IRQ_GONE)
    }));
    spaces.on_ended(Box::new({
        let time = time.share();
        move || {
            time.missed();
            if NO_ROOM.load(Ordering::Acquire) {
                time.raise(0, IRQ_ROOM);
            }
        }
    }));
    // SAFETY: `placed.entry` is the entry point of an image that was checked and relocated
    // for the executable memory it sits in, and `table`, the memory, `time` and `output` live
    // until
    // the kernel has halted and this returns.
    HALTED.store(0, Ordering::Release);
    REFUSED.store(false, Ordering::Release);
    NO_ROOM.store(false, Ordering::Release);
    *ON_FAULT.lock().unwrap_or_else(|held| held.into_inner()) = options.on_fault;
    *ON_HALT.lock().unwrap_or_else(|held| held.into_inner()) = options.on_halt;
    TABLE.store(std::ptr::from_ref(&table).cast_mut(), Ordering::Release);
    // Bytes given before the kernel started are waiting already: it hears of them at once.
    {
        let mut input_time = INPUT_TIME.lock().unwrap_or_else(|held| held.into_inner());
        *input_time = Some(time.share());
        if !INPUT
            .lock()
            .unwrap_or_else(|held| held.into_inner())
            .is_empty()
        {
            time.shared().raise(0, IRQ_INPUT);
        }
        if POWER.load(Ordering::Acquire) {
            time.shared().raise(0, IRQ_POWER);
        }
        if END.load(Ordering::Acquire) {
            time.shared().raise(0, IRQ_END);
        }
        if FROZEN.load(Ordering::Acquire) {
            time.shared().raise(0, IRQ_FREEZE);
        }
    }
    // The calling thread is the first processor while it is in the kernel, and runs where it
    // ran before once the kernel ends.
    let first = {
        let _placed = crate::processors::place(0);
        let begun = crate::interrupt::begin(0);
        let first = crate::waits::noting_in(time.shared().noted(0), || {
            // SAFETY: as above.
            unsafe { kernel_enter(placed.entry, &table) }
        });
        drop(begun);
        first
    };
    tell_end();
    // The kernel ends on every processor before anything it uses goes: a processor that
    // halts the kernel has stopped the others, and their threads leave it.
    loop {
        let threads = std::mem::take(&mut *processor_threads());
        if threads.is_empty() {
            break;
        }
        for thread in threads {
            let _ = thread.join();
        }
    }
    // Nor does anything go on that one of its tasks waited for.
    crate::aside::over();
    TABLE.store(std::ptr::null_mut(), Ordering::Release);
    *INPUT_TIME.lock().unwrap_or_else(|held| held.into_inner()) = None;
    // What was typed for this kernel, or asked of it, is not for one that starts later.
    POWER.store(false, Ordering::Release);
    END.store(false, Ordering::Release);
    FROZEN.store(false, Ordering::Release);
    INPUT
        .lock()
        .unwrap_or_else(|held| held.into_inner())
        .clear();
    let halted = HALTED.swap(0, Ordering::AcqRel);
    let code = if halted & HALT_SAID != 0 {
        halted as u32 as i32
    } else {
        first
    };
    let fault = crate::fault::taken();
    if image_file.is_some() {
        tell_image_pages(&memory, span as u64, &from_file);
    }
    drop(watch);
    SPACES.store(std::ptr::null_mut(), Ordering::Release);
    MAPPED.store(std::ptr::null_mut(), Ordering::Release);
    FOLDERS.store(std::ptr::null_mut(), Ordering::Release);
    LINKS.store(std::ptr::null_mut(), Ordering::Release);
    NETWORKS.store(std::ptr::null_mut(), Ordering::Release);
    PRESSURE.store(std::ptr::null_mut(), Ordering::Release);
    GPU.store(std::ptr::null_mut(), Ordering::Release);
    SHOWN.store(std::ptr::null_mut(), Ordering::Release);
    COUNTER.store(std::ptr::null_mut(), Ordering::Release);
    drop(counted);
    TIME.store(std::ptr::null_mut(), Ordering::Release);
    drop(time);
    // After the timer's thread, the last to bring a processor to an interrupt.
    drop(interrupts);
    OUTPUT.store(std::ptr::null_mut(), Ordering::Release);
    Ok(match fault {
        Some(fault) => Ended::Faulted(fault),
        None => Ended::Halted(code),
    })
}

#[cfg(test)]
mod address_tests {
    use super::addresses_left;

    #[test]
    fn fr49_a_guest_whose_processes_have_too_few_addresses_is_refused_with_the_reason() {
        let pages = |gib: u64| gib << 18;
        addresses_left(1 << 47, pages(100)).expect("enough");
        addresses_left(1 << 39, pages(256)).expect("half is enough");
        addresses_left(1 << 39, 0).expect("a host with none of its own there");
        let why = addresses_left(1 << 39, pages(256) + 1).expect_err("less than half is left");
        let shown = why.to_string();
        assert!(
            shown.contains("257 GiB") && shown.contains("512 GiB"),
            "{shown}"
        );
    }
}

#[cfg(test)]
mod code_tests {
    use super::code_runs;
    use crate::image::{Access, Segment};

    fn segment(address: u64, size: u64, write: bool, execute: bool) -> Segment {
        Segment {
            address,
            size,
            file_offset: 0,
            file_size: size,
            access: Access {
                read: true,
                write,
                execute,
            },
        }
    }

    #[test]
    fn fr48_the_kernels_code_is_sealed_in_whole_host_pages_apart_from_its_data() {
        let grain = 16 << 10;
        // Code from 0 for 40 KiB, read-only data after it, data from 64 KiB.
        let image = [
            segment(0, 40 << 10, false, true),
            segment(40 << 10, 8 << 10, false, false),
            segment(64 << 10, 16 << 10, true, false),
        ];
        assert_eq!(code_runs(&image, grain).unwrap(), [(0, 48 << 10)]);
    }

    #[test]
    fn fr48_data_in_a_host_page_of_code_is_refused_with_why() {
        let grain = 16 << 10;
        // Data that a kernel built for 4 KiB pages puts right after its code.
        let image = [
            segment(0, 40 << 10, false, true),
            segment(44 << 10, 4 << 10, true, false),
        ];
        let error = code_runs(&image, grain).unwrap_err();
        assert!(error.to_string().contains("0xb000"), "{error}");
    }
}

#[cfg(test)]
mod host_table_tests {
    use super::{HostTable, HOST_TABLE_LAYOUT};

    /// The names in the kernel's `struct hosted_host`, in their order, read from the header the
    /// kernel builds with: the name in `(*name)` of a call, the last word of a value.
    fn kernel_side() -> Vec<String> {
        let header = include_str!("linux/arch/hosted/include/asm/host_table.h");
        let mut names = Vec::new();
        let mut inside = false;
        let mut declaration = String::new();
        for line in header.lines().map(str::trim) {
            if line == "struct hosted_host {" {
                inside = true;
                continue;
            }
            if !inside {
                continue;
            }
            if line == "};" {
                break;
            }
            if line.starts_with("/*") || line.starts_with('*') {
                continue;
            }
            declaration.push_str(line);
            declaration.push(' ');
            if !line.ends_with(';') {
                continue;
            }
            let name = match declaration.split_once("(*") {
                Some((_, rest)) => rest.split(')').next().unwrap_or_default(),
                None => declaration
                    .trim_end()
                    .trim_end_matches(';')
                    .rsplit([' ', '*'])
                    .next()
                    .unwrap_or_default(),
            };
            names.push(name.to_owned());
            declaration.clear();
        }
        names
    }

    #[test]
    fn fr48_the_kernel_and_the_host_lay_the_host_table_out_alike() {
        let kernel = kernel_side();
        let host: Vec<&str> = HOST_TABLE_LAYOUT.iter().map(|(name, _)| *name).collect();
        assert_eq!(
            kernel, host,
            "the kernel's header and the host's table list other entries"
        );
        // Every entry is one word on x86-64, so the n-th lies at 8 n on both sides.
        for (index, (name, at)) in HOST_TABLE_LAYOUT.iter().enumerate() {
            assert_eq!(
                *at,
                index * 8,
                "the host has `{name}` at {at}, not {}",
                index * 8
            );
        }
        assert_eq!(
            std::mem::size_of::<HostTable>(),
            HOST_TABLE_LAYOUT.len() * 8
        );
    }
}
