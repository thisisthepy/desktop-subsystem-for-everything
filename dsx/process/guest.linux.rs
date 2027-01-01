//! What runs inside the host process of a guest process on Linux: the guest's code runs in this
//! process itself, at the guest's addresses, and each call the host's kernel does not carry out
//! itself goes to the guest's kernel through the trap ([`dsx_syscall::trap`]).
//!
//! Every address of the process is the guest's, but for the host's own pages that the guest's
//! kernel set aside (`[host]`, [`crate::layout`]). The host loads this program anywhere, so it
//! begins by moving itself there, in two steps:
//!
//! 1. Placing ([`place`]): the program as the host started it reads its start line, maps its own
//!    segments again from its file inside the host's pages, lays out the stack a new program
//!    starts with there, and leaves through a few instructions copied outside both
//!    ([`dsx_hop`]). Those map the copy's segments, then, from the copy, replace everything
//!    outside the host's pages with empty mappings that take no memory, and start the copy as the
//!    host's kernel starts a program. The C library starts again there and relocates itself.
//! 2. Running ([`run`]): the copy finds every address outside the host's pages taken, so all
//!    that the host's kernel places where the process names no address (the C library's memory)
//!    lands in the one free run left, inside the host's pages. Its own descriptors have the numbers it
//!    was given them by, below all of the guest's; then it has a second thread, and both do nothing but what the kernel's process has
//!    them do ([`crate::errands`]): the first holds what the guest's threads have as descriptors, the
//!    second maps ([`crate::hands`]). The process decides nothing about its memory or its
//!    descriptors, and holds none of the kernel's memory where the guest's code reaches it.
//!
//! A guest thread is a host thread whose pages (its channel, its handler's stack and its own
//! stack) are the run the guest's kernel set aside for it. The kernel's process has the first thread
//! map them and make it there. It takes its filters before anything else, and then runs the
//! guest's code ([`enter_thread`]).
//!
//! The program is built static and position-independent (`-C target-feature=+crt-static`): it has
//! no loader, and nothing of it is anywhere but where it put itself.

#[cfg(target_arch = "x86_64")]
#[path = "guest.linuxX64.rs"]
mod hop;
#[cfg(target_arch = "aarch64")]
#[path = "guest.linuxArm64.rs"]
mod hop;

