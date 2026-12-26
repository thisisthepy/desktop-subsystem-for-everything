//! The kernel's own code in a guest process's compartment, with this test in the kernel's place: the
//! process asks for the pieces of the kernel's memory that the code reaches for, and hands the
//! code's registers over when it needs what only the kernel's process has.
//!
//! Needs a computer whose hypervisor can be used; without one there is nothing to check here and
//! each test says so and passes.
#![cfg(all(windows, target_arch = "x86_64"))]

mod spins;

use dsx_kernel::spaces::{
    Entrance, KernelMaps, KernelPlace, Left, Registers, Spaces, FLAGS, IP, REGISTERS,
};
use dsx_memory::pool::Block;
use dsx_memory::{Access, Change, Changes, Pool, PAGE, VIEW};
use dsx_process::ahead::Mode;
use dsx_process::guests::Guests;
use dsx_process::kernel::{Asked, Guest, Waiting};
use dsx_syscall::channel::{no_way, LEFT_WORDS};
use dsx_syscall::door::{OUTSIDE, REGISTERS_LEN};
use dsx_syscall::x86_64::{ENTRY_PAGE, FRAME_RFLAGS, FRAME_RIP, RING0_BASE, TOP_TABLE};
use dsx_syscall::{Compartment, Frame, Reply, Request};
use spins::Spins;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::Path;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{mpsc, Arc};
use std::time::Duration;
use windows_sys::Win32::Foundation::{WAIT_OBJECT_0, WAIT_TIMEOUT};
use windows_sys::Win32::System::Threading::{CreateEventW, WaitForSingleObject};

const HOST: &str = env!("CARGO_BIN_EXE_dsx-process-host");
const CODE_AT: u64 = 0x40_0000;

/// What the kernel's process alone has.
static OUTSIDE_ONLY: u64 = 7;

/// The kernel was never said to have a place in the processes, so none has a way into it.
#[test]
fn x_fr33_a_thread_without_a_way_into_the_kernel_ends_its_process() {
    if !Compartment::available() {
        eprintln!("skipped: this computer's hypervisor is off");
        return;
    }
    let pool = Arc::new(Pool::create(2 * VIEW).unwrap());
    pool.commit(0, 2 * VIEW).unwrap();
    pool.write(2 * PAGE, &[0x0F, 0x05]).unwrap();
    let base = pool.address(0) as u64;
    let guests = Guests::new(HOST.into());
    assert!(guests.runs_kernel());
    guests.begin(&pool);
    let space = guests.open(0, 2).unwrap();
    guests.map(space, CODE_AT, 1, 2 * PAGE, Access::READ_EXECUTE);
    let thread = guests.thread_open(space).unwrap();
    let entrance = Entrance {
        stack: base + VIEW + 0x2008,
        door: base + VIEW + 0x3000,
        enter: base + VIEW,
    };
    assert!(!guests.enters(thread, entrance));
    let mut registers: Registers = [0; REGISTERS];
    (registers[IP], registers[FLAGS]) = (CODE_AT, 0x202);
    let left = guests.run(1, thread, &mut registers, true, &AtomicU64::new(0));
    assert_eq!(
        left,
        Left::Gone,
        "its calls go on without the kernel's code"
    );
}

/// Gives the process the piece of the kernel's memory it asked for.
fn give(guest: &Guest, pool: &Pool, at: u64) {
    let (handle, made) = pool.piece(at).expect("the piece is there");
    let handle = guest.give_piece(at, handle, made).unwrap();
    assert!(guest.changes.push(Change::Give {
        at,
        handle,
        stays: true
    }));
}

#[test]
fn x_fr1_a_call_is_answered_in_the_compartment_and_one_that_needs_the_host_is_handed_over() {
    if !Compartment::available() {
        eprintln!("skipped: this computer's hypervisor is off");
        return;
    }
    // mov eax, 39; syscall; mov edi, eax; mov eax, 186; syscall; ud2
    const PROGRAM: [u8; 18] = [
        0xB8, 0x27, 0, 0, 0, 0x0F, 0x05, 0x89, 0xC7, 0xB8, 0xBA, 0, 0, 0, 0x0F, 0x05, 0x0F, 0x0B,
    ];
    // mov rax, [rdi + 120] (the call's number); cmp eax, 39; jne other;
    // mov qword [rdi + 80], 1234 (its result); ret; other: mov rcx, imm64
    let mut kernel_code = vec![
        0x48, 0x8B, 0x47, 0x78, 0x83, 0xF8, 0x27, 0x75, 0x09, 0x48, 0xC7, 0x47, 0x50, 0xD2, 0x04,
        0, 0, 0xC3, 0x48, 0xB9,
    ];
    let host_word = &raw const OUTSIDE_ONLY as u64;
    kernel_code.extend(host_word.to_le_bytes());
    // mov rax, [rcx]; ret
    let reads_at = kernel_code.len() as u64;
    kernel_code.extend([0x48, 0x8B, 0x01, 0xC3]);

    // The first piece is the process's own business, the second the kernel's code, the fourth its data.
    let (text, code, data) = (2 * PAGE, VIEW, 3 * VIEW);
    let pool = Arc::new(Pool::create(4 * VIEW).unwrap());
    for at in [0, code, data] {
        pool.commit(at, VIEW).unwrap();
    }
    pool.write(text, &PROGRAM).unwrap();
    pool.write(code, &kernel_code).unwrap();
    let base = pool.address(0) as u64;
    let kernel = [base, pool.len(), code, code + PAGE, 0, 0, 0, 0, 0];
    let guest = Guest::start(Path::new(HOST), &pool, 0, 2, kernel, &Asked::default()).unwrap();
    let channel = guest.channel.clone();
    assert!(matches!(channel.next(), Some(Request::Start { .. })));
    assert!(guest.changes.push(Change::Map {
        guest: CODE_AT,
        pages: 1,
        at: text,
        access: Access::READ_EXECUTE,
    }));

    let (stack, door) = (data + 0x2008, data + 0x3000);
    // The kernel's code says that it leaves for the time, which the process hears of once.
    let clock = door + 8 + (LEFT_WORDS as u64 + 1) * 8;
    pool.write(clock, &1u64.to_le_bytes()).unwrap();
    channel.reply(Reply::Enter {
        stack: base + stack,
        door: base + door,
        enter: base + code,
    });
    match channel.next() {
        // The host's number of the thread.
        Some(Request::Done(1..no_way::NOT_TOLD)) => {}
        Some(Request::Done(no_way::NO_ROOM)) => {
            eprintln!("skipped: this processor has too few addresses");
            channel.reply(Reply::Exit(0));
            return;
        }
        other => panic!("{other:?}"),
    }
    let mut frame: Frame = [0; dsx_syscall::channel::FRAME];
    (frame[FRAME_RIP], frame[FRAME_RFLAGS]) = (CODE_AT, 2);
    channel.reply(Reply::SetFrame(frame));
    // Its stack first, and then the code.
    for from in [data, code] {
        assert_eq!(channel.next(), Some(Request::Piece { from }));
        give(&guest, &pool, from);
        channel.reply(Reply::Resume);
    }

    // The first call was answered there, and the second reached for the host's word.
    assert_eq!(channel.next(), Some(Request::Outside));
    let word = |at: u64| {
        let mut bytes = [0; 8];
        pool.read(at, &mut bytes).unwrap();
        u64::from_le_bytes(bytes)
    };
    assert_eq!(word(door) as u32, OUTSIDE);
    let words: [u64; LEFT_WORDS] = std::array::from_fn(|index| word(door + 8 + index as u64 * 8));
    let registers = stack - REGISTERS_LEN;
    assert_eq!(words[1], host_word);
    assert_eq!(word(clock), 0);
    // Below the program's registers is only the address the code returns to.
    assert_eq!(
        (words[7], words[4]),
        (base + registers, base + registers - 8)
    );
    assert_eq!((words[16], words[18]), (base + code + reads_at, host_word));
    // rdi has the first call's result.
    assert_eq!(word(registers + 14 * 8), 1234);
    channel.reply(Reply::Exit(3));
    assert_eq!(guest.wait().unwrap().code(), Some(3));
}

#[test]
fn x_nfr7_the_kernels_code_leaves_when_it_reaches_for_memory_that_is_not_there() {
    if !Compartment::available() {
        eprintln!("skipped: this computer's hypervisor is off");
        return;
    }
    let pool = Arc::new(Pool::create(4 * VIEW).unwrap());
    pool.commit(0, VIEW).unwrap();
    pool.commit(3 * VIEW, VIEW).unwrap();
    pool.write(2 * PAGE, &[0x0F, 0x05]).unwrap();
    let base = pool.address(0) as u64;
    let kernel = [base, pool.len(), VIEW, VIEW + PAGE, 0, 0, 0, 0, 0];
    let guest = Guest::start(Path::new(HOST), &pool, 0, 2, kernel, &Asked::default()).unwrap();
    let channel = guest.channel.clone();
    assert!(matches!(channel.next(), Some(Request::Start { .. })));
    assert!(guest.changes.push(Change::Map {
        guest: CODE_AT,
        pages: 1,
        at: 2 * PAGE,
        access: Access::READ_EXECUTE,
    }));
    channel.reply(Reply::Enter {
        stack: base + 3 * VIEW + 0x2008,
        door: base + 3 * VIEW + 0x3000,
        enter: base + VIEW,
    });
    if !matches!(channel.next(), Some(Request::Done(1..))) {
        eprintln!("skipped: this processor has too few addresses");
        channel.reply(Reply::Exit(0));
        return;
    }
    let mut frame: Frame = [0; dsx_syscall::channel::FRAME];
    (frame[FRAME_RIP], frame[FRAME_RFLAGS]) = (CODE_AT, 2);
    channel.reply(Reply::SetFrame(frame));
    assert_eq!(channel.next(), Some(Request::Piece { from: 3 * VIEW }));
    give(&guest, &pool, 3 * VIEW);
    channel.reply(Reply::Resume);
    assert_eq!(channel.next(), Some(Request::Piece { from: VIEW }));
    channel.reply(Reply::GoOutside);
    assert_eq!(channel.next(), Some(Request::Outside));
    let mut at = [0; 8];
    pool.read(3 * VIEW + 0x3000 + 8 + 16 * 8, &mut at).unwrap();
    assert_eq!(u64::from_le_bytes(at), base + VIEW);
    channel.reply(Reply::Exit(3));
    assert_eq!(guest.wait().unwrap().code(), Some(3));
}

/// Each kind of memory that the kernel has: its image, its pool, and what is in the window behind it,
/// where the records of its pages are, and a page it mapped behind them, by the tables that it wrote.
/// The code reads a word of each, and leaves by itself at a page that is only shown in the window,
/// which is no piece of its own.
#[test]
fn x_fr33_the_kernels_code_finds_all_that_the_kernel_has_and_leaves_at_once_for_the_rest() {
    finds_all_that_the_kernel_has(false);
}

/// The same, where the kernel's code and constants are one piece.
#[test]
fn x_fr33_the_kernels_code_finds_all_where_its_code_and_constants_come_at_once() {
    finds_all_that_the_kernel_has(true);
}

fn finds_all_that_the_kernel_has(block: bool) {
    if !Compartment::available() {
        eprintln!("skipped: this computer's hypervisor is off");
        return;
    }
    const RESULTS_AT: u64 = 0x60_0000;
    // The first piece has the queue, the program and its results. Then come the kernel's code, its
    // read-only data, its stack and a piece of its pool.
    let (text, results) = (2 * PAGE, 3 * PAGE);
    let (code, constants, data, page) = (VIEW, 2 * VIEW, 3 * VIEW, 5 * VIEW);
    let (len, room) = (6 * VIEW, 2 * VIEW);
    let window_at = len + room;
    let (pool, window) = Pool::for_kernel_with_window(len, room, 32 * VIEW, 0, 1 << 20).unwrap();
    let pool = Arc::new(pool);
    if block {
        (pool.commit_block(&Block::of_memory(code..code + 2 * VIEW), None)).unwrap();
    }
    pool.commit(0, len).unwrap();
    // The window's own memory is one range, with a piece at each end of it here. The page that is only
    // shown is before it.
    let (shown, first, last) = (9 * VIEW, 10 * VIEW, 30 * VIEW);
    window.own(first, last + VIEW - first).unwrap();
    for at in [first, last] {
        window.commit(at, VIEW).unwrap();
    }
    (window.show(shown, &pool, page, PAGE, Access::READ_WRITE)).unwrap();

    // The call's number is the address to read, and its result what is there.
    // mov rax, [rdi + 120]; mov rax, [rax]; mov [rdi + 80], rax; ret
    let kernel_code = [
        0x48, 0x8B, 0x47, 0x78, 0x48, 0x8B, 0x00, 0x48, 0x89, 0x47, 0x50, 0xC3,
    ];
    pool.write(code, &kernel_code).unwrap();
    let base = pool.address(0) as u64;
    // The kernel's own mappings: the third GiB from here on, of which the last page of 2 MiB is one.
    let gib = 1 << 30;
    let maps = KernelMaps {
        start: (base + pool.inside_len()).next_multiple_of(gib) + 2 * gib,
        count: 1,
        tables: data + 0x5000,
    };
    let (last_table, mapped) = (data + 0x6000, page + 2 * PAGE);
    let mapped_at = maps.start + 5 * (2 << 20) + 511 * PAGE;
    // Where the code reads, and where that is in the kernel's memory.
    let places = [
        constants + 8,
        data + 0x40,
        page + 0x100,
        window_at + first + 0x18,
        window_at + last + 0x7008,
    ]
    .map(|at| (at, at))
    .into_iter()
    .chain([(mapped_at + 0x20 - base, mapped + 0x20)])
    .collect::<Vec<_>>();
    let mut program = Vec::new();
    let shown_at = window_at + shown;
    let all = (places.iter().copied()).chain([(shown_at, shown_at)]);
    for (index, (at, is_at)) in all.enumerate() {
        // SAFETY: the page is committed, and nothing else uses it yet.
        unsafe {
            let word = pool.address(is_at).cast::<u64>();
            word.write_volatile(0xA000 + index as u64);
        }
        // mov rax, imm64; syscall; mov [RESULTS_AT + index * 8], rax
        program.extend([0x48, 0xB8]);
        program.extend((base + at).to_le_bytes());
        program.extend([0x0F, 0x05, 0x48, 0x89, 0x04, 0x25]);
        program.extend((RESULTS_AT as u32 + index as u32 * 8).to_le_bytes());
    }
    pool.write(text, &program).unwrap();

    let guests = Guests::new(HOST.into());
    guests.begin(&pool);
    assert!(guests.kernel_inside(&KernelPlace {
        base,
        len: pool.inside_len(),
        code: code..code + PAGE,
        constants: constants..constants + VIEW,
    }));
    if let Some(at) = guests.kernel_maps(&maps) {
        // Present, written, accessed and dirty; the page is not run.
        let table = (at + last_table) | 0x23;
        let entry = (at + mapped) | 0x63 | 1 << 63;
        for (to, word) in [(maps.tables + 5 * 8, table), (last_table + 511 * 8, entry)] {
            pool.write(to, &word.to_le_bytes()).unwrap();
        }
    }
    let space = guests.open(0, 2).unwrap();
    guests.map(space, CODE_AT, 1, text, Access::READ_EXECUTE);
    guests.map(space, RESULTS_AT, 1, results, Access::READ_WRITE);
    let thread = guests.thread_open(space).unwrap();
    let door = data + 0x3000;
    if !guests.enters(
        thread,
        Entrance {
            stack: base + data + 0x2008,
            door: base + door,
            enter: base + code,
        },
    ) {
        eprintln!("skipped: this processor has too few addresses");
        guests.close(space, false);
        return;
    }

    let why = std::thread::scope(|scope| {
        let (left, why) = mpsc::channel();
        let guests = &guests;
        scope.spawn(move || {
            let mut registers: Registers = [0; REGISTERS];
            (registers[IP], registers[FLAGS]) = (CODE_AT, 0x202);
            let nothing = AtomicU64::new(0);
            left.send(guests.run(1, thread, &mut registers, true, &nothing))
        });
        let why = why.recv_timeout(Duration::from_secs(5));
        // A thread that still runs is taken out, for the test to end.
        guests.interrupt(1);
        why
    });
    assert_eq!(why, Ok(Left::Inside), "nobody else took it out");
    let word = |at: u64| {
        let mut bytes = [0; 8];
        pool.read(at, &mut bytes).unwrap();
        u64::from_le_bytes(bytes)
    };
    let read: Vec<u64> = (0..=places.len() as u64)
        .map(|index| word(results + index * 8))
        .collect();
    assert_eq!(read, [0xA000, 0xA001, 0xA002, 0xA003, 0xA004, 0xA005, 0]);
    // It stands at the instruction that reads, with the address it reaches for.
    assert_eq!(word(door) as u32, OUTSIDE);
    assert_eq!(word(door + 8 + 16 * 8), base + code + 4);
    assert_eq!(word(door + 8), base + window_at + shown);
    assert_eq!(guests.pieces_not_found(), 0);
    guests.close(space, false);
}