use super::{live, Failure, FAILED};
use crate::clock::HostClock;
use crate::errands::{self, PAGES_LEN};
use crate::handover;
use crate::hands;
use crate::kernel::{
    BELL, DESCRIPTORS, HANDED_END, HANDED_FROM, KEPT_END, LEADER, MAPPER, PROGRAM,
};
use crate::layout::{
    self, Layout, CLOCK, HEAP, NO_SEQUENCES, PAGE, STACK, THREAD_CHANNEL, THREAD_PAGES,
    THREAD_SIGNAL_STACK,
};
use crate::Start;
use dsx_memory::Room;
use dsx_syscall::pass::{List, DESCRIPTORS_LEN};
use dsx_syscall::trap::{self, Setup};
use dsx_syscall::Channel;
use std::convert::Infallible;
use std::ffi::OsStr;
use std::fs::File;
use std::io::{BufRead, Error, Result};
use std::mem::ManuallyDrop;
use std::ops::Range;
use std::os::fd::{FromRawFd, OwnedFd, RawFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::FileExt;
use std::sync::atomic::{AtomicU64, Ordering};

/// What the placed copy of the program is started with first, then its start line.
const PLACED: &str = "--placed";

/// The end of the addresses a program of the host has.
fn top() -> u64 {
    crate::registers::addresses().1
}

/// The C library's setting for how many pools of memory it keeps (`M_ARENA_MAX`). It keeps one:
/// a pool for each thread would set aside 64 MiB of addresses each, in the host's pages.
const M_ARENA_MAX: libc::c_int = -8;

/// The auxiliary vector's least size of a signal stack, which the C library reads.
const AT_MINSIGSTKSZ: u64 = 51;

/// The most steps the first plan has: with the plan, they fit in a page.
const MOST_OPS: usize = 63;

extern "C" {
    fn mallopt(param: libc::c_int, value: libc::c_int) -> libc::c_int;
    /// The first byte of this program's ELF header, where the host put it: its first segment.
    static __ehdr_start: u8;
    /// The instructions that move the program ([`Plan`]), and where they end: each processor's
    /// are in its own file.
    fn dsx_hop();
    static dsx_hop_end: u8;
}

/// One step of a [`Plan`]: a call to the host's kernel ([`CALL`]), a copy ([`COPY`]: to, from,
/// length) or zeros ([`ZERO`]: to, length).
#[repr(C)]
#[derive(Debug, Clone, Copy)]
struct Op {
    kind: u64,
    number: u64,
    arguments: [u64; 6],
}

const CALL: u64 = 0;
const COPY: u64 = 1;
const ZERO: u64 = 2;

/// What [`dsx_hop`] does: `count` steps from `ops`, then on at `jump` with the stack at `rsp` and
/// `next` as its first argument. A call that fails has its line from `messages` (where each step's
/// line is and how long it is, [`messages`]) written to the descriptor `report`, then the process
/// ends.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
struct Plan {
    ops: u64,
    count: u64,
    rsp: u64,
    jump: u64,
    next: u64,
    messages: u64,
    report: u64,
}

const _: () = assert!(std::mem::size_of::<Op>() == 64 && std::mem::size_of::<Plan>() == 56);

/// What the step `op` asks of the host's kernel, in words.
fn describe(op: &Op) -> String {
    let [a, b, c, d, e, f] = op.arguments;
    match op.number as libc::c_long {
        libc::SYS_mmap => format!(
            "mmap of {b:#x} bytes at {a:#x}, access {c:#x}, flags {d:#x}, descriptor {}, from \
             byte {f:#x}",
            e as i64
        ),
        libc::SYS_munmap => format!("munmap of {b:#x} bytes at {a:#x}"),
        libc::SYS_mprotect => format!("mprotect of {b:#x} bytes at {a:#x} to access {c:#x}"),
        number => format!("system call {number}"),
    }
}

/// The lines [`dsx_hop`] reports a failed step with, to be at `at`: for each step where its line
/// is and how long (none for a step that makes no call), then the lines. Each ends with three
/// digits that the hop replaces with the error's number, and a newline.
fn messages(ops: &[Op], at: u64, host: (u64, u64)) -> Vec<u8> {
    let mut entries: Vec<u64> = Vec::with_capacity(ops.len() * 2);
    let mut lines = Vec::new();
    let mut line_at = at + ops.len() as u64 * 16;
    for (index, op) in ops.iter().enumerate() {
        if op.kind != CALL {
            entries.extend([0, 0]);
            continue;
        }
        let line = format!(
            "the guest process cannot run: moving it into its host pages at {:#x} to {:#x}, step \
             {index}, {}, failed with error 0x000\n",
            host.0,
            host.1,
            describe(op)
        );
        entries.extend([line_at, line.len() as u64]);
        line_at += line.len() as u64;
        lines.extend_from_slice(line.as_bytes());
    }
    let mut bytes = bytes_of(&entries).to_vec();
    bytes.extend_from_slice(&lines);
    bytes
}

fn call(number: libc::c_long, arguments: [u64; 6]) -> Op {
    Op {
        kind: CALL,
        number: number as u64,
        arguments,
    }
}

fn map(at: u64, len: u64, prot: libc::c_int, flags: libc::c_int, fd: RawFd, offset: u64) -> Op {
    call(
        libc::SYS_mmap,
        [
            at,
            len,
            prot as u64,
            (flags | libc::MAP_FIXED) as u64,
            i64::from(fd) as u64,
            offset,
        ],
    )
}

/// An empty mapping, with no access and no memory, so that the addresses are taken.
fn taken(at: u64, len: u64) -> Op {
    let flags = libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_NORESERVE;
    map(at, len, libc::PROT_NONE, flags, -1, 0)
}

/// Moves `pages` to `to`, in place of whatever is there.
fn moved(pages: &Range<u64>, to: u64) -> Op {
    let len = pages.end - pages.start;
    let how = (libc::MREMAP_MAYMOVE | libc::MREMAP_FIXED) as u64;
    call(libc::SYS_mremap, [pages.start, len, len, how, to, 0])
}

fn bytes_of<T: Copy>(values: &[T]) -> &[u8] {
    // SAFETY: plain `repr(C)` values of whole words, read as their bytes.
    unsafe { std::slice::from_raw_parts(values.as_ptr().cast(), std::mem::size_of_val(values)) }
}

/// Where this process reports what goes wrong: the error output it was started with.
const REPORT: RawFd = 2;

fn report(what: &str) {
    let line = format!(
        "the guest process {} cannot run: {what}\n",
        std::process::id()
    );
    // SAFETY: the bytes live for the call.
    unsafe { libc::write(REPORT, line.as_ptr().cast(), line.len()) };
}

fn fail(what: &str) -> ! {
    report(what);
    crate::crash::leave(FAILED)
}

/// The whole life of a guest process's host process: placing itself, as the host started it with
/// the start line in the socket that is its input, or running, as its placed copy. Or that of the process
/// beside it that asks the host for it ([`crate::answers`]).
pub fn main(_input: impl BufRead) -> i32 {
    leaves_no_core();
    let mut arguments = std::env::args_os().skip(1);
    let first = arguments.next();
    if first.as_deref() == Some(OsStr::new(crate::answers::ANSWERS)) {
        return crate::answers::run(std::io::empty());
    }
    if first.as_deref() != Some(OsStr::new(PLACED)) {
        // One that is started by hand has no such socket, and hears so of a line that says nothing.
        let line = match begun() {
            Ok(Some(line)) => line,
            // Its kernel's process is gone.
            Ok(None) => return 0,
            Err(_) => Vec::new(),
        };
        return live(line.as_slice(), place);
    }
    let line = arguments.next().unwrap_or_default();
    let Some(start) = Start::from_line(&line.to_string_lossy()) else {
        fail("the placed program was started without its start line")
    };
    match run(start) {
        Ok(never) => match never {},
        Err(error) => fail(&error.to_string()),
    }
}

/// Has the host write no core file of this process, nor of the program it goes on as and what it forks.
///
/// The host tells nobody that a process ended before its core is written, and the guest's memory is in it: the
/// kernel's process waited some twenty seconds for the answer of one that was gone. What is to be known of a
/// crash the kernel's process writes itself ([`crate::crash`]). With a limit of 1 the host neither writes a file
/// nor starts the program that takes its cores; with 0 it would start that one all the same.
fn leaves_no_core() {
    let one = libc::rlimit {
        rlim_cur: 1,
        rlim_max: 1,
    };
    // SAFETY: a whole limit. Where the administrator set the most to 0 the host refuses this: it writes no file then,
    // but still starts a program that takes its cores, if it has one.
    unsafe { libc::setrlimit(libc::RLIMIT_CORE, &one) };
}

/// What the kernel's process left for this one in the socket it has as its input: its start line, and its
/// files, which are at their numbers from here on. `None` when that process has ended.
fn begun() -> Result<Option<Vec<u8>>> {
    if !handover::ends_with_maker(libc::STDIN_FILENO)? {
        return Ok(None);
    }
    let (line, files) = handover::begun(libc::STDIN_FILENO)?;
    // SAFETY: nothing of this process has a descriptor of its own yet.
    unsafe { handover::put_from(HANDED_FROM, files)? };
    Ok(Some(line))
}

/// What the program's ELF headers say.
struct Elf {
    entry: u64,
    /// Where its program headers are among its segments.
    phdr: u64,
    phnum: u64,
    image: u64,
    loads: Vec<Load>,
}

/// One segment to load (`PT_LOAD`).
struct Load {
    vaddr: u64,
    offset: u64,
    filesz: u64,
    memsz: u64,
    prot: libc::c_int,
}

fn read_elf(program: &File) -> std::result::Result<Elf, Failure> {
    let mut header = [0u8; 64];
    program.read_exact_at(&mut header, 0)?;
    let word = |bytes: &[u8], at: usize, len: usize| {
        let mut value = [0u8; 8];
        value[..len].copy_from_slice(&bytes[at..at + len]);
        u64::from_le_bytes(value)
    };
    if &header[..6] != b"\x7fELF\x02\x01" || word(&header, 16, 2) != 3 {
        return Err("the program is not position-independent".into());
    }
    let (phoff, phentsize, phnum) = (
        word(&header, 32, 8),
        word(&header, 54, 2),
        word(&header, 56, 2),
    );
    let mut headers = vec![0u8; (phoff + phentsize * phnum) as usize];
    program.read_exact_at(&mut headers, 0)?;
    let mut phdr = phoff;
    let mut loads = Vec::new();
    for index in 0..phnum {
        let at = (phoff + index * phentsize) as usize;
        let field = |offset: usize| word(&headers, at + offset, 8);
        match word(&headers, at, 4) {
            // PT_LOAD
            1 => {
                let flags = word(&headers, at + 4, 4);
                let mut prot = 0;
                for (bit, given) in [
                    (4, libc::PROT_READ),
                    (2, libc::PROT_WRITE),
                    (1, libc::PROT_EXEC),
                ] {
                    if flags & bit != 0 {
                        prot |= given;
                    }
                }
                loads.push(Load {
                    offset: field(8),
                    vaddr: field(16),
                    filesz: field(32),
                    memsz: field(40),
                    prot,
                });
            }
            // PT_INTERP
            3 => return Err("the program was built to be loaded by another (not static)".into()),
            // PT_PHDR
            6 => phdr = field(16),
            _ => {}
        }
    }
    let image = layout::image_len(&headers).ok_or("the program has no segment")?;
    Ok(Elf {
        entry: word(&header, 24, 8),
        phdr,
        phnum,
        image,
        loads,
    })
}

/// The lowest address a program may map (`vm.mmap_min_addr`).
pub(crate) fn lowest() -> u64 {
    let read = std::fs::read_to_string("/proc/sys/vm/mmap_min_addr").ok();
    let lowest = (read.and_then(|text| text.trim().parse().ok())).unwrap_or(65536);
    layout::up(lowest)
}

/// `len` free bytes of this process outside `[avoid.0, avoid.1)`.
fn free_outside(len: u64, avoid: (u64, u64)) -> std::result::Result<u64, Failure> {
    let maps = std::fs::read_to_string("/proc/self/maps")?;
    let mut taken: Vec<(u64, u64)> = (maps.lines())
        .filter_map(|line| {
            let (from, to) = line.split_once(' ')?.0.split_once('-')?;
            Some((
                u64::from_str_radix(from, 16).ok()?,
                u64::from_str_radix(to, 16).ok()?,
            ))
        })
        .collect();
    taken.sort_unstable();
    let (mut from, top) = (lowest(), top());
    for (start, end) in taken.into_iter().chain([(top, top)]) {
        for at in [from, avoid.1.max(from)] {
            let clear = at + len <= avoid.0 || at >= avoid.1;
            if at + len <= start.min(top) && clear {
                return Ok(at);
            }
        }
        from = from.max(end);
    }
    Err("no room outside the host's pages to move from".into())
}

/// The stack a new program starts with, as the host's kernel lays it out, ending at `top`: the
/// count of arguments, the arguments, the environment, and the auxiliary vector. The bytes from
/// the stack pointer to `top`, and the stack pointer.
fn first_stack(
    top: u64,
    arguments: &[&[u8]],
    environment: &[&[u8]],
    auxv: &[(u64, u64)],
) -> (Vec<u8>, u64) {
    let mut cursor = top;
    let mut strings = Vec::new();
    for string in arguments.iter().chain(environment) {
        cursor -= string.len() as u64 + 1;
        strings.push((cursor, *string));
    }
    cursor -= 16;
    let random_at = cursor;
    let mut random = [0u8; 16];
    // SAFETY: the buffer is this frame's, as many bytes as said.
    unsafe { libc::getrandom(random.as_mut_ptr().cast(), random.len(), 0) };
    let mut words: Vec<u64> = vec![arguments.len() as u64];
    let (first, rest) = strings.split_at(arguments.len());
    for part in [first, rest] {
        words.extend(part.iter().map(|(at, _)| *at));
        words.push(0);
    }
    for &(key, value) in auxv {
        words.extend([key, value]);
    }
    words.extend([
        libc::AT_RANDOM,
        random_at,
        libc::AT_EXECFN,
        strings[0].0,
        libc::AT_NULL,
        0,
    ]);
    let rsp = (cursor - words.len() as u64 * 8) & !15;
    let mut bytes = vec![0u8; (top - rsp) as usize];
    bytes[..words.len() * 8].copy_from_slice(bytes_of(&words));
    let at = |address: u64| (address - rsp) as usize;
    bytes[at(random_at)..at(random_at) + 16].copy_from_slice(&random);
    for (address, string) in strings {
        bytes[at(address)..at(address) + string.len()].copy_from_slice(string);
    }
    (bytes, rsp)
}

/// The first step: moves the program into the host's pages of the process that `start` names,
/// and starts it there. Returns only when it cannot.
fn place(start: Start) -> std::result::Result<i32, Failure> {
    // The program's own file, which stays open for the steps that map it.
    // SAFETY: the kernel's process gave this process the descriptor of its program.
    let program = ManuallyDrop::new(unsafe { File::from_raw_fd(PROGRAM) });
    let elf = read_elf(&program)?;
    let host_at = start.own_at;
    let layout = Layout::new(elf.image, Room::len_for(start.pool_len));
    let (host_end, top) = (host_at + layout.len, top());
    if host_at % PAGE != 0 || host_at < lowest() || host_end > top {
        return Err("the host's pages of the process are not where a program can be".into());
    }
    let stack_at = host_at + layout.stack;
    // SAFETY: plain values; the call only reads this process's auxiliary vector.
    let aux = |key| unsafe { libc::getauxval(key) };
    let auxv = [
        (libc::AT_PHDR, host_at + elf.phdr),
        (libc::AT_PHENT, 56),
        (libc::AT_PHNUM, elf.phnum),
        (libc::AT_PAGESZ, PAGE),
        (libc::AT_BASE, 0),
        (libc::AT_FLAGS, 0),
        (libc::AT_ENTRY, host_at + elf.entry),
        (libc::AT_UID, aux(libc::AT_UID)),
        (libc::AT_EUID, aux(libc::AT_EUID)),
        (libc::AT_GID, aux(libc::AT_GID)),
        (libc::AT_EGID, aux(libc::AT_EGID)),
        (libc::AT_SECURE, 0),
        (libc::AT_HWCAP, aux(libc::AT_HWCAP)),
        (libc::AT_HWCAP2, aux(libc::AT_HWCAP2)),
        (libc::AT_CLKTCK, aux(libc::AT_CLKTCK)),
        (AT_MINSIGSTKSZ, aux(AT_MINSIGSTKSZ)),
    ];
    let line = start.to_line();
    // The copy goes by the name the program was started with, which is the subsystem's own.
    let started = std::env::args_os().next().unwrap_or_default();
    let name = std::path::Path::new(&started)
        .file_name()
        .unwrap_or(&started);
    let arguments: [&[u8]; 3] = [
        name.as_bytes(),
        PLACED.as_bytes(),
        line.trim_end().as_bytes(),
    ];
    // The copy's C library starts again, and hears the same.
    let (name, value) = NO_SEQUENCES;
    let setting = format!("{name}={value}");
    // Its kernel's process says to the copy whether somebody watches.
    let watched = crate::crash::host::for_copy();
    let environment: Vec<&[u8]> = [Some(setting.as_str()), watched.as_deref()]
        .into_iter()
        .flatten()
        .map(str::as_bytes)
        .collect();
    let (first, rsp) = first_stack(stack_at + STACK, &arguments, &environment, &auxv);

    // The second plan, at the bottom of the copy's stack: everything outside the host's pages
    // is taken, but the copy's heap, which stays free.
    let lowest = lowest();
    let mut last = vec![
        taken(lowest, host_at - lowest),
        taken(host_end, top - host_end),
    ];
    last.extend(hop::before_start());
    let report = REPORT as u64;
    let second_ops = stack_at + std::mem::size_of::<Plan>() as u64;
    let second_messages = second_ops + std::mem::size_of_val(last.as_slice()) as u64;
    let second = Plan {
        ops: second_ops,
        count: last.len() as u64,
        rsp,
        jump: host_at + elf.entry,
        next: 0,
        messages: second_messages,
        report,
    };
    let mut tail = bytes_of(&[second]).to_vec();
    tail.extend_from_slice(bytes_of(&last));
    tail.extend_from_slice(&messages(&last, second_messages, (host_at, host_end)));
    if tail.len() as u64 > STACK {
        return Err("the move's last steps do not fit in the copy's stack".into());
    }

    // Where the first plan runs from: outside the host's pages, and free.
    let hop = dsx_hop as *const () as u64;
    // Both are symbols of this program, whose addresses are taken without reading them.
    let (base, hop_end) = (
        std::ptr::addr_of!(__ehdr_start) as u64,
        std::ptr::addr_of!(dsx_hop_end) as u64,
    );
    let code_len = hop_end - hop;
    let planned = PAGE;
    // The first plan's lines: each step's is at most this long.
    let told = (MOST_OPS as u64) * 16 + (MOST_OPS as u64) * 320;
    let tail_len = layout::up(tail.len() as u64);
    let bounce_len = PAGE
        + layout::up(planned)
        + layout::up(first.len() as u64)
        + tail_len
        + layout::up(told)
        + CLOCK;
    let bounce = free_outside(bounce_len, (host_at, host_end))?;
    let (plan_at, first_at) = (bounce + PAGE, bounce + PAGE + layout::up(planned));
    let tail_at = first_at + layout::up(first.len() as u64);
    let told_at = tail_at + tail_len;

    // The first plan: the host's pages are taken whole, then the copy is mapped into them.
    let private = libc::MAP_PRIVATE;
    let anonymous = libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_NORESERVE;
    let mut ops = Vec::new();
    // The host's own function for the time goes to the end of its pages, with what it reads. The
    // kernel's process looked at its own, which are no other than these.
    let mut clock = HostClock::find().map_or_else(Vec::new, |clock| clock.maps);
    let clock_end = clock.last().map_or(0, |vdso| vdso.end);
    let clock_start = clock.first().map_or(0, |data| data.start);
    // Where the host had put them among the pages it now takes, they go out of the way first.
    if clock_start < host_end && clock_end > host_at {
        let aside = told_at + layout::up(told);
        for pages in &mut clock {
            let to = aside + (pages.start - clock_start);
            ops.push(moved(pages, to));
            *pages = to..to + (pages.end - pages.start);
        }
    }
    ops.extend([
        taken(host_at, layout.heap),
        call(libc::SYS_munmap, [host_at + layout.heap, HEAP, 0, 0, 0, 0]),
        taken(host_at + layout.clock, CLOCK),
    ]);
    let clock_end = clock.last().map_or(0, |vdso| vdso.end);
    for pages in &clock {
        ops.push(moved(pages, host_end - (clock_end - pages.start)));
    }
    for load in &elf.loads {
        let from = host_at + load.vaddr / PAGE * PAGE;
        let file_end = host_at + load.vaddr + load.filesz;
        let memory_end = layout::up(host_at + load.vaddr + load.memsz);
        let zeros = load.memsz > load.filesz;
        let mut anonymous_from = from;
        if load.filesz > 0 {
            let len = layout::up(file_end) - from;
            let writable = if zeros { libc::PROT_WRITE } else { 0 };
            ops.push(map(
                from,
                len,
                load.prot | writable,
                private,
                PROGRAM,
                load.offset / PAGE * PAGE,
            ));
            if zeros && layout::up(file_end) > file_end {
                ops.push(Op {
                    kind: ZERO,
                    number: 0,
                    arguments: [file_end, layout::up(file_end) - file_end, 0, 0, 0, 0],
                });
            }
            if zeros && load.prot & libc::PROT_WRITE == 0 {
                ops.push(call(
                    libc::SYS_mprotect,
                    [from, len, load.prot as u64, 0, 0, 0],
                ));
            }
            anonymous_from = layout::up(file_end);
        }
        if memory_end > anonymous_from {
            ops.push(map(
                anonymous_from,
                memory_end - anonymous_from,
                load.prot,
                anonymous,
                -1,
                0,
            ));
        }
    }
    let rw = libc::PROT_READ | libc::PROT_WRITE;
    ops.push(map(stack_at, STACK, rw, anonymous, -1, 0));
    ops.push(Op {
        kind: COPY,
        number: 0,
        arguments: [rsp, first_at, first.len() as u64, 0, 0, 0],
    });
    ops.push(Op {
        kind: COPY,
        number: 0,
        arguments: [stack_at, tail_at, tail.len() as u64, 0, 0, 0],
    });
    if ops.len() > MOST_OPS {
        return Err("the program has more segments than its move has room for".into());
    }
    let plan = Plan {
        ops: plan_at + std::mem::size_of::<Plan>() as u64,
        count: ops.len() as u64,
        rsp,
        // The copy's own instructions, at the same place in it as in this program.
        jump: host_at + (hop - base),
        next: stack_at,
        messages: told_at,
        report,
    };
    let lines = messages(&ops, told_at, (host_at, host_end));
    if lines.len() as u64 > told {
        return Err("the move's steps take more words to report than it has room for".into());
    }

    // SAFETY: new private memory at addresses this process does not use.
    let made = unsafe {
        libc::mmap(
            bounce as *mut libc::c_void,
            bounce_len as usize,
            rw,
            libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_FIXED_NOREPLACE,
            -1,
            0,
        )
    };
    if made == libc::MAP_FAILED {
        return Err(Error::last_os_error().into());
    }
    let mut planned_bytes = bytes_of(&[plan]).to_vec();
    planned_bytes.extend_from_slice(bytes_of(&ops));
    // SAFETY: the bounce's bytes are this function's, as long as each part says; the code is
    // the instructions between the two symbols.
    unsafe {
        std::ptr::copy_nonoverlapping(hop as *const u8, bounce as *mut u8, code_len as usize);
        hop::code_written(bounce, code_len);
        std::ptr::copy_nonoverlapping(
            planned_bytes.as_ptr(),
            plan_at as *mut u8,
            planned_bytes.len(),
        );
        std::ptr::copy_nonoverlapping(first.as_ptr(), first_at as *mut u8, first.len());
        std::ptr::copy_nonoverlapping(tail.as_ptr(), tail_at as *mut u8, tail.len());
        std::ptr::copy_nonoverlapping(lines.as_ptr(), told_at as *mut u8, lines.len());
        if libc::mprotect(
            bounce as *mut libc::c_void,
            PAGE as usize,
            libc::PROT_READ | libc::PROT_EXEC,
        ) != 0
        {
            return Err(Error::last_os_error().into());
        }
        let hop: extern "C" fn(*const Plan) -> ! = std::mem::transmute(bounce as usize);
        hop(plan_at as *const Plan)
    }
}

/// Has the process have the descriptor `from` as `to` as well.
fn put(from: RawFd, to: RawFd) -> Result<()> {
    // SAFETY: plain values.
    if unsafe { libc::dup3(from, to, libc::O_CLOEXEC) } < 0 {
        return Err(Error::last_os_error());
    }
    Ok(())
}

/// Closes the descriptors from `first` on that are below `end`, or all of them with `None`.
fn close(first: RawFd, end: Option<RawFd>) -> Result<()> {
    let last = end.map_or(u32::MAX, |end| end as u32 - 1);
    // SAFETY: plain values; the callers name descriptors that nothing uses any more.
    if unsafe { libc::syscall(libc::SYS_close_range, first as u32, last, 0u32) } != 0 {
        return Err(Error::last_os_error());
    }
    Ok(())
}

/// Leaves the process none but its own descriptors, with nothing of what it was started with where the
/// guest's go, from `guests_from` on.
fn keep_descriptors(guests_from: u64) -> Result<()> {
    // Its error output is the process's own, and what a library says goes there too.
    put(REPORT, 0)?;
    put(REPORT, 1)?;
    close(HANDED_END, None)?;
    // The table grows here, while the process has one thread: with more, the host's kernel waits until
    // none of them looks at the old one.
    let guests_from = guests_from as RawFd;
    put(REPORT, guests_from)?;
    close(guests_from, None)
}

/// Registers the process with the commands of membarrier() in `barriers`: bit n is command
/// 1 << n. While the process has this one thread, the host's kernel has nothing to wait for.
fn register_barriers(barriers: u64) -> Result<()> {
    for command in (0..u32::BITS).map(|bit| 1u32 << bit) {
        if barriers & u64::from(command) == 0 {
            continue;
        }
        // SAFETY: plain values.
        if unsafe { libc::syscall(libc::SYS_membarrier, command, 0u32, 0u32) } != 0 {
            return Err(Error::last_os_error());
        }
    }
    Ok(())
}

/// The word that the thread waits on which changes the process's memory map ([`errands::turn_at`]).
static MAPPER_WAITS_AT: AtomicU64 = AtomicU64::new(0);
/// The same of the one that has the descriptors.
static LEADER_WAITS_AT: AtomicU64 = AtomicU64::new(0);

/// The second step: the placed copy starts what the kernel's process has the process do, and is a part
/// of it from then on.
fn run(start: Start) -> std::result::Result<Infallible, Failure> {
    // SAFETY: plain values, before any thread is made.
    unsafe { mallopt(M_ARENA_MAX, 1) };
    let host_at = start.own_at;
    if std::ptr::addr_of!(__ehdr_start) as u64 != host_at {
        return Err("the program did not start where it placed itself".into());
    }
    register_barriers(start.barriers)?;
    keep_descriptors(trap::allow_descriptors()?)?;
    std::panic::set_hook(Box::new(|panic| report(&panic.to_string())));
    crate::crash::host::rings(BELL);
    crate::crash::follow_kernel();
    crate::crash::end_with_panics();

    // SAFETY: the program's headers are in its first page, where it placed itself.
    let headers = unsafe { std::slice::from_raw_parts(host_at as *const u8, PAGE as usize) };
    let image =
        layout::image_len(headers).ok_or("the program's headers are not in its first page")?;
    let layout = Layout::new(image, Room::len_for(start.pool_len));
    let table_at = host_at + layout.descriptors;
    // SAFETY: the table's place is the process's own, among the host's pages.
    let table = unsafe {
        libc::mmap(
            table_at as *mut libc::c_void,
            DESCRIPTORS_LEN,
            libc::PROT_READ,
            libc::MAP_SHARED | libc::MAP_FIXED,
            DESCRIPTORS,
            0,
        )
    };
    if table == libc::MAP_FAILED {
        return Err(Error::last_os_error().into());
    }
    let leader_at = host_at + layout.errands;
    let mapper_at = leader_at + PAGES_LEN as u64;
    for (pages, at) in [(LEADER[0], leader_at), (MAPPER[0], mapper_at)] {
        // SAFETY: the kernel's process gave the descriptor, which stays open until the rest is closed
        // below; the pages' place is the process's own, among the host's pages.
        unsafe {
            let pages = ManuallyDrop::new(OwnedFd::from_raw_fd(pages));
            errands::map(&pages, at, enter_thread)?;
        }
    }

    MAPPER_WAITS_AT.store(errands::turn_at(mapper_at), Ordering::Relaxed);
    LEADER_WAITS_AT.store(errands::turn_at(leader_at), Ordering::Relaxed);
    // The first of the numbers that go is the lowest free one from now on: what comes to the thread that
    // maps has it ([`hands`]).
    close(PROGRAM, Some(MAPPER[1]))?;
    let [rights_from_outside, moves_from_outside] = {
        // SAFETY: the kernel's process gave it, and it is closed once the mapper has its own.
        let socket = unsafe { OwnedFd::from_raw_fd(MAPPER[2]) };
        let socket = ManuallyDrop::new(socket);
        let room = Room::new(host_at + layout.room, start.pool_len);
        hands::give_memory(&socket)?;
        hands::offer(&socket, room.away())?
    };
    trap::prepare(Setup {
        list: List::first(),
        // Not the host's function for the time, which the guest's code runs.
        host: host_at..host_at + layout.clock,
        descriptors: table_at as *const u8,
        rights_from_outside,
        moves_from_outside,
        bell: crate::crash::host::bell(),
    })?;
    // Without it the host takes no filter from a guest thread.
    // SAFETY: plain values.
    if unsafe { libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) } != 0 {
        return Err(Error::last_os_error().into());
    }
    errands::hold_signals();
    // SAFETY: every signal is held off, and the pages stay mapped and the thread's descriptor open for
    // the process's life.
    unsafe { errands::begin(mapper_at, MAPPER[1])? };
    // That thread has its table. What it needs to map the kernel's memory is in no other: no guest
    // thread is there yet, and each has the table of this thread.
    close(KEPT_END, None)?;
    // The C library had the host write in its memory when this thread ends. That may be long before the
    // process's memory goes, and nobody waits for it.
    // SAFETY: plain values; the length is that of the list's head, which the host checks.
    unsafe {
        libc::syscall(libc::SYS_set_tid_address, 0);
        libc::syscall(libc::SYS_set_robust_list, 0, 3 * size_of::<usize>());
    }
    crate::priority::makes_usual_threads()?;
    // SAFETY: as above, and it comes back only when this thread took no filter.
    let refused = unsafe { errands::become_one(leader_at, LEADER[1]) };
    Err(refused.into())
}