/// The kernel's code ran in the compartment and its memory is there, and the program's own code gets to
/// none of it, whatever it does with an address of the kernel's: it is told of as any touch of memory
/// that a program does not have, and nothing is read, written or run. Neither is a page of another
/// process, nor what the host has in the compartment beside the two.
#[test]
fn x_fr33_a_programs_code_neither_reads_nor_writes_the_kernels_memory() {
    if !Compartment::available() {
        eprintln!("skipped: this computer's hypervisor is off");
        return;
    }
    const RESULTS_AT: u64 = 0x60_0000;
    const OTHERS_AT: u64 = 0x70_0000;
    const KEPT: u64 = 0x6B65_7074;
    /// Where the registers of `struct pt_regs` are that the program is given.
    const RAX: usize = 10;
    const RDI: usize = 14;
    // Where in its page the program calls, reads, writes and jumps.
    const CALLS: u64 = 0;
    const READS: u64 = 0x40;
    const WRITES: u64 = 0x60;
    const JUMPS: u64 = 0x70;

    let (text, results) = (2 * PAGE, 3 * PAGE);
    let (code, constants, data, page) = (VIEW, 2 * VIEW, 3 * VIEW, 5 * VIEW);
    let pool = Arc::new(Pool::create(6 * VIEW).unwrap());
    pool.commit(0, 6 * VIEW).unwrap();
    let base = pool.address(0) as u64;
    let word = |at: u64| {
        let mut bytes = [0; 8];
        pool.read(at, &mut bytes).unwrap();
        u64::from_le_bytes(bytes)
    };

    // A call has 1234 as its result. A touch that the kernel's code hears of is handed over.
    // test rsi, rsi; jnz touch; mov qword [rdi + 80], 1234; ret; touch: mov rcx, imm64; mov rax, [rcx]; ret
    let mut kernel_code = vec![
        0x48, 0x85, 0xF6, 0x75, 0x09, 0x48, 0xC7, 0x47, 0x50, 0xD2, 0x04, 0, 0, 0xC3, 0x48, 0xB9,
    ];
    kernel_code.extend((&raw const OUTSIDE_ONLY as u64).to_le_bytes());
    kernel_code.extend([0x48, 0x8B, 0x01, 0xC3]);
    pool.write(code, &kernel_code).unwrap();
    let result = (RESULTS_AT as u32).to_le_bytes();
    let read = (RESULTS_AT as u32 + 8).to_le_bytes();
    // syscall; mov [RESULTS_AT], rax; ud2
    let calls = [
        &[0x0F, 0x05, 0x48, 0x89, 0x04, 0x25],
        &result[..],
        &[0x0F, 0x0B],
    ]
    .concat();
    // mov rbx, [rdi]; mov [RESULTS_AT + 8], rbx; ud2
    let reads = [
        &[0x48, 0x8B, 0x1F, 0x48, 0x89, 0x1C, 0x25],
        &read[..],
        &[0x0F, 0x0B],
    ]
    .concat();
    // mov [rdi], rax; ud2, and jmp rdi
    let writes = [0x48, 0x89, 0x07, 0x0F, 0x0B];
    let jumps = [0xFF, 0xE7];
    for (at, part) in [
        (CALLS, &calls[..]),
        (READS, &reads),
        (WRITES, &writes),
        (JUMPS, &jumps),
    ] {
        pool.write(text + at, part).unwrap();
    }

    let (stack, door) = (data + 0x2008, data + 0x3000);
    // The kernel's own, with a word at each place that is to stay.
    let kept = [code + 0x800, constants, data + 0x40, page].map(|at| (at, base + at));
    for (at, _) in kept {
        pool.write(at, &KEPT.to_le_bytes()).unwrap();
    }
    let places = (kept.iter().map(|&(_, address)| address)).chain([
        base + stack - REGISTERS_LEN,
        base + door,
        // Where another process has the page.
        OTHERS_AT,
        // What the host has there for ring 0: the way in, the page tables, the first thread's own
        // part, and the program's memory as the kernel's code sees it.
        RING0_BASE + ENTRY_PAGE,
        RING0_BASE + TOP_TABLE,
        RING0_BASE + (1 << 30),
        0xFFFF_8000_0000_0000 + CODE_AT,
    ]);

    let guests = Guests::new(HOST.into());
    guests.begin(&pool);
    assert!(guests.kernel_inside(&KernelPlace {
        base,
        len: pool.inside_len(),
        code: code..code + PAGE,
        constants: constants..constants + VIEW,
    }));
    let other = guests.open(4 * PAGE, 2).unwrap();
    guests.map(other, OTHERS_AT, 1, page, Access::READ_WRITE);
    let space = guests.open(0, 2).unwrap();
    guests.map(space, CODE_AT, 1, text, Access::READ_EXECUTE);
    guests.map(space, RESULTS_AT, 1, results, Access::READ_WRITE);
    let thread = guests.thread_open(space).unwrap();
    let entrance = Entrance {
        stack: base + stack,
        door: base + door,
        enter: base + code,
    };
    if !guests.enters(thread, entrance) {
        eprintln!("skipped: this processor has too few addresses");
        guests.close(space, false);
        guests.close(other, false);
        return;
    }

    std::thread::scope(|scope| {
        let (done, over) = mpsc::channel::<()>();
        let guests = &guests;
        // A thread that still runs is taken out, for the test to end.
        scope.spawn(move || {
            if over.recv_timeout(Duration::from_secs(20)) == Err(mpsc::RecvTimeoutError::Timeout) {
                guests.interrupt(1);
            }
        });
        // Runs the part of the program at `part`, for `address`, until the program leaves it.
        let run = |part: u64, address: u64| {
            let mut registers: Registers = [0; REGISTERS];
            (registers[IP], registers[FLAGS]) = (CODE_AT + part, 0x202);
            (registers[RAX], registers[RDI]) = (0x6F74_6865, address);
            guests.run(1, thread, &mut registers, true, &AtomicU64::new(0))
        };
        let called = || {
            pool.write(results, &[0; 16]).unwrap();
            assert_eq!(run(CALLS, 0), Left::Fault { vector: 6 });
            assert_eq!(word(results), 1234, "the kernel's code answers a call");
        };
        called();
        for address in places {
            for (part, wanted) in [
                (READS, Access::READ),
                (WRITES, Access::READ_WRITE),
                (JUMPS, Access::READ_EXECUTE),
            ] {
                let touched = match run(part, address) {
                    Left::Memory { address, access } => {
                        assert_eq!(
                            (access.write, access.execute),
                            (wanted.write, wanted.execute),
                            "{address:#x}"
                        );
                        address
                    }
                    // The kernel's code heard of it, and the address is its third argument.
                    Left::Inside => {
                        assert_eq!(word(door) as u32, OUTSIDE);
                        let touched = word(door + 8 + 2 * 8);
                        pool.write(door, &[0; 4]).unwrap();
                        touched
                    }
                    left => panic!("{address:#x}, {part:#x}: {left:?}"),
                };
                assert_eq!(touched, address, "{part:#x}");
                assert_eq!(word(results + 8), 0, "something was read at {address:#x}");
                for (at, _) in kept {
                    assert_eq!(word(at), KEPT, "{address:#x} was written to");
                }
            }
        }
        // The thread goes on as before.
        called();
        done.send(()).unwrap();
    });
    guests.close(space, false);
    guests.close(other, false);
}

/// A piece that the kernel says is given and is not there is asked for again, and not waited for.
#[test]
fn x_nfr7_the_kernels_code_asks_again_for_a_piece_that_did_not_come() {
    if !Compartment::available() {
        eprintln!("skipped: this computer's hypervisor is off");
        return;
    }
    let pool = Arc::new(Pool::create(4 * VIEW).unwrap());
    for at in [0, VIEW, 3 * VIEW] {
        pool.commit(at, VIEW).unwrap();
    }
    pool.write(2 * PAGE, &[0x0F, 0x05]).unwrap();
    let base = pool.address(0) as u64;
    let kernel = [base, pool.len(), VIEW, VIEW + PAGE, 0, 0, 0, 0, 0];
    let guest = Guest::start(Path::new(HOST), &pool, 0, 2, kernel, &Asked::default()).unwrap();
    let channel = guest.channel.clone();
    assert!(matches!(channel.next(), Some(Request::Start { .. })));
    assert!(guest.changes.push(Change::Map {
        guest: CODE_AT,
        pages: 1,
        at: 2 * PAGE,
        access: Access::READ_EXECUTE,
    }));
    channel.reply(Reply::Enter {
        stack: base + 3 * VIEW + 0x2008,
        door: base + 3 * VIEW + 0x3000,
        enter: base + VIEW,
    });
    if !matches!(channel.next(), Some(Request::Done(1..))) {
        eprintln!("skipped: this processor has too few addresses");
        channel.reply(Reply::Exit(0));
        return;
    }
    let mut frame: Frame = [0; dsx_syscall::channel::FRAME];
    (frame[FRAME_RIP], frame[FRAME_RFLAGS]) = (CODE_AT, 2);
    channel.reply(Reply::SetFrame(frame));
    assert_eq!(channel.next(), Some(Request::Piece { from: 3 * VIEW }));
    give(&guest, &pool, 3 * VIEW);
    channel.reply(Reply::Resume);
    for _ in 0..2 {
        assert_eq!(channel.next(), Some(Request::Piece { from: VIEW }));
        channel.reply(Reply::Resume);
    }
    assert_eq!(channel.next(), Some(Request::Piece { from: VIEW }));
    channel.reply(Reply::GoOutside);
    assert_eq!(channel.next(), Some(Request::Outside));
    channel.reply(Reply::Exit(3));
    assert_eq!(guest.wait().unwrap().code(), Some(3));
}

/// The process was given a piece of the kernel's memory for a page of the program's. The kernel's code
/// reaches for what else is there, and the kernel's process is not asked for what the process has.
#[test]
fn x_fr33_a_piece_that_the_process_has_is_found_without_the_kernels_process() {
    if !Compartment::available() {
        eprintln!("skipped: this computer's hypervisor is off");
        return;
    }
    // The program's page and the word are in one piece.
    let (text, there) = (2 * PAGE, 3 * PAGE);
    let (code, data) = (VIEW, 3 * VIEW);
    let pool = Arc::new(Pool::create(4 * VIEW).unwrap());
    for at in [0, code, data] {
        pool.commit(at, VIEW).unwrap();
    }
    let base = pool.address(0) as u64;
    // mov rax, there; syscall; mov rdi, rax; mov rax, a word of this process alone; syscall
    let mut program = vec![0x48, 0xB8];
    program.extend((base + there).to_le_bytes());
    program.extend([0x0F, 0x05, 0x48, 0x89, 0xC7, 0x48, 0xB8]);
    program.extend((&raw const OUTSIDE_ONLY as u64).to_le_bytes());
    program.extend([0x0F, 0x05]);
    pool.write(text, &program).unwrap();
    pool.write(there, &0xC0DE_u64.to_le_bytes()).unwrap();
    // The call's number is the address to read, and its result what is there.
    // mov rax, [rdi + 120]; mov rax, [rax]; mov [rdi + 80], rax; ret
    let kernel_code = [
        0x48, 0x8B, 0x47, 0x78, 0x48, 0x8B, 0x00, 0x48, 0x89, 0x47, 0x50, 0xC3,
    ];
    pool.write(code, &kernel_code).unwrap();
    let kernel = [base, pool.len(), code, code + PAGE, 0, 0, 0, 0, 0];
    let guest = Guest::start(Path::new(HOST), &pool, 0, 2, kernel, &Asked::default()).unwrap();
    let channel = guest.channel.clone();
    assert!(matches!(channel.next(), Some(Request::Start { .. })));
    assert!(guest.changes.push(Change::Map {
        guest: CODE_AT,
        pages: 1,
        at: text,
        access: Access::READ_EXECUTE,
    }));
    let stack = data + 0x2008;
    channel.reply(Reply::Enter {
        stack: base + stack,
        door: base + data + 0x3000,
        enter: base + code,
    });
    if !matches!(channel.next(), Some(Request::Done(1..))) {
        eprintln!("skipped: this processor has too few addresses");
        channel.reply(Reply::Exit(0));
        return;
    }
    let mut frame: Frame = [0; dsx_syscall::channel::FRAME];
    (frame[FRAME_RIP], frame[FRAME_RFLAGS]) = (CODE_AT, 2);
    channel.reply(Reply::SetFrame(frame));
    for from in [data, code] {
        assert_eq!(channel.next(), Some(Request::Piece { from }));
        give(&guest, &pool, from);
        channel.reply(Reply::Resume);
    }
    // Not a word about the first piece: the next is the host's word, which only this process has.
    assert_eq!(channel.next(), Some(Request::Outside));
    let mut read = [0; 8];
    pool.read(stack - REGISTERS_LEN + 14 * 8, &mut read)
        .unwrap();
    assert_eq!(u64::from_le_bytes(read), 0xC0DE);
    channel.reply(Reply::Exit(3));
    assert_eq!(guest.wait().unwrap().code(), Some(3));
}

/// Behind the kernel's memory its own process has pages of files. The kernel's code leaves for one of
/// them at once: the process does not ask for it first.
#[test]
fn x_fr33_the_kernels_code_leaves_for_a_page_of_a_file_without_asking_for_it() {
    if !Compartment::available() {
        eprintln!("skipped: this computer's hypervisor is off");
        return;
    }
    let (text, code, data) = (2 * PAGE, VIEW, 3 * VIEW);
    let pool = Arc::new(Pool::with_room(4 * VIEW, VIEW).unwrap());
    for at in [0, code, data] {
        pool.commit(at, VIEW).unwrap();
    }
    let base = pool.address(0) as u64;
    let there = base + pool.len() + 8;
    // mov rax, there; syscall
    let mut program = vec![0x48, 0xB8];
    program.extend(there.to_le_bytes());
    program.extend([0x0F, 0x05]);
    pool.write(text, &program).unwrap();
    // The call's number is the address to read.
    // mov rax, [rdi + 120]; mov rax, [rax]; ret
    pool.write(code, &[0x48, 0x8B, 0x47, 0x78, 0x48, 0x8B, 0x00, 0xC3])
        .unwrap();
    let kernel = [
        base,
        pool.len() + pool.room(),
        code,
        code + PAGE,
        0,
        0,
        0,
        0,
        0,
    ];
    let guest = Guest::start(Path::new(HOST), &pool, 0, 2, kernel, &Asked::default()).unwrap();
    let channel = guest.channel.clone();
    assert!(matches!(channel.next(), Some(Request::Start { .. })));
    assert!(guest.changes.push(Change::Map {
        guest: CODE_AT,
        pages: 1,
        at: text,
        access: Access::READ_EXECUTE,
    }));
    let door = data + 0x3000;
    channel.reply(Reply::Enter {
        stack: base + data + 0x2008,
        door: base + door,
        enter: base + code,
    });
    if !matches!(channel.next(), Some(Request::Done(1..))) {
        eprintln!("skipped: this processor has too few addresses");
        channel.reply(Reply::Exit(0));
        return;
    }
    let mut frame: Frame = [0; dsx_syscall::channel::FRAME];
    (frame[FRAME_RIP], frame[FRAME_RFLAGS]) = (CODE_AT, 2);
    channel.reply(Reply::SetFrame(frame));
    for from in [data, code] {
        assert_eq!(channel.next(), Some(Request::Piece { from }));
        give(&guest, &pool, from);
        channel.reply(Reply::Resume);
    }
    assert_eq!(channel.next(), Some(Request::Outside));
    let mut at = [0; 8];
    pool.read(door + 8 + 16 * 8, &mut at).unwrap();
    assert_eq!(u64::from_le_bytes(at), base + code + 4, "at the touch");
    channel.reply(Reply::Exit(3));
    assert_eq!(guest.wait().unwrap().code(), Some(3));
}

/// The kernel's code and its constants are one piece: the process asks for it once, and has all of it to
/// read and none of it to write.
#[test]
fn x_fr33_the_kernels_code_and_constants_come_with_one_request() {
    if !Compartment::available() {
        eprintln!("skipped: this computer's hypervisor is off");
        return;
    }
    let (text, code, data) = (2 * PAGE, VIEW, 4 * VIEW);
    let (constants, there) = (2 * VIEW..4 * VIEW, 3 * VIEW + 0x40);
    let pool = Arc::new(Pool::create(5 * VIEW).unwrap());
    (pool.commit_block(&Block::of_memory(code..code + 3 * VIEW), None)).unwrap();
    pool.commit(0, 5 * VIEW).unwrap();
    let base = pool.address(0) as u64;
    // mov rax, there; syscall
    let mut program = vec![0x48, 0xB8];
    program.extend((base + there).to_le_bytes());
    program.extend([0x0F, 0x05]);
    pool.write(text, &program).unwrap();
    pool.write(there, &0xC0DE_u64.to_le_bytes()).unwrap();
    // The call's number is the address to read, and its result what is there. Then the code writes there.
    // mov rax, [rdi + 120]; mov rcx, [rax]; mov [rdi + 80], rcx; mov [rax], rdi; ret
    let kernel_code = [
        0x48, 0x8B, 0x47, 0x78, 0x48, 0x8B, 0x08, 0x48, 0x89, 0x4F, 0x50, 0x48, 0x89, 0x38, 0xC3,
    ];
    pool.write(code, &kernel_code).unwrap();
    let kernel = [
        base,
        pool.len(),
        code,
        code + PAGE,
        constants.start,
        constants.end,
        0,
        0,
        0,
    ];
    let guest = Guest::start(Path::new(HOST), &pool, 0, 2, kernel, &Asked::default()).unwrap();
    let channel = guest.channel.clone();
    assert!(matches!(channel.next(), Some(Request::Start { .. })));
    assert!(guest.changes.push(Change::Map {
        guest: CODE_AT,
        pages: 1,
        at: text,
        access: Access::READ_EXECUTE,
    }));
    let stack = data + 0x2008;
    channel.reply(Reply::Enter {
        stack: base + stack,
        door: base + data + 0x3000,
        enter: base + code,
    });
    if !matches!(channel.next(), Some(Request::Done(1..))) {
        eprintln!("skipped: this processor has too few addresses");
        channel.reply(Reply::Exit(0));
        return;
    }
    let mut frame: Frame = [0; dsx_syscall::channel::FRAME];
    (frame[FRAME_RIP], frame[FRAME_RFLAGS]) = (CODE_AT, 2);
    channel.reply(Reply::SetFrame(frame));
    for from in [data, code] {
        assert_eq!(channel.next(), Some(Request::Piece { from }));
        give(&guest, &pool, from);
        channel.reply(Reply::Resume);
    }
    // The constants were there for the read. The write ends with the kernel's process, whatever it is
    // asked first, and what is there stays.
    while let Some(request) = channel.next() {
        match request {
            Request::Outside => break,
            Request::Piece { from } => {
                assert_eq!(from, code, "only the write is still asked for");
                channel.reply(Reply::GoOutside);
            }
            other => panic!("{other:?}"),
        }
    }
    let word = |at: u64| {
        let mut read = [0; 8];
        pool.read(at, &mut read).unwrap();
        u64::from_le_bytes(read)
    };
    assert_eq!(word(stack - REGISTERS_LEN + 10 * 8), 0xC0DE);
    assert_eq!(word(there), 0xC0DE);
    channel.reply(Reply::Exit(3));
    assert_eq!(guest.wait().unwrap().code(), Some(3));
}