/// Where a guest thread begins, under its filters, on a stack that ends at `stack`: the end of its run
/// of the host's pages, which the kernel's process had mapped.
///
/// # Safety
///
/// Only an order of the kernel's process makes such a thread ([`hands::Leader::start`]).
unsafe extern "C" fn enter_thread(stack: u64) -> ! {
    let at = stack - THREAD_PAGES * PAGE;
    // SAFETY: the run is mapped and the thread's own until it has ended, the bell stays open, and the
    // pages of the mapper and the leader stay where they are.
    unsafe {
        let channel = Channel::mapped(at + THREAD_CHANNEL, Channel::SPIN);
        channel.rings(BELL as usize);
        channel.wakes(MAPPER_WAITS_AT.load(Ordering::Relaxed));
        channel.wakes_for_descriptors(LEADER_WAITS_AT.load(Ordering::Relaxed));
        trap::live(channel, at + THREAD_SIGNAL_STACK)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::fd::AsRawFd;

    /// Runs a plan in a process of its own: the status it ends with, and what it reported.
    fn ends_with(ops: &[Op]) -> (i32, String) {
        let mut ends = [0; 2];
        // SAFETY: room for both ends, which this function owns from then on.
        let (mut said, report) = unsafe {
            assert_eq!(libc::pipe2(ends.as_mut_ptr(), libc::O_CLOEXEC), 0);
            (File::from_raw_fd(ends[0]), File::from_raw_fd(ends[1]))
        };
        // The lines say where they are themselves, and are as long wherever they are.
        let mut lines = messages(ops, 0, (0, 0));
        let at = lines.as_ptr() as u64;
        lines.copy_from_slice(&messages(ops, at, (0, 0)));
        let mut stack = vec![0u64; 512];
        let plan = Plan {
            ops: bytes_of(ops).as_ptr() as u64,
            count: ops.len() as u64,
            rsp: (&raw mut stack[508]) as u64 & !15,
            jump: ended as *const () as u64,
            next: 7,
            messages: at,
            report: report.as_raw_fd() as u64,
        };
        // SAFETY: the child only runs the plan, which ends it.
        unsafe {
            let child = libc::fork();
            if child == 0 {
                let hop: extern "C" fn(*const Plan) -> ! =
                    std::mem::transmute(dsx_hop as *const ());
                hop(&plan);
            }
            let mut status = 0;
            assert_eq!(libc::waitpid(child, &mut status, 0), child);
            assert!(libc::WIFEXITED(status), "the plan ended by {status:#x}");
            drop(report);
            let mut line = String::new();
            std::io::Read::read_to_string(&mut said, &mut line).unwrap();
            (libc::WEXITSTATUS(status), line)
        }
    }

    extern "C" fn ended(first: u64) -> ! {
        // SAFETY: ends the child at once.
        unsafe { libc::_exit(first as i32) }
    }

    #[test]
    fn fr49_the_steps_of_the_move_run_in_order_and_a_refused_one_ends_the_process() {
        let from = *b"moved";
        // Memory both processes see, for what the child's steps wrote.
        // SAFETY: new shared memory of this test's.
        let shared = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                4096,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED | libc::MAP_ANONYMOUS,
                -1,
                0,
            )
        };
        assert_ne!(shared, libc::MAP_FAILED);
        let at = shared as u64;
        let step = |kind, arguments| Op {
            kind,
            number: 0,
            arguments,
        };
        let copy = step(COPY, [at, from.as_ptr() as u64, 5, 0, 0, 0]);
        let zero = step(ZERO, [at + 1, 2, 0, 0, 0, 0]);
        let fine = call(libc::SYS_getpid, [0; 6]);
        let goes_on = ends_with(&[copy, fine, zero]);
        assert_eq!(goes_on, (7, String::new()), "goes on with its value");
        // SAFETY: the memory was made above.
        let wrote = unsafe { std::slice::from_raw_parts(at as *const u8, 5) };
        assert_eq!(wrote, b"m\0\0ed");
        let refused = call(libc::SYS_close, [u64::from(u32::MAX), 0, 0, 0, 0, 0]);
        let (status, said) = ends_with(&[fine, refused, copy]);
        assert_eq!(status, 125);
        let what = format!("step 1, system call {}, failed", libc::SYS_close);
        assert!(said.contains(&what), "{said}");
        assert!(said.ends_with("with error 0x009\n"), "EBADF: {said}");
    }

    #[test]
    fn fr49_the_placed_program_finds_its_arguments_and_its_environment() {
        const TOP_AT: u64 = 0x10_0000;
        let (bytes, rsp) = first_stack(TOP_AT, &[b"host", b"line"], &[b"A=1"], &[(6, 4096)]);
        let word =
            |index: usize| u64::from_le_bytes(bytes[index * 8..index * 8 + 8].try_into().unwrap());
        let string = |index: usize| {
            let from = (word(index) - rsp) as usize;
            let len = bytes[from..].iter().position(|&byte| byte == 0).unwrap();
            &bytes[from..from + len]
        };
        assert_eq!(rsp + bytes.len() as u64, TOP_AT);
        assert_eq!(rsp % 16, 0);
        assert_eq!(word(0), 2);
        assert_eq!(
            (string(1), string(2), word(3)),
            (&b"host"[..], &b"line"[..], 0)
        );
        assert_eq!((string(4), word(5)), (&b"A=1"[..], 0));
        assert_eq!((word(6), word(7)), (6, 4096));
    }
}