/// The program writes to a page it does not have. The kernel's code hears of it in the compartment, the
/// change is queued, and the thread takes the page: the kernel's process is asked for nothing.
#[test]
fn x_fr33_a_page_that_was_queued_for_a_touch_comes_without_the_kernels_process() {
    if !Compartment::available() {
        eprintln!("skipped: this computer's hypervisor is off");
        return;
    }
    const TOUCHED_AT: u64 = 0x70_0000;
    let (page, times) = (3 * PAGE, 3 * VIEW + 0x4000);
    let pool = Arc::new(Pool::create(4 * VIEW).unwrap());
    for at in [0, VIEW, 3 * VIEW] {
        pool.commit(at, VIEW).unwrap();
    }
    let base = pool.address(0) as u64;
    // mov dword [TOUCHED_AT], 7; syscall
    let mut program = vec![0xC7, 0x04, 0x25];
    program.extend((TOUCHED_AT as u32).to_le_bytes());
    program.extend([7, 0, 0, 0, 0x0F, 0x05]);
    pool.write(2 * PAGE, &program).unwrap();
    // mov rax, times; test rsi, rsi; jz call; mov [rax + 8], rdx; inc qword [rax]; ret; call: ud2
    let mut kernel_code = vec![0x48, 0xB8];
    kernel_code.extend((base + times).to_le_bytes());
    kernel_code.extend([
        0x48, 0x85, 0xF6, 0x74, 0x08, 0x48, 0x89, 0x50, 0x08, 0x48, 0xFF, 0x00, 0xC3, 0x0F, 0x0B,
    ]);
    pool.write(VIEW, &kernel_code).unwrap();
    let kernel = [base, pool.len(), VIEW, VIEW + PAGE, 0, 0, 0, 0, 0];
    let guest = Guest::start(Path::new(HOST), &pool, 0, 2, kernel, &Asked::default()).unwrap();
    let channel = guest.channel.clone();
    assert!(matches!(channel.next(), Some(Request::Start { .. })));
    assert!(guest.changes.push(Change::Map {
        guest: CODE_AT,
        pages: 1,
        at: 2 * PAGE,
        access: Access::READ_EXECUTE,
    }));
    channel.reply(Reply::Enter {
        stack: base + 3 * VIEW + 0x2008,
        door: base + 3 * VIEW + 0x3000,
        enter: base + VIEW,
    });
    if !matches!(channel.next(), Some(Request::Done(1..))) {
        eprintln!("skipped: this processor has too few addresses");
        channel.reply(Reply::Exit(0));
        return;
    }
    let mut frame: Frame = [0; dsx_syscall::channel::FRAME];
    (frame[FRAME_RIP], frame[FRAME_RFLAGS]) = (CODE_AT, 2);
    channel.reply(Reply::SetFrame(frame));
    for from in [3 * VIEW, VIEW] {
        assert_eq!(channel.next(), Some(Request::Piece { from }));
        give(&guest, &pool, from);
        channel.reply(Reply::Resume);
    }
    let word = |at: u64| {
        let mut bytes = [0; 8];
        pool.read(at, &mut bytes).unwrap();
        u64::from_le_bytes(bytes)
    };
    // The kernel's code comes back with nothing queued at first, and is asked again.
    let began = std::time::Instant::now();
    while word(times) < 2 && began.elapsed() < Duration::from_secs(5) {
        std::hint::spin_loop();
    }
    assert!(word(times) >= 2);
    assert_eq!(word(times + 8), TOUCHED_AT);
    assert!(guest.changes.push(Change::Map {
        guest: TOUCHED_AT,
        pages: 1,
        at: page,
        access: Access::READ_WRITE,
    }));
    // The call behind the touch is the next that the kernel's process hears of.
    assert_eq!(channel.next(), Some(Request::Outside));
    assert_eq!(word(page), 7);
    channel.reply(Reply::Exit(3));
    assert_eq!(guest.wait().unwrap().code(), Some(3));
}

/// The kernel's code gives the program a page, and writes there before the process has put it anywhere. The
/// change is applied in the middle of that code, which goes on: the kernel's process is asked for nothing.
#[test]
fn x_fr33_the_kernels_code_writes_to_a_page_that_it_just_gave_the_program() {
    if !Compartment::available() {
        eprintln!("skipped: this computer's hypervisor is off");
        return;
    }
    const TOUCHED_AT: u64 = 0x70_0000;
    const WRITTEN_AT: u64 = 0x90_0000;
    const WINDOW: u64 = 0xFFFF_8000_0000_0000;
    let (touched, written, words) = (3 * PAGE, 4 * PAGE, 3 * VIEW + 0x4000);
    let pool = Arc::new(Pool::create(4 * VIEW).unwrap());
    for at in [0, VIEW, 3 * VIEW] {
        pool.commit(at, VIEW).unwrap();
    }
    let base = pool.address(0) as u64;
    // mov dword [TOUCHED_AT], 7; syscall
    let mut program = vec![0xC7, 0x04, 0x25];
    program.extend((TOUCHED_AT as u32).to_le_bytes());
    program.extend([7, 0, 0, 0, 0x0F, 0x05]);
    pool.write(2 * PAGE, &program).unwrap();
    // mov rax, words; test rsi, rsi; jz call; mov [rax], rsi; wait: pause; cmp qword [rax + 8], 0; je wait
    let mut kernel_code = vec![0x48, 0xB8];
    kernel_code.extend((base + words).to_le_bytes());
    kernel_code.extend([0x48, 0x85, 0xF6, 0x74, 0x20, 0x48, 0x89, 0x30]);
    kernel_code.extend([0xF3, 0x90, 0x48, 0x83, 0x78, 0x08, 0x00, 0x74, 0xF7]);
    // mov rax, WINDOW + WRITTEN_AT; stac; mov dword [rax], 9; clac; ret; call: ud2
    kernel_code.extend([0x48, 0xB8]);
    kernel_code.extend((WINDOW + WRITTEN_AT).to_le_bytes());
    kernel_code.extend([
        0x0F, 0x01, 0xCB, 0xC7, 0x00, 9, 0, 0, 0, 0x0F, 0x01, 0xCA, 0xC3,
    ]);
    let call = kernel_code.len();
    // How far the jump over all of it goes, from behind it.
    kernel_code[14] = (call - 15) as u8;
    kernel_code.extend([0x0F, 0x0B]);
    pool.write(VIEW, &kernel_code).unwrap();
    let kernel = [base, pool.len(), VIEW, VIEW + PAGE, 0, 0, 0, 0, 0];
    let guest = Guest::start(Path::new(HOST), &pool, 0, 2, kernel, &Asked::default()).unwrap();
    let channel = guest.channel.clone();
    assert!(matches!(channel.next(), Some(Request::Start { .. })));
    let map = |guest_at, at, access| {
        assert!(guest.changes.push(Change::Map {
            guest: guest_at,
            pages: 1,
            at,
            access,
        }));
    };
    map(CODE_AT, 2 * PAGE, Access::READ_EXECUTE);
    channel.reply(Reply::Enter {
        stack: base + 3 * VIEW + 0x2008,
        door: base + 3 * VIEW + 0x3000,
        enter: base + VIEW,
    });
    if !matches!(channel.next(), Some(Request::Done(1..))) {
        eprintln!("skipped: this processor has too few addresses");
        channel.reply(Reply::Exit(0));
        return;
    }
    let mut frame: Frame = [0; dsx_syscall::channel::FRAME];
    (frame[FRAME_RIP], frame[FRAME_RFLAGS]) = (CODE_AT, 2);
    channel.reply(Reply::SetFrame(frame));
    for from in [3 * VIEW, VIEW] {
        assert_eq!(channel.next(), Some(Request::Piece { from }));
        give(&guest, &pool, from);
        channel.reply(Reply::Resume);
    }
    let word = |at: u64| {
        let mut bytes = [0; 8];
        pool.read(at, &mut bytes).unwrap();
        u64::from_le_bytes(bytes)
    };
    let began = std::time::Instant::now();
    while word(words) == 0 && began.elapsed() < Duration::from_secs(5) {
        std::hint::spin_loop();
    }
    assert_ne!(word(words), 0, "the kernel's code heard of no touch");
    map(TOUCHED_AT, touched, Access::READ_WRITE);
    map(WRITTEN_AT, written, Access::READ_WRITE);
    pool.write(words + 8, &1u64.to_le_bytes()).unwrap();
    // The call behind the touch is the next that the kernel's process hears of.
    assert_eq!(channel.next(), Some(Request::Outside));
    assert_eq!((word(written), word(touched)), (9, 7));
    channel.reply(Reply::Exit(3));
    assert_eq!(guest.wait().unwrap().code(), Some(3));
}

/// The process has more pieces to name than there is room for, and only the kernel's process can make
/// some. The program reads a page that is not there: the kernel's process hears of it at once. The thread
/// applied nothing over and over instead, and read again.
#[test]
fn x_fr33_a_read_of_a_page_that_is_not_there_is_heard_with_no_room_for_a_name() {
    if !Compartment::available() {
        eprintln!("skipped: this computer's hypervisor is off");
        return;
    }
    const READ_AT: u64 = 0x70_0000;
    const MORE: u64 = 40;
    let (data, more) = (3 * VIEW, 4 * VIEW);
    let pool = Arc::new(Pool::create(more + MORE * VIEW).unwrap());
    pool.commit(0, pool.len()).unwrap();
    let base = pool.address(0) as u64;
    // mov eax, [READ_AT]; syscall
    let mut program = vec![0x8B, 0x04, 0x25];
    program.extend((READ_AT as u32).to_le_bytes());
    program.extend([0x0F, 0x05]);
    pool.write(2 * PAGE, &program).unwrap();
    // ud2
    pool.write(VIEW, &[0x0F, 0x0B]).unwrap();
    let kernel = [base, pool.len(), VIEW, VIEW + PAGE, 0, 0, 0, 0, 0];
    let guest = Guest::start(Path::new(HOST), &pool, 0, 2, kernel, &Asked::default()).unwrap();
    let channel = guest.channel.clone();
    assert!(matches!(channel.next(), Some(Request::Start { .. })));
    assert!(guest.changes.push(Change::Map {
        guest: CODE_AT,
        pages: 1,
        at: 2 * PAGE,
        access: Access::READ_EXECUTE,
    }));
    for at in (0..MORE).map(|piece| more + piece * VIEW) {
        let (handle, made) = pool.piece(at).unwrap();
        let handle = guest.give_piece(at, handle, made).unwrap();
        assert!(guest.changes.push(Change::Give {
            at,
            handle,
            stays: false
        }));
    }
    channel.reply(Reply::Enter {
        stack: base + data + 0x2008,
        door: base + data + 0x3000,
        enter: base + VIEW,
    });
    if !matches!(channel.next(), Some(Request::Done(1..))) {
        eprintln!("skipped: this processor has too few addresses");
        channel.reply(Reply::Exit(0));
        return;
    }
    let mut frame: Frame = [0; dsx_syscall::channel::FRAME];
    (frame[FRAME_RIP], frame[FRAME_RFLAGS]) = (CODE_AT, 2);
    channel.reply(Reply::SetFrame(frame));
    let (heard, hears) = mpsc::channel();
    let asks = channel.clone();
    std::thread::spawn(move || {
        // Nobody is there to hear once the test is over.
        let _ = heard.send(asks.next());
    });
    let asked = hears.recv_timeout(Duration::from_secs(10));
    assert_eq!(
        asked,
        Ok(Some(Request::Memory {
            address: READ_AT,
            write: false,
            execute: false,
        }))
    );
    channel.reply(Reply::Exit(3));
    assert_eq!(guest.wait().unwrap().code(), Some(3));
}

/// The kernel's code in the compartment halts with the number of a processor that sleeps. The process
/// wakes it and the code goes on: the kernel's process hears of neither.
#[test]
fn x_fr33_the_process_rings_a_processor_that_sleeps_and_its_call_goes_on() {
    if !Compartment::available() {
        eprintln!("skipped: this computer's hypervisor is off");
        return;
    }
    // mov eax, 39; syscall; syscall
    const PROGRAM: [u8; 9] = [0xB8, 0x27, 0, 0, 0, 0x0F, 0x05, 0x0F, 0x05];
    // cmp qword [rdi + 120], 39 (the call's number); jne other; mov rbx, rdi; mov edi, 1; hlt;
    // mov qword [rbx + 80], 1234 (the call's result); ret; other: ud2
    const KERNEL: [u8; 27] = [
        0x48, 0x83, 0x7F, 0x78, 0x27, 0x75, 0x12, 0x48, 0x89, 0xFB, 0xBF, 1, 0, 0, 0, 0xF4, 0x48,
        0xC7, 0x43, 0x50, 0xD2, 0x04, 0, 0, 0xC3, 0x0F, 0x0B,
    ];
    let (text, code, data) = (2 * PAGE, VIEW, 3 * VIEW);
    let pool = Arc::new(Pool::create(4 * VIEW).unwrap());
    for at in [0, code, data] {
        pool.commit(at, VIEW).unwrap();
    }
    pool.write(text, &PROGRAM).unwrap();
    pool.write(code, &KERNEL).unwrap();
    let base = pool.address(0) as u64;
    let kernel = [base, pool.len(), code, code + PAGE, 0, 0, 0, 0, 0];
    let events = [event(), event()];
    let rings = events
        .each_ref()
        .map(|event| event.as_raw_handle() as usize);
    let guest = Waiting::start(
        None,
        Path::new(HOST),
        &pool,
        &Asked::default(),
        kernel,
        &rings,
        false,
    )
    .and_then(|waiting| waiting.begin(0, 2))
    .unwrap();
    let channel = guest.channel.clone();
    assert!(matches!(channel.next(), Some(Request::Start { .. })));
    assert!(guest.changes.push(Change::Map {
        guest: CODE_AT,
        pages: 1,
        at: text,
        access: Access::READ_EXECUTE,
    }));
    let stack = data + 0x2008;
    channel.reply(Reply::Enter {
        stack: base + stack,
        door: base + data + 0x3000,
        enter: base + code,
    });
    if !matches!(channel.next(), Some(Request::Done(1..))) {
        eprintln!("skipped: this processor has too few addresses");
        channel.reply(Reply::Exit(0));
        return;
    }
    let mut frame: Frame = [0; dsx_syscall::channel::FRAME];
    (frame[FRAME_RIP], frame[FRAME_RFLAGS]) = (CODE_AT, 2);
    channel.reply(Reply::SetFrame(frame));
    for from in [data, code] {
        assert_eq!(channel.next(), Some(Request::Piece { from }));
        give(&guest, &pool, from);
        channel.reply(Reply::Resume);
    }
    // The second call, whose number is the first one's result, is the next that is heard of.
    assert_eq!(channel.next(), Some(Request::Outside));
    let mut number = [0; 8];
    pool.read(stack - REGISTERS_LEN + 120, &mut number).unwrap();
    assert_eq!(u64::from_le_bytes(number), 1234);
    // SAFETY: the events are this test's own.
    let rung = rings.map(|ring| unsafe { WaitForSingleObject(ring as _, 0) });
    assert_eq!(rung, [WAIT_TIMEOUT, WAIT_OBJECT_0]);
    channel.reply(Reply::Exit(3));
    assert_eq!(guest.wait().unwrap().code(), Some(3));
}

/// An event that resets when a wait takes it, not set.
fn event() -> OwnedHandle {
    // SAFETY: an unnamed event with no attributes, whose handle is this function's own.
    unsafe {
        let event = CreateEventW(std::ptr::null(), 0, 0, std::ptr::null());
        assert!(!event.is_null());
        OwnedHandle::from_raw_handle(event as _)
    }
}

/// The kernel frees a piece while its code runs in a compartment that has it, and makes a new one
/// there. The code never finds what the old one had again, though nothing takes the thread out.
#[test]
fn x_fr33_the_kernels_code_does_not_find_a_piece_that_the_kernel_freed() {
    if !Compartment::available() {
        eprintln!("skipped: this computer's hypervisor is off");
        return;
    }
    const OLD: u64 = 0x0101;
    const NEW: u64 = 0x0202;
    let (code, data, piece) = (VIEW, 2 * VIEW, 3 * VIEW);
    let (seen, rounds) = (data + 0x4000, data + 0x4008);
    let pool = Arc::new(Pool::create(4 * VIEW).unwrap());
    pool.commit(0, 4 * VIEW).unwrap();
    pool.write(2 * PAGE, &[0x0F, 0x05]).unwrap();
    pool.write(piece, &OLD.to_le_bytes()).unwrap();
    let base = pool.address(0) as u64;
    // mov rcx, piece; mov rdx, seen
    let mut kernel_code = vec![0x48, 0xB9];
    kernel_code.extend((base + piece).to_le_bytes());
    kernel_code.extend([0x48, 0xBA]);
    kernel_code.extend((base + seen).to_le_bytes());
    // again: inc qword [rdx + 8]; mov rax, [rcx]; mov [rdx], rax; jmp again
    kernel_code.extend([
        0x48, 0xFF, 0x42, 0x08, 0x48, 0x8B, 0x01, 0x48, 0x89, 0x02, 0xEB, 0xF4,
    ]);
    pool.write(code, &kernel_code).unwrap();

    let guests = Guests::new(HOST.into());
    guests.begin(&pool);
    assert!(guests.kernel_inside(&KernelPlace {
        base,
        len: pool.inside_len(),
        code: code..code + PAGE,
        constants: 0..0,
    }));
    let space = guests.open(0, 2).unwrap();
    guests.map(space, CODE_AT, 1, 2 * PAGE, Access::READ_EXECUTE);
    let thread = guests.thread_open(space).unwrap();
    let entrance = Entrance {
        stack: base + data + 0x2008,
        door: base + data + 0x3000,
        enter: base + code,
    };
    if !guests.enters(thread, entrance) {
        eprintln!("skipped: this processor has too few addresses");
        guests.close(space, false);
        return;
    }
    let word = |at: u64| {
        let mut bytes = [0; 8];
        pool.read(at, &mut bytes).unwrap();
        u64::from_le_bytes(bytes)
    };
    // Waits until the code went round twice from here, so that what it read is from after this.
    let goes_round = || {
        let (from, began) = (word(rounds), std::time::Instant::now());
        while word(rounds) < from + 2 && began.elapsed() < Duration::from_secs(5) {
            std::hint::spin_loop();
        }
        word(rounds) >= from + 2
    };
    std::thread::scope(|scope| {
        let guests = &guests;
        let runs = scope.spawn(move || {
            let mut registers: Registers = [0; REGISTERS];
            (registers[IP], registers[FLAGS]) = (CODE_AT, 0x202);
            let nothing = AtomicU64::new(0);
            guests.run(1, thread, &mut registers, true, &nothing)
        });
        let first = goes_round().then(|| word(seen));
        let gone = pool.give_back(piece, VIEW).unwrap();
        pool.commit(piece, VIEW).unwrap();
        pool.write(piece, &NEW.to_le_bytes()).unwrap();
        guests.pieces_gone(&gone);
        let then = goes_round().then(|| word(seen));
        guests.interrupt(1);
        assert_eq!(runs.join().unwrap(), Left::Inside);
        assert_eq!((gone.len(), first, then), (1, Some(OLD), Some(NEW)));
    });
    guests.close(space, false);
}

/// The process of a child that ended goes on as the next one's, in which the kernel's code runs too. The
/// kernel is done with the child on the host by then, and its code finds what the kernel's memory holds
/// now, by pieces that the process is given anew.
#[test]
fn x_fr23_the_next_child_has_the_kernels_code_in_the_process_of_the_last_one() {
    if !Compartment::available() {
        eprintln!("skipped: this computer's hypervisor is off");
        return;
    }
    const RESULTS_AT: u64 = 0x60_0000;
    const MAKER: u64 = u64::MAX;
    let (text, results) = (2 * PAGE, 3 * PAGE);
    let (code, data) = (VIEW, 2 * VIEW);
    let read = data + 0x40;
    let pool = Arc::new(Pool::create(4 * VIEW).unwrap());
    pool.commit(0, 3 * VIEW).unwrap();
    // The call's number is the address to read, and its result what is there.
    // mov rax, [rdi + 120]; mov rax, [rax]; mov [rdi + 80], rax; ret
    let kernel_code = [
        0x48, 0x8B, 0x47, 0x78, 0x48, 0x8B, 0x00, 0x48, 0x89, 0x47, 0x50, 0xC3,
    ];
    pool.write(code, &kernel_code).unwrap();
    let base = pool.address(0) as u64;
    // mov rax, read; syscall; mov [RESULTS_AT], rax; mov rax, a word of this process alone; syscall
    let mut program = vec![0x48, 0xB8];
    program.extend((base + read).to_le_bytes());
    program.extend([0x0F, 0x05, 0x48, 0x89, 0x04, 0x25]);
    program.extend((RESULTS_AT as u32).to_le_bytes());
    program.extend([0x48, 0xB8]);
    program.extend((&raw const OUTSIDE_ONLY as u64).to_le_bytes());
    program.extend([0x0F, 0x05]);
    pool.write(text, &program).unwrap();

    let guests = Guests::new(HOST.into()).with_ahead(Mode::TakenOver);
    guests.begin(&pool);
    guests.on_wake(Box::new(|| {}));
    assert!(guests.kernel_inside(&KernelPlace {
        base,
        len: pool.inside_len(),
        code: code..code + PAGE,
        constants: 0..0,
    }));
    let word = |at: u64| {
        let mut bytes = [0; 8];
        pool.read(at, &mut bytes).unwrap();
        u64::from_le_bytes(bytes)
    };
    let mut last = None;
    for child in 0..6u64 {
        let queue = (4 + child % 4 * 2) * PAGE;
        pool.write(queue, &[0; 2 * PAGE as usize]).unwrap();
        pool.write(results, &[0; 8]).unwrap();
        pool.write(read, &(0xB000 + child).to_le_bytes()).unwrap();
        let space = guests.open(queue, 2).unwrap();
        guests.begins(space, MAKER, None);
        guests.map(space, CODE_AT, 1, text, Access::READ_EXECUTE);
        guests.map(space, RESULTS_AT, 1, results, Access::READ_WRITE);
        let thread = guests.thread_open(space).unwrap();
        let pid = guests.host_ids()[&space];
        assert!(
            last.is_none_or(|last| last == pid),
            "it has another process"
        );
        // Each thread of the kernel's has a stack of its own.
        let entrance = Entrance {
            stack: base + data + 0x2008 + child * PAGE,
            door: base + data + 0x9000,
            enter: base + code,
        };
        if !guests.enters(thread, entrance) {
            eprintln!("skipped: this processor has too few addresses");
            guests.close(space, false);
            return;
        }
        let mut registers: Registers = [0; REGISTERS];
        (registers[IP], registers[FLAGS]) = (CODE_AT, 0x202);
        let left = guests.run(1, thread, &mut registers, true, &AtomicU64::new(0));
        assert_eq!(left, Left::Inside);
        assert_eq!(word(results), 0xB000 + child);
        last = guests.leaves(space, MAKER).then_some(pid);
        assert_eq!(last.is_some(), child > 0);
        guests.thread_close(thread);
        guests.close(space, false);
        while guests.leaving() {
            std::thread::sleep(Duration::from_millis(1));
        }
    }
    let counts = guests.made_ahead();
    assert_eq!((counts.kept, counts.used), (5, 4), "{counts:?}");
}

/// Whoever is about to end the process has it asked to leave. Its thread is in the kernel's code, which
/// goes on in the kernel's process with what the thread had.
#[test]
fn x_fr35_a_process_that_leaves_hands_over_what_it_did_of_the_kernels_work() {
    for _ in 0..20 {
        let Some(spins) = Spins::start(false) else {
            return;
        };
        let (tell, told) = mpsc::channel();
        spins
            .guests
            .on_gone(Box::new(move || tell.send(()).unwrap()));
        let left = spins.runs(|process| {
            assert!(spins.guests.leave_process(process));
        });
        assert_eq!(left, Left::Inside);
        assert_eq!(spins.word(spins.door) as u32, OUTSIDE);
        let base = spins.pool.address(0) as u64;
        // rdx, and where it goes on: in the round.
        assert_eq!(spins.word(spins.door + 8 + 2 * 8), base + spins.rounds);
        let at = spins.word(spins.door + 8 + 16 * 8) - base - VIEW;
        assert!((10..15).contains(&at), "{at:#x}");
        spins.hears_gone(&told);
        // Nothing of it runs any more.
        let rounds = spins.word(spins.rounds);
        std::thread::sleep(Duration::from_millis(2));
        assert_eq!(spins.word(spins.rounds), rounds);
        spins.guests.close(spins.space, false);
    }
}

/// Something of the host's ends the one thread that is in the kernel's code, and the process stays. What
/// the thread was at goes on in the kernel's process, at once.
#[test]
fn x_fr35_the_work_of_a_thread_that_was_ended_goes_on() {
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Thread32First, Thread32Next, TH32CS_SNAPTHREAD, THREADENTRY32,
    };
    use windows_sys::Win32::System::Threading::{
        OpenThread, TerminateThread, THREAD_QUERY_INFORMATION, THREAD_TERMINATE,
    };
    use windows_sys::Win32::System::WindowsProgramming::QueryThreadCycleTime;
    /// The thread of `process` that ran for longest: the one whose code goes round.
    fn busiest(process: u32) -> OwnedHandle {
        let mut most: Option<(u64, OwnedHandle)> = None;
        // SAFETY: the snapshot and each thread's handle are owned, and the entry is as long as it says.
        unsafe {
            let all = CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0);
            let all = OwnedHandle::from_raw_handle(all as _);
            let mut one: THREADENTRY32 = std::mem::zeroed();
            one.dwSize = size_of::<THREADENTRY32>() as u32;
            let mut more = Thread32First(all.as_raw_handle() as _, &mut one);
            while more != 0 {
                if one.th32OwnerProcessID == process {
                    let rights = THREAD_QUERY_INFORMATION | THREAD_TERMINATE;
                    let thread = OpenThread(rights, 0, one.th32ThreadID);
                    assert!(!thread.is_null());
                    let mut ran = 0;
                    assert_ne!(QueryThreadCycleTime(thread, &mut ran), 0);
                    let thread = OwnedHandle::from_raw_handle(thread as _);
                    if most.as_ref().is_none_or(|(so_far, _)| ran > *so_far) {
                        most = Some((ran, thread));
                    }
                }
                more = Thread32Next(all.as_raw_handle() as _, &mut one);
            }
        }
        most.expect("the process has threads").1
    }
    for _ in 0..20 {
        let Some(spins) = Spins::start(false) else {
            return;
        };
        let mut ended = None;
        let left = spins.runs(|process| {
            // It runs for longer than all that the start took.
            std::thread::sleep(Duration::from_millis(100));
            let thread = busiest(process);
            ended = Some(std::time::Instant::now());
            // SAFETY: a thread of a process that this test started.
            assert_ne!(
                unsafe { TerminateThread(thread.as_raw_handle() as _, 1) },
                0
            );
        });
        let took = ended.unwrap().elapsed();
        eprintln!("the kernel's process went on after {took:?}");
        assert_eq!(left, Left::Inside);
        assert!(took < Duration::from_secs(5), "{took:?}");
        let base = spins.pool.address(0) as u64;
        assert_eq!(spins.word(spins.door + 8 + 2 * 8), base + spins.rounds);
        let at = spins.word(spins.door + 8 + 16 * 8) - base - VIEW;
        assert!((10..15).contains(&at), "{at:#x}");
        spins.guests.close(spins.space, false);
    }
}

/// One that somebody suspended runs on for it, however often that was.
#[test]
fn x_fr35_a_process_that_was_suspended_leaves() {
    #[link(name = "ntdll")]
    extern "system" {
        fn NtSuspendProcess(process: windows_sys::Win32::Foundation::HANDLE) -> i32;
    }
    use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_SUSPEND_RESUME};
    let Some(spins) = Spins::start(false) else {
        return;
    };
    let left = spins.runs(|process| {
        // SAFETY: a process of this test's own, whose handle is owned.
        unsafe {
            let handle = OpenProcess(PROCESS_SUSPEND_RESUME, 0, process);
            assert!(!handle.is_null());
            let handle = OwnedHandle::from_raw_handle(handle as _);
            for _ in 0..3 {
                assert!(NtSuspendProcess(handle.as_raw_handle() as _) >= 0);
            }
        }
        assert!(spins.guests.leave_process(process));
    });
    assert_eq!(left, Left::Inside);
    spins.guests.close(spins.space, false);
}

/// One in its program's code has nothing to finish.
#[test]
fn x_fr35_a_process_that_leaves_from_its_programs_code_leaves_nothing() {
    let Some(spins) = Spins::start(true) else {
        return;
    };
    let (tell, told) = mpsc::channel();
    spins
        .guests
        .on_gone(Box::new(move || tell.send(()).unwrap()));
    let left = spins.runs(|process| {
        assert!(spins.guests.leave_process(process));
        assert!(!spins.guests.leave_process(u32::MAX));
    });
    assert_eq!(left, Left::Gone);
    assert_eq!(spins.word(spins.door) as u32, 0);
    spins.hears_gone(&told);
    spins.guests.close(spins.space, false);
}

/// A process whose program is over ends with nothing told.
#[test]
fn x_fr35_the_end_of_a_program_that_is_over_is_nothing_to_tell() {
    let Some(spins) = Spins::start(true) else {
        return;
    };
    let (tell, told) = mpsc::channel();
    spins
        .guests
        .on_gone(Box::new(move || tell.send(()).unwrap()));
    spins.guests.close(spins.space, false);
    drop(spins);
    // The last hold on what tells goes with the process.
    assert_eq!(
        told.recv_timeout(Duration::from_secs(10)),
        Err(mpsc::RecvTimeoutError::Disconnected)
    );
}

fn ends_by_force(process: u32) {
    use windows_sys::Win32::System::Threading::{OpenProcess, TerminateProcess, PROCESS_TERMINATE};
    // SAFETY: the process is one that this program's kernel side started, and the handle is owned.
    unsafe {
        let process = OpenProcess(PROCESS_TERMINATE, 0, process);
        assert!(!process.is_null());
        let process = OwnedHandle::from_raw_handle(process as _);
        assert_ne!(TerminateProcess(process.as_raw_handle() as _, 1), 0);
    }
}

/// What the test below starts this program again for.
#[test]
#[ignore = "x_fr35_a_guest_whose_kernel_was_cut_ends_to_start_again starts it"]
fn is_cut() {
    let Some(spins) = Spins::start(false) else {
        std::process::exit(0);
    };
    spins.runs(ends_by_force);
    std::process::exit(1);
}

/// A process that is ended without notice: the guest has to start again only where that was in the
/// middle of the kernel's work.
#[test]
fn x_fr35_a_guest_whose_kernel_was_cut_ends_to_start_again() {
    let Some(spins) = Spins::start(true) else {
        return;
    };
    assert_eq!(spins.runs(ends_by_force), Left::Gone);
    spins.guests.close(spins.space, false);

    let ended = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "is_cut", "--ignored", "--nocapture"])
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&ended.stderr);
    assert_eq!(
        ended.status.code(),
        Some(dsx_process::exit_code::CUT.into()),
        "{said}"
    );
    assert!(said.contains("the guest has to start again"), "{said}");
}

/// The process leaves while its thread has the lock of its queue of changes, in the kernel's code, and
/// somebody waits for that lock with the space held. The processor that runs the thread hears where the
/// work goes on without the space: only then can the kernel let go of the lock, and the rest go on.
#[test]
fn x_fr35_the_rest_goes_on_when_a_process_leaves_with_a_lock() {
    /// A number of the kernel's own that no thread of this process has, and what says that somebody
    /// sleeps for the lock (`asm/change_queue.h`).
    const HOLDER: u32 = 100;
    const SLEEPS: u32 = 0x8000;
    if !Compartment::available() {
        eprintln!("skipped: this computer's hypervisor is off");
        return;
    }
    let (code, data) = (VIEW, 2 * VIEW);
    let door = data + 0x3000;
    let pool = Arc::new(Pool::create(3 * VIEW).unwrap());
    pool.commit(0, 3 * VIEW).unwrap();
    pool.write(2 * PAGE, &[0x0F, 0x05]).unwrap();
    let base = pool.address(0) as u64;
    let lock = Changes::turn(pool.address(0));
    // As the kernel's code does it: whatever brings memory comes first, then the thread says that it is
    // about to have the lock, and takes it. It never gets further.
    // mov rax, turn; mov rcx, lock; mov edx, [rcx]; mov dword [rax], 1; mov dword [rcx], HOLDER; jmp $
    let mut kernel_code = vec![0x48, 0xB8];
    kernel_code.extend((base + door + Entrance::TURN).to_le_bytes());
    kernel_code.extend([0x48, 0xB9]);
    kernel_code.extend((lock as u64).to_le_bytes());
    kernel_code.extend([0x8B, 0x11, 0xC7, 0x00, 1, 0, 0, 0, 0xC7, 0x01]);
    kernel_code.extend(HOLDER.to_le_bytes());
    kernel_code.extend([0xEB, 0xFE]);
    pool.write(code, &kernel_code).unwrap();
    // SAFETY: the word is in the first piece of the pool, which stays committed, and both sides reach it
    // as an atomic.
    let lock = unsafe { &*lock.cast::<AtomicU32>() };

    let guests = Guests::new(HOST.into());
    guests.begin(&pool);
    assert!(guests.kernel_inside(&KernelPlace {
        base,
        len: pool.inside_len(),
        code: code..code + PAGE,
        constants: 0..0,
    }));
    let space = guests.open(0, 2).unwrap();
    guests.map(space, CODE_AT, 1, 2 * PAGE, Access::READ_EXECUTE);
    let thread = guests.thread_open(space).unwrap();
    let entrance = Entrance {
        stack: base + data + 0x2008,
        door: base + door,
        enter: base + code,
    };
    if !guests.enters(thread, entrance) {
        eprintln!("skipped: this processor has too few addresses");
        guests.close(space, false);
        return;
    }
    let process = guests.host_ids()[&space];
    let soon = |so: &dyn Fn() -> bool| {
        let began = std::time::Instant::now();
        while !so() && began.elapsed() < Duration::from_secs(20) {
            std::thread::yield_now();
        }
        so()
    };
    std::thread::scope(|scope| {
        let guests = &guests;
        let (left, why) = mpsc::channel();
        scope.spawn(move || {
            let mut registers: Registers = [0; REGISTERS];
            (registers[IP], registers[FLAGS]) = (CODE_AT, 0x202);
            let nothing = AtomicU64::new(0);
            left.send(guests.run(1, thread, &mut registers, true, &nothing))
        });
        let has = soon(&|| lock.load(Ordering::SeqCst) == HOLDER);
        // Another processor changes something in the space, and waits for the lock with the space held.
        let waits =
            scope.spawn(move || guests.map(space, 0x70_0000, 1, 3 * PAGE, Access::READ_WRITE));
        let waited = has && soon(&|| lock.load(Ordering::SeqCst) == HOLDER | SLEEPS);
        let asked = guests.leave_process(process);
        let why = why.recv_timeout(Duration::from_secs(20));
        let still = !waits.is_finished();
        let mut word = [0; 4];
        pool.read(door, &mut word).unwrap();
        // What the kernel does then: it goes on with the thread's work, and lets go of the lock.
        lock.store(0, Ordering::SeqCst);
        while !waits.is_finished() {
            waits.thread().unpark();
            std::thread::yield_now();
        }
        assert!(
            has && waited,
            "nobody waited for the lock that the thread had"
        );
        assert!(
            asked,
            "the process is not known while its lock is waited for"
        );
        assert_eq!(why, Ok(Left::Inside), "nobody has what the thread was at");
        assert!(still, "nobody waited for the lock any more");
        assert_eq!(u32::from_le_bytes(word), OUTSIDE);
    });
    guests.close(space, false);
}
