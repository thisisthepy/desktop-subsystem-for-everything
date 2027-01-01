//! A kernel is placed in the host's memory, entered with the host's table, and left when it
//! halts.
#![cfg(all(target_arch = "x86_64", any(windows, target_os = "linux")))]

use dsx_kernel::fault::FaultKind;
use dsx_kernel::image::ImageError;
use dsx_kernel::spaces::{
    KernelPlace, Left, Page, Recorded, Registers, Spaces, State, Told, ORIG_AX, WHOLE,
};
use dsx_kernel::start::{
    ask_end, ask_freeze, ask_let_go, ask_power_off, give_input, run, run_with, Ended, Options,
    StartError,
};
use dsx_memory::Access;
use dsx_memory::Pool;
use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock};

/// The heap, and how many bytes of it are taken.
struct Counted;

static TAKEN: AtomicUsize = AtomicUsize::new(0);

// SAFETY: the system's own heap does the work; only the sizes are added up beside it.
unsafe impl GlobalAlloc for Counted {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        TAKEN.fetch_add(layout.size(), Ordering::Relaxed);
        // SAFETY: the caller's promise is passed on.
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, at: *mut u8, layout: Layout) {
        TAKEN.fetch_sub(layout.size(), Ordering::Relaxed);
        // SAFETY: as above.
        unsafe { System.dealloc(at, layout) }
    }
}

#[global_allocator]
static HEAP: Counted = Counted;

// It reads the definition of the host's table; these tests take where each entry lies.
#[allow(dead_code)]
#[path = "../host_table_generate.rs"]
mod host_table_generate;

/// Where the entry called `name` lies in the host's table, from the table's own definition, so
/// that an entry that comes at another place never has a test call something else.
fn place(name: &str) -> usize {
    static NAMES: LazyLock<Vec<String>> = LazyLock::new(|| {
        let table = host_table_generate::parse(include_str!("../host_table.calls")).unwrap();
        table.names().into_iter().map(String::from).collect()
    });
    let index = NAMES.iter().position(|entry| entry == name);
    index.unwrap_or_else(|| panic!("the host's table has no {name}")) * size_of::<u64>()
}

/// The lowest byte of [`place`] in an instruction. Each has four bytes for it, also where one
/// would do, so that a new entry in the table never moves one out of an instruction's reach.
fn low(name: &str) -> u8 {
    u16::try_from(place(name)).unwrap().to_le_bytes()[0]
}

/// The byte after [`low`]. The two above it are zeros.
fn high(name: &str) -> u8 {
    u16::try_from(place(name)).unwrap().to_le_bytes()[1]
}

const HEADER: usize = 64;
const SEGMENT: usize = 56;
const CODE_AT: usize = HEADER + 2 * SEGMENT;
const MESSAGE: &[u8] = b"the kernel is in\n";

/// An image whose code prints [`MESSAGE`], prints the first five bytes of its command line,
/// and halts with code 7. It is entered as the kernel is: a System V call with the host's
/// table in `rdi`.
fn sample() -> Vec<u8> {
    let mut code: Vec<u8> = Vec::new();
    code.extend([0x53]); // push rbx
    code.extend([0x48, 0x89, 0xfb]); // mov rbx, rdi
    code.extend([0x48, 0x8d, 0x3d, 42, 0, 0, 0]); // lea rdi, [rip + message]
    code.extend([0xbe, MESSAGE.len() as u8, 0, 0, 0]); // mov esi, length
    code.extend([0xff, 0x93, low("print"), high("print"), 0, 0]); // call [rbx + print]
    code.extend([
        0x48,
        0x8b,
        0xbb,
        low("command_line"),
        high("command_line"),
        0,
        0,
    ]); // mov rdi, [rbx + command_line]
    code.extend([0xbe, 5, 0, 0, 0]); // mov esi, 5
    code.extend([0xff, 0x93, low("print"), high("print"), 0, 0]); // call [rbx + print]
    code.extend([0xbf, 7, 0, 0, 0]); // mov edi, 7
    code.extend([0xff, 0x93, low("halt"), high("halt"), 0, 0]); // call [rbx + halt]
    code.extend([0x0f, 0x0b]); // ud2
    assert_eq!(code.len(), 53, "the message follows the code");
    code.extend(MESSAGE);
    image_of(&code)
}

/// An image that is `code`, entered at its first byte, and the note every kernel has: what its
/// memory must begin at a multiple of, here 1 MiB.
fn image_of(code: &[u8]) -> Vec<u8> {
    let mut bytes = vec![0u8; CODE_AT];
    bytes[..4].copy_from_slice(&[0x7f, b'E', b'L', b'F']);
    bytes[4] = 2;
    bytes[5] = 1;
    bytes[6] = 1;
    bytes[16..18].copy_from_slice(&3u16.to_le_bytes());
    bytes[18..20].copy_from_slice(&62u16.to_le_bytes());
    bytes[24..32].copy_from_slice(&(CODE_AT as u64).to_le_bytes());
    bytes[32..40].copy_from_slice(&(HEADER as u64).to_le_bytes());
    bytes[54..56].copy_from_slice(&(SEGMENT as u16).to_le_bytes());
    bytes[56..58].copy_from_slice(&2u16.to_le_bytes());
    let size = (CODE_AT + code.len()) as u64;
    bytes[HEADER..HEADER + 4].copy_from_slice(&1u32.to_le_bytes());
    bytes[HEADER + 4..HEADER + 8].copy_from_slice(&5u32.to_le_bytes());
    bytes[HEADER + 32..HEADER + 40].copy_from_slice(&size.to_le_bytes());
    bytes[HEADER + 40..HEADER + 48].copy_from_slice(&size.to_le_bytes());
    let note = [
        &4u32.to_le_bytes()[..],
        &8u32.to_le_bytes(),
        &1u32.to_le_bytes(),
        b"DSX\0",
        &(1u64 << 20).to_le_bytes(),
    ]
    .concat();
    // The note is read from the file, after the part that is loaded.
    bytes[NOTE..NOTE + 4].copy_from_slice(&4u32.to_le_bytes());
    bytes[NOTE + 8..NOTE + 16].copy_from_slice(&size.to_le_bytes());
    bytes[NOTE + 32..NOTE + 40].copy_from_slice(&(note.len() as u64).to_le_bytes());
    bytes.extend(code);
    bytes.extend(note);
    bytes
}

const CODE: u64 = CODE_AT as u64;
/// Where the header of the note is.
const NOTE: usize = HEADER + SEGMENT;

/// One kernel runs in a process, and the tests of this file share theirs.
static ONE_KERNEL: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn alone() -> std::sync::MutexGuard<'static, ()> {
    ONE_KERNEL.lock().unwrap_or_else(|held| held.into_inner())
}

fn options() -> Options {
    Options {
        memory: 1 << 20,
        map_range: 1 << 20,
        file_room: 0,
        memory_in: None,
        command_line: "quiet loglevel=0".into(),
        processors: 1,
        folders: Vec::new(),
        offered: None,
        first_files: Vec::new(),
        links: Vec::new(),
        served: Vec::new(),
        localhost: None,
        keeps: None,
        listening: None,
        reaches: Vec::new(),
        on_fault: None,
        on_halt: None,
        last_lines: 0,
    }
}

#[test]
fn fr48_a_kernel_is_entered_with_the_hosts_table_and_left_when_it_halts() {
    let _alone = alone();
    let image = sample();
    // Twice: leaving the kernel puts the host's thread back as it was, so it can enter again.
    for _ in 0..2 {
        let mut printed = Vec::new();
        let code = run(&image, &options(), &mut |text| printed.push(text.to_vec()))
            .expect("the kernel starts");
        assert_eq!(code, Ended::Halted(7), "the code the kernel halted with");
        assert_eq!(printed, [MESSAGE.to_vec(), b"quiet".to_vec()]);
    }
}

#[test]
fn x_fr33_a_kernel_whose_code_has_no_place_in_the_guests_processes_does_not_start() {
    let _alone = alone();
    let options = Options {
        memory: dsx_memory::VIEW as usize * 16,
        ..options()
    };
    // It runs the kernel's code in the guest's processes, and finds no place for it there.
    let host = OneCall {
        inside: true,
        ..OneCall::default()
    };
    let ended = run_with(sample(), options, &mut |_| {}, &host);
    assert!(matches!(ended, Err(StartError::NoPlaceInside)), "{ended:?}");
}

#[test]
fn fr48_a_kernel_with_nothing_to_run_waits_in_the_host_until_its_timer_runs_out() {
    let _alone = alone();
    // Asks for the timer 20 ms from now, waits for an interrupt, and halts with the word of
    // waiting interrupts.
    #[rustfmt::skip]
    let waits = image_of(&[
        0x53, // push rbx
        0x48, 0x89, 0xfb, // mov rbx, rdi
        0xbf, 0x00, 0x2d, 0x31, 0x01, // mov edi, 20_000_000
        0xff, 0x93, low("timer"), high("timer"), 0, 0, // call [rbx + timer]
        0xff, 0x93, low("idle"), high("idle"), 0, 0, // call [rbx + idle]
        0x48, 0x8b, 0x83, low("pending"), high("pending"), 0, 0, // mov rax, [rbx + pending]: the word of waiting interrupts
        0x8b, 0x38, // mov edi, [rax]
        0xff, 0x93, low("halt"), high("halt"), 0, 0, // call [rbx + halt]
        0x0f, 0x0b, // ud2
    ]);
    let before = std::time::Instant::now();
    let ended = run(&waits, &options(), &mut |_| {}).unwrap();
    assert_eq!(ended, Ended::Halted(1), "the timer's interrupt waits");
    assert!(
        before.elapsed() >= std::time::Duration::from_millis(20),
        "the kernel waited for its timer: {:?}",
        before.elapsed()
    );
}

#[test]
fn fr48_a_timer_of_a_millisecond_goes_off_on_time_and_not_on_the_hosts_clock_tick() {
    let _alone = alone();
    // Asks for the timer a millisecond from now, waits for its interrupt and clears it, again
    // and again, reading the kernel's clock before the first and after the last, and halts with
    // the microseconds one round took on average. A host whose timed waits end on its clock's
    // tick (15.6 ms on Windows by default) would make each round a tick long.
    const ROUNDS: u32 = 200;
    const MILLISECOND: u32 = 1_000_000;
    #[rustfmt::skip]
    let mut code: Vec<u8> = vec![
        0x53, // push rbx
        0x48, 0x89, 0xfb, // mov rbx, rdi
        0x41, 0x54, // push r12
        0x41, 0x56, // push r14: the stack is 16 bytes aligned again
        0xff, 0x93, low("clock"), high("clock"), 0, 0, // call [rbx + clock]
        0x49, 0x89, 0xc6, // mov r14, rax
        0x41, 0xbc, // mov r12d, ROUNDS
    ];
    code.extend(ROUNDS.to_le_bytes());
    let round = code.len();
    code.push(0xbf); // mov edi, a millisecond
    code.extend(MILLISECOND.to_le_bytes());
    #[rustfmt::skip]
    code.extend([
        0xff, 0x93, low("timer"), high("timer"), 0, 0, // call [rbx + timer]
        0xff, 0x93, low("idle"), high("idle"), 0, 0, // call [rbx + idle]
        0x48, 0x8b, 0x83, low("pending"), high("pending"), 0, 0, // mov rax, [rbx + pending]: the word of waiting interrupts
        0x48, 0xc7, 0x00, 0, 0, 0, 0, // mov qword [rax], 0: taken
        0x41, 0xff, 0xcc, // dec r12d
        0x75, 0, // jnz round
    ]);
    let after = code.len();
    code[after - 1] = (round as isize - after as isize) as i8 as u8;
    #[rustfmt::skip]
    code.extend([
        0xff, 0x93, low("clock"), high("clock"), 0, 0, // call [rbx + clock]
        0x4c, 0x29, 0xf0, // sub rax, r14: the nanoseconds of all rounds
        0x31, 0xd2, // xor edx, edx
        0xb9, // mov ecx, the nanoseconds in a microsecond of each round
    ]);
    code.extend((ROUNDS * 1000).to_le_bytes());
    #[rustfmt::skip]
    code.extend([
        0x48, 0xf7, 0xf1, // div rcx
        0x89, 0xc7, // mov edi, eax
        0xff, 0x93, low("halt"), high("halt"), 0, 0, // call [rbx + halt]
        0x0f, 0x0b, // ud2
    ]);
    let Ended::Halted(round_micros) = run(&image_of(&code), &options(), &mut |_| {}).unwrap()
    else {
        panic!("the kernel's code faulted");
    };
    // Never before its time, and on average under a millisecond late.
    assert!(
        (1000..2000).contains(&round_micros),
        "a round of a 1 ms timer took {round_micros} µs on average over {ROUNDS} rounds"
    );
}

#[test]
fn fr48_a_processor_the_kernel_starts_runs_on_a_thread_of_its_own_and_interrupts_another() {
    let _alone = alone();
    // The first processor starts the second at `second`, halts with 99 if it could not, and
    // otherwise waits for an interrupt and halts with its word of waiting interrupts. The
    // second sends the first interrupt 4 and stops. The first can only wake if the second
    // ran, on a thread of its own, while the first waited.
    #[rustfmt::skip]
    let mut first: Vec<u8> = vec![
        0x53, // push rbx
        0x48, 0x89, 0xfb, // mov rbx, rdi
        0x48, 0x8d, 0x35, 0, 0, 0, 0, // lea rsi, [rip + second]
        0xbf, 1, 0, 0, 0, // mov edi, 1
        0xff, 0x93, low("processor_start"), high("processor_start"), 0, 0, // call [rbx + processor_start]
        0x48, 0x85, 0xc0, // test rax, rax
        0x75, 0x0b, // jnz started
        0xbf, 99, 0, 0, 0, // mov edi, 99
        0xff, 0x93, low("halt"), high("halt"), 0, 0, // call [rbx + halt]
        // started:
        0xff, 0x93, low("idle"), high("idle"), 0, 0, // call [rbx + idle]
        0x48, 0x8b, 0x83, low("pending"), high("pending"), 0, 0, // mov rax, [rbx + pending]: the words of waiting interrupts
        0x8b, 0x38, // mov edi, [rax]: the first processor's
        0xff, 0x93, low("halt"), high("halt"), 0, 0, // call [rbx + halt]
        0x0f, 0x0b, // ud2
    ];
    let second = first.len() as i32 - 11;
    first[7..11].copy_from_slice(&second.to_le_bytes());
    #[rustfmt::skip]
    first.extend([
        0x53, // push rbx
        0x48, 0x89, 0xfb, // mov rbx, rdi
        0x31, 0xff, // xor edi, edi
        0xbe, 4, 0, 0, 0, // mov esi, 4
        0xff, 0x93, low("interrupt_send"), high("interrupt_send"), 0, 0, // call [rbx + interrupt_send]
        0xff, 0x93, low("processor_stop"), high("processor_stop"), 0, 0, // call [rbx + processor_stop]
        0x0f, 0x0b, // ud2
    ]);
    let two = Options {
        processors: 2,
        ..options()
    };
    let ended = run(&image_of(&first), &two, &mut |_| {}).unwrap();
    assert_eq!(
        ended,
        Ended::Halted(4),
        "the second processor ran and interrupted the first"
    );
    // With one processor the kernel cannot start a second.
    let ended = run(&image_of(&first), &options(), &mut |_| {}).unwrap();
    assert_eq!(ended, Ended::Halted(99), "no second processor to start");
}

#[test]
fn fr48_the_kernels_clock_counts_nanoseconds_and_never_goes_back() {
    let _alone = alone();
    // Reads the clock, spins until it has moved on by a millisecond, and halts with 5. A
    // clock that stood still or went back would never let it halt.
    #[rustfmt::skip]
    let spins = image_of(&[
        0x53, // push rbx
        0x48, 0x89, 0xfb, // mov rbx, rdi
        0x41, 0x54, // push r12
        0x50, // push rax: the stack is 16 bytes aligned again
        0xff, 0x93, low("clock"), high("clock"), 0, 0, // call [rbx + clock]
        0x49, 0x89, 0xc4, // mov r12, rax
        0x49, 0x81, 0xc4, 0x40, 0x42, 0x0f, 0x00, // add r12, 1_000_000
        0xff, 0x93, low("clock"), high("clock"), 0, 0, // again: call [rbx + clock]
        0x4c, 0x39, 0xe0, // cmp rax, r12
        0x72, 0xf5, // jb again
        0xbf, 0x05, 0x00, 0x00, 0x00, // mov edi, 5
        0xff, 0x93, low("halt"), high("halt"), 0, 0, // call [rbx + halt]
        0x0f, 0x0b, // ud2
    ]);
    let before = std::time::Instant::now();
    let ended = run(&spins, &options(), &mut |_| {}).unwrap();
    assert_eq!(ended, Ended::Halted(5));
    assert!(before.elapsed() >= std::time::Duration::from_millis(1));
}

#[test]
fn nfr5_a_fault_in_the_kernels_code_is_reported_and_the_host_process_goes_on() {
    let _alone = alone();
    let mut printed = Vec::new();
    let mut output = |text: &[u8]| printed.push(text.to_vec());

    // An instruction that cannot run, after two that can.
    let stuck = image_of(&[0x90, 0x90, 0x0f, 0x0b]);
    let Ended::Faulted(fault) = run(&stuck, &options(), &mut output).unwrap() else {
        panic!("the kernel faulted");
    };
    assert_eq!(fault.kind, FaultKind::Instruction);
    assert_eq!(fault.at, CODE + 2, "where the instruction is in the image");
    assert_eq!(
        fault.to_string(),
        format!(
            "the kernel ran an instruction that cannot run at image offset {:#x}, stack pointer {:#x}{}, flags {:#x}",
            CODE + 2,
            fault.stack,
            fault.top.map(|top| format!(" holding {top:#x}")).unwrap_or_default(),
            fault.flags
        )
    );

    // The instruction that fills the room between functions, which nobody is to come to: int3.
    let between = image_of(&[0x90, 0xcc]);
    let Ended::Faulted(fault) = run(&between, &options(), &mut output).unwrap() else {
        panic!("the kernel faulted");
    };
    assert_eq!(fault.kind, FaultKind::Instruction);
    assert_eq!(fault.at, CODE + 1, "where the instruction is in the image");

    // A write to an address where nothing is: mov qword ptr [0x1000], 0.
    let astray = image_of(&[
        0x48, 0xc7, 0x04, 0x25, 0x00, 0x10, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    ]);
    let Ended::Faulted(fault) = run(&astray, &options(), &mut output).unwrap() else {
        panic!("the kernel faulted");
    };
    assert_eq!(fault.kind, FaultKind::Access);
    assert_eq!(fault.at, CODE);
    assert_eq!(fault.address, Some(0x1000));
    let seen = dsx_kernel::fault::seen().unwrap().to_string();
    let flags = format!(" {:#x}", fault.flags);
    assert!(
        seen.contains("; registers: ") && seen.contains(&flags),
        "{seen}"
    );
    // Windows says that nothing is there: free addresses.
    if cfg!(windows) {
        assert!(seen.contains("is 0xc0000005, and it has "), "{seen}");
        assert!(seen.contains(" at the address, state 0x10000, "), "{seen}");
    }

    // The host's thread is as it was: a kernel that works still runs, and says so.
    let ended = run(&sample(), &options(), &mut output).unwrap();
    assert_eq!(ended, Ended::Halted(7));
    assert_eq!(printed, [MESSAGE.to_vec(), b"quiet".to_vec()]);
}

/// How this test's program ends when `test` runs alone in it with `child` set, and what it said.
fn ended_alone(test: &str, child: &str, value: &str) -> (std::process::ExitStatus, String) {
    let ended = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "--nocapture", test])
        .env(child, value)
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&ended.stderr).into_owned();
    (ended.status, said)
}

/// The kernel's flags stay with the kernel's code. With its trap flag the host's code would stop
/// again on the way out, and end the process with that in place of the fault; with its direction
/// flag it would copy backwards.
#[test]
fn nfr5_a_fault_with_flags_the_host_never_has_is_told_once_and_leaves_them_in_the_kernel() {
    const CHILD: &str = "DSX_TEST_KERNEL_FLAGS";
    const NAME: &str =
        "nfr5_a_fault_with_flags_the_host_never_has_is_told_once_and_leaves_them_in_the_kernel";
    // Nested task, overflow, direction, interrupts, trap and carry.
    const FLAGS: u64 = 0x4f03;
    const TRAP: u64 = 0x100;
    // The processor sets this one itself for the report of a fault.
    const RESUME: u64 = 0x1_0000;
    const NOT_THE_HOSTS: u64 = 0x4500;
    let _alone = alone();
    if std::env::var_os(CHILD).is_some() {
        // The trap flag stops the processor after the instruction that follows `popfq`: that one
        // never ends, so its own fault is the first.
        let code = image_of(&[
            0x68, 0x03, 0x4f, 0x00, 0x00, // push 0x4f03
            0x9d, // popfq
            0x0f, 0x0b, // ud2
        ]);
        let ended = run(&code, &options(), &mut |_| {}).unwrap();
        let flags: u64;
        // SAFETY: it reads the flags.
        unsafe { std::arch::asm!("pushfq", "pop {}", out(reg) flags) };
        let Ended::Faulted(fault) = ended else {
            panic!("the kernel faulted");
        };
        assert_eq!((fault.kind, fault.at), (FaultKind::Instruction, CODE + 6));
        assert_eq!(fault.flags & !RESUME, FLAGS, "{fault}");
        assert_eq!(flags & NOT_THE_HOSTS, 0, "the host's code has {flags:#x}");
        // An instruction that ends is no fault of its own: the processor stops after it, still in
        // the kernel's code.
        let code = image_of(&[
            0x68, 0x03, 0x4f, 0x00, 0x00, // push 0x4f03
            0x9d, // popfq
            0x90, // nop
            0x0f, 0x0b, // ud2
        ]);
        let Ended::Faulted(fault) = run(&code, &options(), &mut |_| {}).unwrap() else {
            panic!("the kernel faulted");
        };
        assert_eq!((fault.kind, fault.at), (FaultKind::Instruction, CODE + 7));
        // Windows takes the trap flag out of what it tells of the stop that this flag made. In
        // the first case, an instruction that cannot run, it leaves it there.
        let told = match cfg!(windows) {
            true => FLAGS & !TRAP,
            false => FLAGS,
        };
        assert_eq!(fault.flags & !RESUME, told, "{fault}");
        // The host's thread is as it was.
        let ended = run(&sample(), &options(), &mut |_| {}).unwrap();
        assert_eq!(ended, Ended::Halted(7));
        return;
    }
    let (status, said) = ended_alone(NAME, CHILD, "1");
    assert!(status.success(), "{status}: {said}");
    assert!(!said.contains("cannot go on"), "{said}");
}

/// A host's code that stops the program itself, as a library does that cannot go on, raises no
/// fault of memory. What it was, where, and who called it is told all the same.
#[cfg(target_os = "linux")]
#[test]
fn nfr5_a_trap_of_the_hosts_code_in_the_kernels_process_is_told_before_it_ends() {
    use std::os::unix::process::ExitStatusExt;
    const CHILD: &str = "DSX_TEST_HOST_TRAP";
    const NAME: &str =
        "nfr5_a_trap_of_the_hosts_code_in_the_kernels_process_is_told_before_it_ends";
    let _alone = alone();
    match std::env::var(CHILD).as_deref() {
        Ok("trap") => {
            let mut output = |_: &[u8]| {
                // SAFETY: the process is to end by it.
                unsafe { std::arch::asm!("int3") };
            };
            let _ = run(&sample(), &options(), &mut output);
            return;
        }
        Ok("step") => {
            let mut output = |_: &[u8]| {
                // The processor stops after the next instruction, as for a debugger.
                // SAFETY: the process is to end by it.
                unsafe {
                    std::arch::asm!("pushfq", "or qword ptr [rsp], 0x100", "popfq", "nop", "nop")
                };
            };
            let _ = run(&sample(), &options(), &mut output);
            return;
        }
        Ok(_) => {
            let mut output = |_: &[u8]| {
                std::process::abort();
            };
            let _ = run(&sample(), &options(), &mut output);
            return;
        }
        Err(_) => {}
    }
    // An instruction that stops the program, one that the processor stops after, and an abort.
    for (how, signal, code, registers) in [
        ("trap", libc::SIGTRAP, "(code 128)", "exception 0x3 "),
        ("step", libc::SIGTRAP, "(code 2)", "exception 0x1 "),
        ("abort", libc::SIGABRT, "(code -6)", "exception "),
    ] {
        let (status, said) = ended_alone(NAME, CHILD, how);
        let line = format!("the kernel's process cannot go on: signal {signal} {code} ");
        assert!(said.contains(&line), "{said}");
        let state = said
            .lines()
            .find(|line| line.starts_with("its registers: flags 0x"))
            .unwrap_or_else(|| panic!("{said}"));
        assert!(state.contains(registers), "{said}");
        assert!(state.contains(", the code before it "), "{said}");
        let flags = state.split(' ').nth(3).unwrap();
        let flags = u64::from_str_radix(&flags[2..], 16).unwrap();
        assert_eq!(flags & 0x100 != 0, how == "step", "{said}");
        let stack = said
            .lines()
            .find(|line| line.starts_with("the places in code on its stack:"))
            .unwrap_or_else(|| panic!("{said}"));
        // The host's code was called by the kernel's.
        assert!(stack.contains(" the program+"), "{said}");
        assert!(stack.contains(" the kernel+"), "{said}");
        assert_eq!(status.signal(), Some(signal), "{said}");
    }
}

/// Windows ends the kernel's process for the use of a handle that is not open, by an exception
/// that is no fault of memory. What it was, where, and who called it is told all the same, on the
/// kernel's threads and on the host's own.
#[cfg(windows)]
#[test]
fn nfr5_an_exception_of_the_hosts_code_in_the_kernels_process_is_told_before_it_ends() {
    use windows_sys::Win32::System::Diagnostics::Debug::RaiseException;
    const CHILD: &str = "DSX_TEST_HOST_EXCEPTION";
    const NAME: &str =
        "nfr5_an_exception_of_the_hosts_code_in_the_kernels_process_is_told_before_it_ends";
    const INVALID_HANDLE: u32 = 0xc000_0008;
    fn raise() {
        // SAFETY: the process is to end by it.
        unsafe { RaiseException(INVALID_HANDLE, 0, 0, std::ptr::null()) };
    }
    let _alone = alone();
    if let Ok(whose) = std::env::var(CHILD) {
        let mut output = |_: &[u8]| match whose.as_str() {
            "kernel" => raise(),
            _ => std::thread::spawn(raise).join().unwrap(),
        };
        let _ = run(&sample(), &options(), &mut output);
        return;
    }
    for whose in ["kernel", "host"] {
        let (status, said) = ended_alone(NAME, CHILD, whose);
        assert!(
            said.contains("the kernel's process cannot go on: exception 0xc0000008 in "),
            "{whose}: {said}"
        );
        let stack = said
            .lines()
            .find(|line| line.starts_with("the places in code on its stack:"))
            .unwrap_or_else(|| panic!("{whose}: {said}"));
        let own = std::env::current_exe().unwrap();
        let own = own.file_name().unwrap().to_string_lossy().into_owned();
        assert!(stack.contains(&format!(" {own}+")), "{whose}: {said}");
        assert_eq!(stack.contains(" the kernel+"), whose == "kernel", "{said}");
        assert_eq!(status.code(), Some(INVALID_HANDLE as i32), "{said}");
    }
}

/// Who follows the end of the program hears of it while a kernel runs too, after the words on
/// where it was: it may wait there for somebody to look at the process.
#[cfg(any(windows, target_os = "linux"))]
#[test]
fn nfr5_who_follows_the_programs_end_hears_of_it_after_the_kernels_process_told_where() {
    const CHILD: &str = "DSX_TEST_HOST_END_HEARD";
    const NAME: &str =
        "nfr5_who_follows_the_programs_end_hears_of_it_after_the_kernels_process_told_where";
    const HEARD: &str = "who follows the end heard of it";
    fn fall() {
        // SAFETY: the process is to end by it.
        unsafe { std::arch::asm!("ud2") };
    }
    let _alone = alone();
    if let Ok(whose) = std::env::var(CHILD) {
        #[cfg(target_os = "linux")]
        dsx_kernel::fault::others_go_to(|_| eprintln!("{HEARD}"));
        #[cfg(windows)]
        {
            use windows_sys::Win32::System::Diagnostics::Debug::{
                SetUnhandledExceptionFilter, EXCEPTION_POINTERS,
            };
            unsafe extern "system" fn hears(_: *const EXCEPTION_POINTERS) -> i32 {
                eprintln!("{HEARD}");
                0
            }
            // SAFETY: the function lives as long as the program.
            unsafe { SetUnhandledExceptionFilter(Some(hears)) };
        }
        let mut output = |_: &[u8]| match whose.as_str() {
            // The kernel called this.
            "kernel" => fall(),
            _ => std::thread::spawn(fall).join().unwrap(),
        };
        let _ = run(&sample(), &options(), &mut output);
        return;
    }
    for whose in ["kernel", "host"] {
        let (status, said) = ended_alone(NAME, CHILD, whose);
        let told = said.find("the kernel's process cannot go on: ");
        let heard = said.find(HEARD);
        assert!(told.is_some() && told < heard, "{whose}: {said}");
        assert_eq!(said.matches(HEARD).count(), 1, "{whose}: {said}");
        assert!(!status.success(), "{whose}: {status}: {said}");
    }
}

/// The words on what a thread's stack holds end with the stack, also where a page that nobody can
/// read is right above it, as one is between the stacks of two threads. Who follows the program's
/// end hears of it then too.
#[cfg(target_os = "linux")]
#[test]
fn nfr5_the_words_on_a_stack_end_at_a_page_nobody_can_read() {
    const CHILD: &str = "DSX_TEST_STACK_END";
    const NAME: &str = "nfr5_the_words_on_a_stack_end_at_a_page_nobody_can_read";
    const HEARD: &str = "who follows the end heard of it";
    /// Longer than a page of the host's.
    const HALF: usize = 64 * 1024;
    let _alone = alone();
    if std::env::var_os(CHILD).is_some() {
        dsx_kernel::fault::others_go_to(|_| eprintln!("{HEARD}"));
        let mut output = |_: &[u8]| {
            // SAFETY: new memory of two halves, of which the second lets nobody in. The process is
            // to end on a stack at the end of the first.
            unsafe {
                let both = libc::mmap(
                    std::ptr::null_mut(),
                    2 * HALF,
                    libc::PROT_READ | libc::PROT_WRITE,
                    libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
                    -1,
                    0,
                );
                assert_ne!(both, libc::MAP_FAILED);
                let top = both.cast::<u8>().add(HALF);
                assert_eq!(libc::mprotect(top.cast(), HALF, libc::PROT_NONE), 0);
                let sp = top.sub(64);
                #[cfg(target_arch = "x86_64")]
                std::arch::asm!("mov rsp, {}", "ud2", in(reg) sp, options(noreturn));
                #[cfg(target_arch = "aarch64")]
                std::arch::asm!("mov sp, {}", "udf #0", in(reg) sp, options(noreturn));
            }
        };
        let _ = run(&sample(), &options(), &mut output);
        return;
    }
    let (status, said) = ended_alone(NAME, CHILD, "1");
    let told = said.find("the places in code on its stack:");
    let heard = said.find(HEARD);
    assert!(told.is_some() && told < heard, "{said}");
    assert_eq!(said.matches(HEARD).count(), 1, "{said}");
    assert!(!status.success(), "{status}: {said}");
}

/// The kernel's process cannot go on after a fault of the host's own code in it, and says what it
/// was before the signal ends it.
#[cfg(unix)]
#[test]
fn nfr5_a_fault_of_the_hosts_code_in_the_kernels_process_is_told_before_it_ends() {
    use std::os::unix::process::ExitStatusExt;
    const CHILD: &str = "DSX_TEST_HOST_FAULT";
    const NOWHERE: usize = 0x1238;
    let _alone = alone();
    if std::env::var_os(CHILD).is_some() {
        let mut output = |_: &[u8]| {
            // SAFETY: nothing is there: the process is to end by it.
            unsafe { std::hint::black_box(NOWHERE as *const u8).read_volatile() };
        };
        let _ = run(&sample(), &options(), &mut output);
        return;
    }
    let ended = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "--nocapture",
            "nfr5_a_fault_of_the_hosts_code_in_the_kernels_process_is_told_before_it_ends",
        ])
        .env(CHILD, "1")
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&ended.stderr);
    assert!(
        said.contains("the kernel's process cannot go on: signal "),
        "{said}"
    );
    assert!(
        said.contains(&format!("for address {NOWHERE:#x}")),
        "{said}"
    );
    let signal = ended.status.signal();
    assert!(
        matches!(signal, Some(libc::SIGSEGV | libc::SIGBUS)),
        "{signal:?}"
    );
}

#[test]
fn fr21_a_halt_is_told_once_with_its_stack_while_the_kernels_memory_is_there() {
    let _alone = alone();
    static TOLD: std::sync::Mutex<Vec<i32>> = std::sync::Mutex::new(Vec::new());
    let telling = Options {
        on_halt: Some(|code, stack| {
            // SAFETY: the stack the kernel halted on, which is still there.
            unsafe { std::ptr::read_volatile((stack & !7) as *const u64) };
            TOLD.lock().unwrap().push(code);
        }),
        ..options()
    };
    assert_eq!(
        run(&sample(), &telling, &mut |_| {}).unwrap(),
        Ended::Halted(7)
    );
    assert_eq!(*TOLD.lock().unwrap(), [7]);
    // The next kernel's halt is none of this one's.
    assert_eq!(
        run(&sample(), &options(), &mut |_| {}).unwrap(),
        Ended::Halted(7)
    );
    assert_eq!(*TOLD.lock().unwrap(), [7]);
}

#[test]
fn nfr5_a_fault_on_one_processor_is_told_at_once_while_another_waits() {
    let _alone = alone();
    // The first processor starts the second at `second` and waits for an interrupt, which the
    // second never sends: its first instruction cannot run. Here the one that is told of the
    // fault wakes the first, which halts.
    #[rustfmt::skip]
    let mut code: Vec<u8> = vec![
        0x53, // push rbx
        0x48, 0x89, 0xfb, // mov rbx, rdi
        0x48, 0x8d, 0x35, 0, 0, 0, 0, // lea rsi, [rip + second]
        0xbf, 1, 0, 0, 0, // mov edi, 1
        0xff, 0x93, low("processor_start"), high("processor_start"), 0, 0, // call [rbx + processor_start]
        0xff, 0x93, low("idle"), high("idle"), 0, 0, // call [rbx + idle]
        0x31, 0xff, // xor edi, edi
        0xff, 0x93, low("halt"), high("halt"), 0, 0, // call [rbx + halt]
        0x0f, 0x0b, // ud2
    ];
    let second = code.len();
    code[7..11].copy_from_slice(&(second as i32 - 11).to_le_bytes());
    code.extend([0x0f, 0x0b]); // ud2

    static TOLD: std::sync::Mutex<Vec<dsx_kernel::fault::Fault>> =
        std::sync::Mutex::new(Vec::new());
    let two = Options {
        processors: 2,
        on_fault: Some(|fault| {
            TOLD.lock().unwrap().push(fault);
            give_input(b"wake");
        }),
        ..options()
    };
    let Ended::Faulted(fault) = run(&image_of(&code), &two, &mut |_| {}).unwrap() else {
        panic!("the kernel faulted");
    };
    assert_eq!(fault.kind, FaultKind::Instruction);
    assert_eq!(fault.at, CODE + second as u64);
    assert_eq!(*TOLD.lock().unwrap(), [fault], "told once");
}

/// The first fault is nearly always the cause of the next, so it is the one that is kept.
#[test]
fn nfr5_the_first_fault_is_kept_when_another_processor_faults_after_it() {
    const CHILD: &str = "DSX_TEST_TWO_FAULTS";
    const NAME: &str = "nfr5_the_first_fault_is_kept_when_another_processor_faults_after_it";
    let _alone = alone();
    // The first processor starts the second at `second` and waits for input. The second's
    // first instruction cannot run, and only who is told of that gives the first its input. The
    // instruction after the first's wait cannot run either. The host may wake the first for
    // something else before, such as memory that runs low or another network: it waits on then.
    const INPUT: u8 = 16;
    #[rustfmt::skip]
    let mut code: Vec<u8> = vec![
        0x53, // push rbx
        0x48, 0x89, 0xfb, // mov rbx, rdi
        0x48, 0x8d, 0x35, 0, 0, 0, 0, // lea rsi, [rip + second]
        0xbf, 1, 0, 0, 0, // mov edi, 1
        0xff, 0x93, low("processor_start"), high("processor_start"), 0, 0, // call [rbx + processor_start]
        0xff, 0x93, low("idle"), high("idle"), 0, 0, // wait: call [rbx + idle]
        0x48, 0x8b, 0x83, low("pending"), high("pending"), 0, 0, // mov rax, [rbx + pending]
        0x31, 0xc9, // xor ecx, ecx
        0x48, 0x87, 0x08, // xchg [rax], rcx
        0xf6, 0xc1, INPUT, // test cl, INPUT
        0x74, 0xe9, // jz wait
        0x0f, 0x0b, // ud2
    ];
    let second = code.len();
    code[7..11].copy_from_slice(&(second as i32 - 11).to_le_bytes());
    code.extend([0x0f, 0x0b]); // ud2
    if std::env::var_os(CHILD).is_some() {
        let two = Options {
            processors: 2,
            on_fault: Some(|_| give_input(b"wake")),
            ..options()
        };
        // Twice: the next kernel's first fault is kept as well.
        for _ in 0..2 {
            let Ended::Faulted(fault) = run(&image_of(&code), &two, &mut |_| {}).unwrap() else {
                panic!("the kernel faulted");
            };
            assert_eq!(fault.at, CODE + second as u64, "the first one's place");
        }
        return;
    }
    let (status, said) = ended_alone(NAME, CHILD, "1");
    assert!(status.success(), "{status}: {said}");
    let line = format!(
        "another fault of the kernel followed, at offset {:#x} of its image",
        CODE + second as u64 - 2
    );
    let told = said.lines().filter(|said| **said == line).count();
    assert_eq!(told, 2, "one line for each kernel: {said}");
}

#[test]
fn nfr5_a_fault_in_code_the_kernel_made_is_reported_too() {
    let _alone = alone();
    // Writes an instruction that cannot run into its memory, maps that page to be run where
    // its own mappings begin, and goes there.
    #[rustfmt::skip]
    let code = [
        0x48, 0x83, 0xec, 0x08, // sub rsp, 8
        0x48, 0x89, 0xfb, // mov rbx, rdi
        0x4c, 0x8b, 0x23, // mov r12, [rbx]: where its memory is
        0x66, 0x41, 0xc7, 0x84, 0x24, 0x40, 0x00, 0x08, 0x00, 0x0f,
        0x0b, // mov word [r12 + 0x80040], ud2
        0x48, 0x8b, 0xbb, low("vmalloc_start"), high("vmalloc_start"), 0, 0, // mov rdi, [rbx + vmalloc_start]
        0xbe, 1, 0, 0, 0, // mov esi, 1
        0xba, 0x00, 0x00, 0x08, 0x00, // mov edx, 0x80000
        0xb9, 5, 0, 0, 0, // mov ecx, 5: to be read and run
        0xff, 0x93, low("kernel_map"), high("kernel_map"), 0, 0, // call [rbx + kernel_map]
        0x48, 0x8b, 0x83, low("vmalloc_start"), high("vmalloc_start"), 0, 0, // mov rax, [rbx + vmalloc_start]
        0x48, 0x83, 0xc0, 0x40, // add rax, 0x40
        0xff, 0xe0, // jmp rax
    ];
    let Ended::Faulted(fault) = run(&image_of(&code), &options(), &mut |_| {}).unwrap() else {
        panic!("the kernel faulted");
    };
    assert_eq!(
        (fault.kind, fault.at, fault.made),
        (FaultKind::Instruction, 0x40, true)
    );
}

#[test]
fn nfr5_a_kernel_goes_on_after_a_touch_it_said_may_fail() {
    let _alone = alone();
    #[rustfmt::skip]
    let code = [
        0x53, // push rbx
        0x48, 0x89, 0xfb, // mov rbx, rdi
        0x48, 0x8d, 0x3d, 20, 0, 0, 0, // lea rdi, [rip + touch]
        0x48, 0x8d, 0x35, 20, 0, 0, 0, // lea rsi, [rip + after]
        0x48, 0x8d, 0x15, 24, 0, 0, 0, // lea rdx, [rip + failed]
        0xff, 0x93, low("fault_continue"), high("fault_continue"), 0, 0, // call [rbx + fault_continue]
        0x8b, 0x04, 0x25, 0x00, 0x10, 0x00, 0x00, // touch: mov eax, [0x1000]
        0xbf, 98, 0, 0, 0, // after: mov edi, 98
        0xff, 0x93, low("halt"), high("halt"), 0, 0, // call [rbx + halt]
        0xbf, 8, 0, 0, 0, // failed: mov edi, 8
        0xff, 0x93, low("halt"), high("halt"), 0, 0, // call [rbx + halt]
        0x0f, 0x0b, // ud2
    ];
    let ended = run(&image_of(&code), &options(), &mut |_| {}).unwrap();
    assert_eq!(ended, Ended::Halted(8));

    // The same touch outside of what the kernel named is a fault, also in the next kernel.
    let mut outside = code;
    outside[14] = 13; // `after` is `touch` itself: the stretch is empty
    for code in [&outside[..], &code[31..]] {
        let Ended::Faulted(fault) = run(&image_of(code), &options(), &mut |_| {}).unwrap() else {
            panic!("the kernel faulted");
        };
        assert_eq!(fault.kind, FaultKind::Access);
    }
}

/// Room after the code for a stack of the image's own.
const OWN_STACK: usize = 65536;

/// The host writes what it knows of a touch on the stack the touch was made on. A kernel that
/// went on when that was longer than the stack would have lost what is below it.
#[cfg(windows)]
#[test]
fn nfr5_a_kernel_does_not_go_on_when_the_hosts_report_went_past_its_stack() {
    let _alone = alone();
    let ended = |stack: [u8; 2]| {
        #[rustfmt::skip]
        let mut code = vec![
            0x48, 0x89, 0xfb, // mov rbx, rdi
            0x48, 0x8b, 0x23, // mov rsp, [rbx]: where its memory is
            0x48, 0x81, 0xc4, stack[0], stack[1], 0, 0, // add rsp, stack
            0x48, 0x8d, 0x3d, 20, 0, 0, 0, // lea rdi, [rip + touch]
            0x48, 0x8d, 0x35, 20, 0, 0, 0, // lea rsi, [rip + after]
            0x48, 0x8d, 0x15, 24, 0, 0, 0, // lea rdx, [rip + failed]
            0xff, 0x93, low("fault_continue"), high("fault_continue"), 0, 0, // call [rbx + fault_continue]
            0x8b, 0x04, 0x25, 0x00, 0x10, 0x00, 0x00, // touch: mov eax, [0x1000]
            0xbf, 98, 0, 0, 0, // after: mov edi, 98
            0xff, 0x93, low("halt"), high("halt"), 0, 0, // call [rbx + halt]
            0xbf, 8, 0, 0, 0, // failed: mov edi, 8
            0xff, 0x93, low("halt"), high("halt"), 0, 0, // call [rbx + halt]
            0x0f, 0x0b, // ud2
        ];
        code.resize(OWN_STACK, 0);
        run(&image_of(&code), &options(), &mut |_| {}).unwrap()
    };
    // 2 KiB above the end of a stack, which is less than any report takes, and all 16 above it.
    let Ended::Faulted(fault) = ended([0x00, 0x88]) else {
        panic!("the kernel went on");
    };
    assert_eq!(fault.kind, FaultKind::Stack);
    assert_eq!(ended([0xf0, 0xbf]), Ended::Halted(8));
}

/// A kernel that writes to an address of its mappings that has nothing, on a stack of its own `stack`
/// bytes into its memory. It says where it brings such an address when it is `asked`, and takes interrupts
/// when they are `on`. Its entry looks at what the host gives it, has the instruction write into the
/// kernel's memory instead, and goes back as from an interrupt. The kernel halts with [`BROUGHT`] when the
/// instruction ran again and all else is as it was, and with 3 when the entry was given something else.
fn touches(asked: bool, on: bool, stack: u16) -> Vec<u8> {
    /// Where the last word of the stack that says whether its processor takes interrupts is.
    const ON: [u8; 2] = 0xbff0_u16.to_le_bytes();
    let stack = stack.to_le_bytes();
    let start = [low("vmalloc_start"), high("vmalloc_start")];
    #[rustfmt::skip]
    let mut entry = vec![
        // Each `jne` goes to the end, which is written behind it below.
        0x48, 0x39, 0xe7, 0x75, 0, // cmp rdi, rsp
        0x48, 0x2b, 0xb3, start[0], start[1], 0, 0, // sub rsi, [rbx + vmalloc_start]
        0x48, 0x81, 0xfe, 0x00, 0x10, 0, 0, 0x75, 0, // cmp rsi, 0x1000
        0x48, 0x83, 0xfa, 1, 0x75, 0, // cmp rdx, 1
        0x48, 0x8b, 0x03, // mov rax, [rbx]
        0x48, 0x83, 0xb8, ON[0], ON[1], 0, 0, 0, 0x75, 0, // cmp qword [rax + on], 0
        0x48, 0xc7, 0x80, ON[0], ON[1], 0, 0, 1, 0, 0, 0, // mov qword [rax + on], 1
        0x48, 0x05, 0x00, 0xc0, 0, 0, // add rax, 0xc000
        0x48, 0x89, 0xc6, // mov rsi, rax: where the instruction writes now
        0x48, 0x8b, 0x44, 0x24, 0x50, // mov rax, [rsp + ax]
        0x48, 0x8b, 0x4c, 0x24, 0x58, // mov rcx, [rsp + cx]
        0x48, 0x8b, 0x54, 0x24, 0x60, // mov rdx, [rsp + dx]
        0x48, 0x8b, 0x7c, 0x24, 0x70, // mov rdi, [rsp + di]
        0x4c, 0x8b, 0x44, 0x24, 0x48, // mov r8, [rsp + r8]
        0x4c, 0x8b, 0x4c, 0x24, 0x40, // mov r9, [rsp + r9]
        0x4c, 0x8b, 0x54, 0x24, 0x38, // mov r10, [rsp + r10]
        0x4c, 0x8b, 0x5c, 0x24, 0x30, // mov r11, [rsp + r11]
        0x48, 0x8b, 0xa4, 0x24, 0x98, 0, 0, 0, // mov rsp, [rsp + sp]
        0x48, 0x8d, 0x64, 0x24, 0xf0, // lea rsp, [rsp - 16]
        0x9d, // popfq
        0xc3, // ret
    ];
    let end = entry.len();
    for at in [4, 20, 26, 39] {
        assert_eq!(entry[at - 1..=at], [0x75, 0]);
        entry[at] = (end - at - 1) as u8;
    }
    #[rustfmt::skip]
    let wrong = [
        0xbf, 3, 0, 0, 0, // mov edi, 3
        0xff, 0x93, low("halt"), high("halt"), 0, 0, // call [rbx + halt]
        0x0f, 0x0b, // ud2
    ];
    entry.extend(wrong);

    #[rustfmt::skip]
    let mut code = vec![
        0x48, 0x83, 0xec, 0x08, // sub rsp, 8
        0x48, 0x89, 0xfb, // mov rbx, rdi
    ];
    if asked {
        #[rustfmt::skip]
        let says = [
            0x48, 0x8d, 0x3d, AFTER, 0, 0, 0, // lea rdi, [rip + entry]
            0xff, 0x93, low("fault_entry"), high("fault_entry"), 0, 0, // call [rbx + fault_entry]
        ];
        code.extend(says);
    }
    #[rustfmt::skip]
    let main = [
        0x48, 0x8b, 0x03, // mov rax, [rbx]: where its memory is
        0x48, 0xc7, 0x80, ON[0], ON[1], 0, 0, u8::from(on), 0, 0, 0, // mov qword [rax + on], on
        0x48, 0x8d, 0xa0, stack[0], stack[1], 0, 0, // lea rsp, [rax + stack]
        0x48, 0x8b, 0xb3, start[0], start[1], 0, 0, // mov rsi, [rbx + vmalloc_start]
        0xb8, 0x00, 1, 0, 0, // mov eax, 0x100
        0xb9, 0x01, 0, 0, 0, // mov ecx, 0x1
        0xba, 0x02, 0, 0, 0, // mov edx, 0x2
        0xbf, 0x04, 0, 0, 0, // mov edi, 0x4
        0x41, 0xb8, 0x08, 0, 0, 0, // mov r8d, 0x8
        0x41, 0xb9, 0x10, 0, 0, 0, // mov r9d, 0x10
        0x41, 0xba, 0x20, 0, 0, 0, // mov r10d, 0x20
        0x41, 0xbb, 0x40, 0, 0, 0, // mov r11d, 0x40
        0xfd, // std
        0x89, 0x8e, 0x00, 0x10, 0, 0, // mov [rsi + 0x1000], ecx
        0x01, 0xc7, // add edi, eax
        0x01, 0xcf, // add edi, ecx
        0x01, 0xd7, // add edi, edx
        0x44, 0x01, 0xc7, // add edi, r8d
        0x44, 0x01, 0xcf, // add edi, r9d
        0x44, 0x01, 0xd7, // add edi, r10d
        0x44, 0x01, 0xdf, // add edi, r11d
        0x9c, // pushfq
        0x58, // pop rax
        0xfc, // cld
        0x25, 0x00, 0x04, 0, 0, // and eax, 0x400: the direction flag
        0x01, 0xc7, // add edi, eax
        0xc1, 0xa6, 0x00, 0x10, 0, 0, 9, // shl dword [rsi + 0x1000], 9
        0x03, 0xbe, 0x00, 0x10, 0, 0, // add edi, [rsi + 0x1000]
        0xff, 0x93, low("halt"), high("halt"), 0, 0, // call [rbx + halt]
        0x0f, 0x0b, // ud2
    ];
    /// From behind the instruction that names the entry to the entry.
    const AFTER: u8 = 134;
    assert_eq!(main.len() + 6, usize::from(AFTER));
    code.extend(main);
    code.extend(entry);
    code.resize(OWN_STACK, 0);
    image_of(&code)
}

/// The registers' values, the direction flag, and what was written, each in bits of its own.
const BROUGHT: i32 = 0x17f + 0x400 + 0x200;

#[test]
fn nfr5_a_kernel_brings_what_its_touch_found_missing_and_the_touch_is_done_again() {
    let _alone = alone();
    // What the host writes on the stack itself differs from one processor to the next (Windows, all of
    // its registers), so how deep a touch may be is looked for: from there on up each one goes on.
    let mut deepest = None;
    for stack in (0x8000_u16 + 1024..0xbf00).step_by(1024) {
        let ended = run(&touches(true, true, stack), &options(), &mut |_| {}).unwrap();
        match ended {
            Ended::Halted(BROUGHT) => {
                deepest.get_or_insert(stack - 0x8000);
            }
            Ended::Faulted(fault) if fault.kind == FaultKind::Stack => {
                assert_eq!(
                    deepest, None,
                    "a deeper touch went on, and not one at {stack:#x}"
                );
            }
            other => panic!("{other:?} for a stack pointer at {stack:#x}"),
        }
    }
    let deepest = deepest.expect("one goes on");
    println!("a touch goes on with {deepest} bytes of its stack free");
    // The handler of a signal has a stack of its own, and the record is all the kernel's one has to hold.
    #[cfg(not(windows))]
    let wanted = 1 << 10;
    // Windows writes the context of 1232 bytes, a few words, and the registers as `xsave` lays them out,
    // which is all that differs from one processor to the next: 832 bytes with AVX, 2.6 KiB with AVX-512,
    // and 11 KiB with AMX. What takes the report has 4 KiB, with the step of 1 KiB above.
    #[cfg(windows)]
    let wanted = {
        let registers = std::arch::x86_64::__cpuid_count(0xd, 0).ebx as u16;
        println!("the processor's registers take {registers} bytes");
        1232 + 32 + registers + (4 << 10)
    };
    assert!(deepest <= wanted, "{deepest} bytes are too many");
}

/// The host copies for a kernel whose stack may be too short for a report. What is not there is no fault
/// then: there is nothing to write on the stack at all.
#[cfg(windows)]
#[test]
fn nfr5_the_host_copies_what_may_not_be_there_without_a_fault() {
    let _alone = alone();
    #[rustfmt::skip]
    let code = [
        0x48, 0x83, 0xec, 0x08, // sub rsp, 8
        0x48, 0x89, 0xfb, // mov rbx, rdi
        0x48, 0x8b, 0x3b, // mov rdi, [rbx]: where its memory is
        0x48, 0x8d, 0xbf, 0x00, 0xc0, 0, 0, // lea rdi, [rdi + 0xc000]
        0xbe, 0x00, 0x10, 0, 0, // mov esi, 0x1000
        0xba, 0x08, 0, 0, 0, // mov edx, 8
        0xff, 0x93, low("memory_try"), high("memory_try"), 0, 0, // call [rbx + memory_try]
        0x41, 0x89, 0xc4, // mov r12d, eax
        0x48, 0x8b, 0x3b, // mov rdi, [rbx]
        0x48, 0x8d, 0xbf, 0x00, 0xc0, 0, 0, // lea rdi, [rdi + 0xc000]
        0x48, 0x89, 0xde, // mov rsi, rbx: the table's first word
        0xba, 0x08, 0, 0, 0, // mov edx, 8
        0xff, 0x93, low("memory_try"), high("memory_try"), 0, 0, // call [rbx + memory_try]
        0x41, 0x8d, 0x3c, 0x44, // lea edi, [r12 + rax * 2]
        0x48, 0x8b, 0x0b, // mov rcx, [rbx]
        0x48, 0x2b, 0x89, 0x00, 0xc0, 0, 0, // sub rcx, [rcx + 0xc000]: 0 when it was copied
        0x01, 0xcf, // add edi, ecx
        0xff, 0x93, low("halt"), high("halt"), 0, 0, // call [rbx + halt]
        0x0f, 0x0b, // ud2
    ];
    let ended = run(&image_of(&code), &options(), &mut |_| {}).unwrap();
    assert_eq!(ended, Ended::Halted(2));
}

#[test]
fn nfr5_a_touch_that_no_entry_is_for_ends_the_kernel_as_before() {
    let _alone = alone();
    // One that named no entry, and one whose processor takes no interrupts.
    for (asked, on) in [(false, true), (true, false)] {
        let ended = run(&touches(asked, on, 0xbf00), &options(), &mut |_| {}).unwrap();
        let Ended::Faulted(fault) = ended else {
            panic!("the kernel went on: {ended:?}");
        };
        assert_eq!(fault.kind, FaultKind::Access);
        // The memory begins at a multiple of what the host maps in: 64 KiB on Windows, a page on Linux.
        let unit = if cfg!(windows) { 0x1_0000 } else { 0x1000 };
        assert_eq!(
            fault.address.map(|address| address % unit),
            Some(0x1000 % unit)
        );
    }
}

/// The record goes on the stack the touch was made on, or nowhere.
#[cfg(target_os = "linux")]
#[test]
fn nfr5_a_touch_goes_on_down_to_where_the_record_just_fits() {
    let _alone = alone();
    // The address, the flags and 21 registers, which begin at a multiple of 16 bytes.
    let ended = |free: u16| {
        let image = touches(true, true, 0x8000 + free);
        run(&image, &options(), &mut |_| {}).unwrap()
    };
    assert_eq!(ended(184 + 8), Ended::Halted(BROUGHT));
    let Ended::Faulted(fault) = ended(184 - 8) else {
        panic!("the kernel went on");
    };
    assert_eq!(fault.kind, FaultKind::Stack);
}

/// What a kernel allocates it has made ready, and its touch then is no fault at all.
#[cfg(windows)]
#[test]
fn nfr1_the_kernel_has_memory_made_ready_and_sees_that_it_is() {
    let _alone = alone();
    // Looks at the bit of the part at 0x80000 of its memory, has a page there made ready, and
    // halts with the bit after, and the bit before in the next byte.
    #[rustfmt::skip]
    let code = [
        0x48, 0x83, 0xec, 0x08, // sub rsp, 8
        0x48, 0x89, 0xfb, // mov rbx, rdi
        0x4c, 0x8b, 0xa3, low("memory_ready"), high("memory_ready"), 0, 0, // mov r12, [rbx + memory_ready]
        0x45, 0x0f, 0xb6, 0x6c, 0x24, 1, // movzx r13d, byte [r12 + 1]: parts 8 to 15
        0xbf, 0x00, 0x00, 0x08, 0x00, // mov edi, 0x80000
        0xbe, 0x00, 0x10, 0x00, 0x00, // mov esi, 0x1000
        0xff, 0x93, low("memory_commit"), high("memory_commit"), 0, 0, // call [rbx + memory_commit]
        0x41, 0x0f, 0xb6, 0x7c, 0x24, 1, // movzx edi, byte [r12 + 1]
        0x41, 0xc1, 0xe5, 8, // shl r13d, 8
        0x44, 0x09, 0xef, // or edi, r13d
        0xff, 0x93, low("halt"), high("halt"), 0, 0, // call [rbx + halt]
        0x0f, 0x0b, // ud2
    ];
    let ended = run(&image_of(&code), &options(), &mut |_| {}).unwrap();
    assert_eq!(ended, Ended::Halted(1));
}

/// A kernel that was refused memory asks whether the host has some now, and says which program it
/// ended for it.
#[test]
fn nfr2_the_kernel_asks_for_room_and_says_what_it_ended() {
    let _alone = alone();
    // Says that it ended the program "app" (process 5, oom_score_adj 900), asks for room for a page,
    // and halts with the answer.
    #[rustfmt::skip]
    let code = [
        0x48, 0x83, 0xec, 0x08, // sub rsp, 8
        0x48, 0x89, 0xfb, // mov rbx, rdi
        0xbf, 0x05, 0x00, 0x00, 0x00, // mov edi, 5
        0xbe, 0x84, 0x03, 0x00, 0x00, // mov esi, 900
        0x48, 0x8d, 0x15, 0x1e, 0x00, 0x00, 0x00, // lea rdx, [rip + 30]: the name
        0xb9, 0x03, 0x00, 0x00, 0x00, // mov ecx, 3
        0xff, 0x93, low("memory_ended"), high("memory_ended"), 0, 0, // call [rbx + memory_ended]
        0xbf, 0x00, 0x10, 0x00, 0x00, // mov edi, 0x1000
        0xff, 0x93, low("memory_room"), high("memory_room"), 0, 0, // call [rbx + memory_room]
        0x89, 0xc7, // mov edi, eax
        0xff, 0x93, low("halt"), high("halt"), 0, 0, // call [rbx + halt]
        b'a', b'p', b'p',
    ];
    let ended = run(&image_of(&code), &options(), &mut |_| {}).unwrap();
    assert_eq!(ended, Ended::Halted(1));
}

#[test]
fn fr48_a_kernel_on_a_stack_of_its_own_calls_the_host_and_is_left_from_there() {
    let _alone = alone();
    // Moves to a stack inside its own image, as the kernel does for its first task, and
    // halts with 9 from there.
    #[rustfmt::skip]
    let mut code = vec![
        0x48, 0x89, 0xfb, // mov rbx, rdi
        0x48, 0x8d, 0x25, 0xde, 0xff, 0x00, 0x00, // lea rsp, [rip + 65502]: 16 bytes aligned
        0xbf, 0x09, 0x00, 0x00, 0x00, // mov edi, 9
        0xff, 0x93, low("halt"), high("halt"), 0, 0, // call [rbx + halt]
        0x0f, 0x0b, // ud2
    ];
    code.resize(OWN_STACK, 0);
    for _ in 0..2 {
        let ended = run(&image_of(&code), &options(), &mut |_| {}).unwrap();
        assert_eq!(ended, Ended::Halted(9));
    }
}

#[test]
fn nfr5_a_fault_on_a_stack_of_the_kernels_own_is_still_reported() {
    let _alone = alone();
    let mut code = vec![
        0x48, 0x8d, 0x25, 0xe9, 0xff, 0x00, 0x00, // lea rsp, [rip + 65513]
        0x0f, 0x0b, // ud2
    ];
    code.resize(OWN_STACK, 0);
    let Ended::Faulted(fault) = run(&image_of(&code), &options(), &mut |_| {}).unwrap() else {
        panic!("the kernel faulted");
    };
    assert_eq!(fault.kind, FaultKind::Instruction);
    assert_eq!(fault.at, CODE + 7);

    // And the host's thread is as it was.
    let ended = run(&sample(), &options(), &mut |_| {}).unwrap();
    assert_eq!(ended, Ended::Halted(7));
}

#[test]
fn nfr1_memory_the_kernel_frees_goes_back_to_the_host() {
    let _alone = alone();
    // Writes 8 at 0x80000 of its memory and at 0x90000, frees 64 KiB from the first, and halts
    // with the answer, 1, and what it then reads at both: 1 + 0 + 8.
    #[rustfmt::skip]
    let code = [
        0x48, 0x83, 0xec, 0x08, // sub rsp, 8
        0x48, 0x89, 0xfb, // mov rbx, rdi
        0x4c, 0x8b, 0x23, // mov r12, [rbx]: where its memory is
        0x41, 0xc6, 0x84, 0x24, 0x00, 0x00, 0x08, 0x00, 8, // mov byte [r12 + 0x80000], 8
        0x41, 0xc6, 0x84, 0x24, 0x00, 0x00, 0x09, 0x00, 8, // mov byte [r12 + 0x90000], 8
        0xbf, 0x00, 0x00, 0x08, 0x00, // mov edi, 0x80000
        0xbe, 0x00, 0x00, 0x01, 0x00, // mov esi, 0x10000
        0xff, 0x93, low("memory_free"), high("memory_free"), 0, 0, // call [rbx + memory_free]
        0x41, 0x02, 0x84, 0x24, 0x00, 0x00, 0x08, 0x00, // add al, [r12 + 0x80000]
        0x41, 0x02, 0x84, 0x24, 0x00, 0x00, 0x09, 0x00, // add al, [r12 + 0x90000]
        0x0f, 0xb6, 0xf8, // movzx edi, al
        0xff, 0x93, low("halt"), high("halt"), 0, 0, // call [rbx + halt]
        0x0f, 0x0b, // ud2
    ];
    let ended = run(&image_of(&code), &options(), &mut |_| {}).unwrap();
    assert_eq!(ended, Ended::Halted(9));
}

#[test]
fn nfr1_pages_the_kernel_goes_on_using_lose_what_is_in_them() {
    let _alone = alone();
    // Writes 8 at 0x80000 of its memory and at 0x84000, has the host take the 16 KiB from the
    // first, and halts with the answer, 1, and what it then reads at both: 1 + 0 + 8.
    #[rustfmt::skip]
    let code = [
        0x48, 0x83, 0xec, 0x08, // sub rsp, 8
        0x48, 0x89, 0xfb, // mov rbx, rdi
        0x4c, 0x8b, 0x23, // mov r12, [rbx]: where its memory is
        0x41, 0xc6, 0x84, 0x24, 0x00, 0x00, 0x08, 0x00, 8, // mov byte [r12 + 0x80000], 8
        0x41, 0xc6, 0x84, 0x24, 0x00, 0x40, 0x08, 0x00, 8, // mov byte [r12 + 0x84000], 8
        0xbf, 0x00, 0x00, 0x08, 0x00, // mov edi, 0x80000
        0xbe, 0x00, 0x40, 0x00, 0x00, // mov esi, 0x4000
        0xff, 0x93, low("memory_empty"), high("memory_empty"), 0, 0, // call [rbx + memory_empty]
        0x41, 0x02, 0x84, 0x24, 0x00, 0x00, 0x08, 0x00, // add al, [r12 + 0x80000]
        0x41, 0x02, 0x84, 0x24, 0x00, 0x40, 0x08, 0x00, // add al, [r12 + 0x84000]
        0x0f, 0xb6, 0xf8, // movzx edi, al
        0xff, 0x93, low("halt"), high("halt"), 0, 0, // call [rbx + halt]
        0x0f, 0x0b, // ud2
    ];
    let ended = run(&image_of(&code), &options(), &mut |_| {}).unwrap();
    assert_eq!(ended, Ended::Halted(9));
}

#[test]
fn nfr1_memory_at_the_kernels_own_addresses_is_there_when_it_asks_and_goes_back() {
    let _alone = alone();
    // Has half of where its own mappings go be memory of the host's, has the page at 0x1000 in it
    // be there, writes 8 to it, gives it back, and without asking again reads it, clears it and
    // writes 2 to it. It halts with the answer of each of the three calls, a bit each from the
    // first on, and with what it reads in the 4 bits below them. When one of the first two is
    // refused it halts with the answers so far, before it writes where nothing is.
    #[rustfmt::skip]
    let code = [
        0x48, 0x83, 0xec, 0x08, // sub rsp, 8
        0x48, 0x89, 0xfb, // mov rbx, rdi
        0x4c, 0x8b, 0xab, low("vmalloc_start"), high("vmalloc_start"), 0, 0, // mov r13, [rbx + vmalloc_start]
        0x45, 0x31, 0xf6, // xor r14d, r14d
        0x4c, 0x89, 0xef, // mov rdi, r13
        0xbe, 0x00, 0x00, 0x08, 0x00, // mov esi, 0x80000
        0xff, 0x93, low("kernel_own"), high("kernel_own"), 0, 0, // call [rbx + kernel_own]
        0x46, 0x8d, 0x34, 0x70, // lea r14d, [rax + r14 * 2]
        0x49, 0x81, 0xc5, 0x00, 0x10, 0x00, 0x00, // add r13, 0x1000
        0x4c, 0x89, 0xef, // mov rdi, r13
        0xbe, 0x00, 0x10, 0x00, 0x00, // mov esi, 0x1000
        0xff, 0x93, low("kernel_commit"), high("kernel_commit"), 0, 0, // call [rbx + kernel_commit]
        0x46, 0x8d, 0x34, 0x70, // lea r14d, [rax + r14 * 2]
        0x41, 0x83, 0xfe, 3, // cmp r14d, 3
        0x75, 41, // jne to the halt
        0x41, 0xc6, 0x45, 0x00, 8, // mov byte [r13], 8
        0x4c, 0x89, 0xef, // mov rdi, r13
        0xbe, 0x00, 0x10, 0x00, 0x00, // mov esi, 0x1000
        0xff, 0x93, low("kernel_free"), high("kernel_free"), 0, 0, // call [rbx + kernel_free]
        0x46, 0x8d, 0x34, 0x70, // lea r14d, [rax + r14 * 2]
        0x41, 0x80, 0x65, 0x00, 0x00, // and byte [r13], 0
        0x41, 0x80, 0x4d, 0x00, 2, // or byte [r13], 2
        0x41, 0xc1, 0xe6, 4, // shl r14d, 4
        0x45, 0x0a, 0x75, 0x00, // or r14b, [r13]
        0x44, 0x89, 0xf7, // mov edi, r14d
        0xff, 0x93, low("halt"), high("halt"), 0, 0, // call [rbx + halt]
        0x0f, 0x0b, // ud2
    ];
    // Also where that memory is in pieces that other processes can be given.
    for inside in [false, true] {
        let host = OneCall {
            inside,
            has_place: inside,
            ..OneCall::default()
        };
        let ended = run_with(image_of(&code), options(), &mut |_| {}, &host).unwrap();
        assert_eq!(ended, Ended::Halted(0b111 << 4 | 2), "inside: {inside}");
    }
}

#[test]
fn nfr1_the_host_writes_to_memory_the_kernel_has_not_touched() {
    let _alone = alone();
    // Has the host fill 256 KiB at 0x40000 of its memory with random bytes, which nobody has
    // touched, and halts with 1 if the host did and the last 8 are not zeros.
    #[rustfmt::skip]
    let code = [
        0x48, 0x83, 0xec, 0x08, // sub rsp, 8
        0x48, 0x89, 0xfb, // mov rbx, rdi
        0x4c, 0x8b, 0x23, // mov r12, [rbx]: where its memory is
        0x49, 0x8d, 0xbc, 0x24, 0x00, 0x00, 0x04, 0x00, // lea rdi, [r12 + 0x40000]
        0xbe, 0x00, 0x80, 0x00, 0x00, // mov esi, 0x8000
        0xff, 0x93, low("random"), high("random"), 0, 0, // call [rbx + random]
        0x31, 0xff, // xor edi, edi
        0x49, 0x83, 0xbc, 0x24, 0xf8, 0xff, 0x07, 0x00, 0x00, // cmp qword [r12 + 0x7fff8], 0
        0x40, 0x0f, 0x95, 0xc7, // setne dil
        0x21, 0xc7, // and edi, eax
        0xff, 0x93, low("halt"), high("halt"), 0, 0, // call [rbx + halt]
        0x0f, 0x0b, // ud2
    ];
    let ended = run(&image_of(&code), &options(), &mut |_| {}).unwrap();
    assert_eq!(ended, Ended::Halted(1));
}

#[test]
fn fr48_the_kernels_random_numbers_begin_with_the_hosts() {
    let _alone = alone();
    // Asks for two words on its stack, and halts with 1 if it got them and they differ from
    // each other and from what was there.
    #[rustfmt::skip]
    let code = [
        0x48, 0x83, 0xec, 0x18, // sub rsp, 24
        0x48, 0x89, 0xfb, // mov rbx, rdi
        0x48, 0xc7, 0x04, 0x24, 0x00, 0x00, 0x00, 0x00, // mov qword [rsp], 0
        0x48, 0xc7, 0x44, 0x24, 0x08, 0x00, 0x00, 0x00, 0x00, // mov qword [rsp + 8], 0
        0x48, 0x89, 0xe7, // mov rdi, rsp
        0xbe, 0x02, 0x00, 0x00, 0x00, // mov esi, 2
        0xff, 0x93, low("random"), high("random"), 0, 0, // call [rbx + random]
        0x31, 0xff, // xor edi, edi
        0x48, 0x8b, 0x0c, 0x24, // mov rcx, [rsp]
        0x48, 0x85, 0xc9, // test rcx, rcx
        0x74, 0x09, // jz out
        0x48, 0x3b, 0x4c, 0x24, 0x08, // cmp rcx, [rsp + 8]
        0x74, 0x02, // jz out
        0x89, 0xc7, // mov edi, eax
        0xff, 0x93, low("halt"), high("halt"), 0, 0, // out: call [rbx + halt]
        0x0f, 0x0b, // ud2
    ];
    let ended = run(&image_of(&code), &options(), &mut |_| {}).unwrap();
    assert_eq!(ended, Ended::Halted(1));
}

#[test]
fn fr48_the_kernel_finds_the_guests_first_files_in_its_memory() {
    let _alone = alone();
    // Prints the bytes the table says are the first files, and halts with 7.
    #[rustfmt::skip]
    let code = [
        0x53, // push rbx
        0x48, 0x89, 0xfb, // mov rbx, rdi
        0x48, 0x8b, 0x3b, // mov rdi, [rbx]: where the kernel's memory is
        0x48, 0x03, 0xbb, low("first_files"), high("first_files"), 0, 0, // add rdi, [rbx + first_files]
        0x48, 0x8b, 0xb3, low("first_files_size"), high("first_files_size"), 0, 0, // mov rsi, [rbx + first_files_size]
        0xff, 0x93, low("print"), high("print"), 0, 0, // call [rbx + print]
        0xbf, 0x07, 0x00, 0x00, 0x00, // mov edi, 7
        0xff, 0x93, low("halt"), high("halt"), 0, 0, // call [rbx + halt]
        0x0f, 0x0b, // ud2
    ];
    // More than a page, and not a whole number of them.
    let files: Vec<u8> = (0..5000u32).map(|at| (at % 251) as u8).collect();
    let options = Options {
        first_files: files.clone(),
        links: Vec::new(),
        ..options()
    };
    let mut printed = Vec::new();
    let ended = run(&image_of(&code), &options, &mut |text| {
        printed.extend_from_slice(text)
    });
    assert_eq!(ended.unwrap(), Ended::Halted(7));
    assert!(printed == files, "the files are in the kernel's memory");
}

#[test]
fn nfr1_the_kernel_has_all_its_memory_from_the_start() {
    let _alone = alone();
    // Prints the table's word that says where the first files are, and halts with 7.
    #[rustfmt::skip]
    let code = [
        0x53, // push rbx
        0x48, 0x89, 0xfb, // mov rbx, rdi
        0x48, 0x8d, 0xbb, low("first_files"), high("first_files"), 0, 0, // lea rdi, [rbx + first_files]
        0xbe, 0x08, 0x00, 0x00, 0x00, // mov esi, 8
        0xff, 0x93, low("print"), high("print"), 0, 0, // call [rbx + print]
        0xbf, 0x07, 0x00, 0x00, 0x00, // mov edi, 7
        0xff, 0x93, low("halt"), high("halt"), 0, 0, // call [rbx + halt]
        0x0f, 0x0b, // ud2
    ];
    // It takes up no part of its memory later: the first files are at the end of all of it.
    for (memory, end) in [(4usize << 30, 4u64 << 30), (1 << 29, 1 << 29)] {
        let options = Options {
            memory,
            first_files: vec![1; 5000],
            links: Vec::new(),
            ..options()
        };
        let mut printed = Vec::new();
        let ended = run(&image_of(&code), &options, &mut |text| {
            printed.extend_from_slice(text)
        });
        assert_eq!(ended.unwrap(), Ended::Halted(7));
        assert_eq!(printed, (end - 8192).to_le_bytes());
    }
}

#[test]
fn nfr1_a_running_kernel_keeps_no_copy_of_the_files_it_started_from() {
    let _alone = alone();
    const LARGE: usize = 4 << 20;
    let before = TAKEN.load(Ordering::Relaxed);
    let mut file = sample();
    // As the symbols at the end of a kernel's file: read with it, and not part of the kernel.
    file.resize(LARGE, 0);
    let options = Options {
        memory: 16 << 20,
        first_files: vec![1; LARGE],
        ..options()
    };
    let mut while_it_ran = None;
    let ended = run_with(
        file,
        options,
        &mut |_| while_it_ran = Some(TAKEN.load(Ordering::Relaxed)),
        &Recorded::new(),
    );
    assert_eq!(ended.unwrap(), Ended::Halted(7));
    let kept = while_it_ran.unwrap().saturating_sub(before);
    assert!(
        kept < LARGE / 2,
        "{kept} bytes are kept while the kernel runs"
    );
}

/// Opens an address space, maps two pages at 0x400000 from 0x3000 to read and write, unmaps
/// the second, closes the space if `close`, and halts with the space's number.
fn space_user(close: bool) -> Vec<u8> {
    #[rustfmt::skip]
    let mut code = vec![
        0x48, 0x83, 0xec, 0x08, // sub rsp, 8
        0x48, 0x89, 0xfb, // mov rbx, rdi
        0xff, 0x93, low("space_open"), high("space_open"), 0, 0, // call [rbx + space_open]
        0x49, 0x89, 0xc4, // mov r12, rax
        0x4c, 0x89, 0xe7, // mov rdi, r12
        0xbe, 0x00, 0x00, 0x40, 0x00, // mov esi, 0x400000
        0xba, 0x02, 0x00, 0x00, 0x00, // mov edx, 2
        0xb9, 0x00, 0x30, 0x00, 0x00, // mov ecx, 0x3000
        0x41, 0xb8, 0x03, 0x00, 0x00, 0x00, // mov r8d, 3
        0xff, 0x93, low("space_map"), high("space_map"), 0, 0, // call [rbx + space_map]
        0x4c, 0x89, 0xe7, // mov rdi, r12
        0xbe, 0x00, 0x10, 0x40, 0x00, // mov esi, 0x401000
        0xba, 0x01, 0x00, 0x00, 0x00, // mov edx, 1
        0xff, 0x93, low("space_unmap"), high("space_unmap"), 0, 0, // call [rbx + space_unmap]
    ];
    if close {
        #[rustfmt::skip]
        code.extend([
            0x4c, 0x89, 0xe7, // mov rdi, r12
            0xff, 0x93, low("space_close"), high("space_close"), 0, 0, // call [rbx + space_close]
        ]);
    }
    #[rustfmt::skip]
    code.extend([
        0x44, 0x89, 0xe7, // mov edi, r12d
        0xff, 0x93, low("halt"), high("halt"), 0, 0, // call [rbx + halt]
        0x0f, 0x0b, // ud2
    ]);
    code
}

#[test]
fn fr48_the_kernel_tells_its_host_of_an_address_space_and_its_pages() {
    let _alone = alone();
    let spaces = Recorded::new();
    let ended = run_with(
        image_of(&space_user(false)),
        options(),
        &mut |_| {},
        &spaces,
    );
    // The kernel's number for a space is never 0, which says "none" to it.
    let Ended::Halted(named) = ended.unwrap() else {
        panic!("the kernel halts");
    };
    assert_ne!(named, 0);
    let [space] = spaces.open_now()[..] else {
        panic!("one space is open");
    };
    assert_eq!(
        spaces.pages(space).unwrap(),
        [(
            0x40_0000,
            Page {
                at: 0x3000,
                access: Access::READ_WRITE
            }
        )]
    );

    // A space the kernel closed is gone, and the next one is another.
    let ended = run_with(image_of(&space_user(true)), options(), &mut |_| {}, &spaces);
    assert!(matches!(ended.unwrap(), Ended::Halted(code) if code != 0));
    assert_eq!(spaces.open_now(), [space]);
    assert_eq!(spaces.made(), 2);
}

/// Opens a space and a thread in it, runs the thread once with registers of its own to set,
/// closes the thread, and halts with why the thread left plus the system call it left for.
#[rustfmt::skip]
fn thread_user() -> Vec<u8> {
    vec![
        0x48, 0x81, 0xec, 0xd8, 0x00, 0x00, 0x00, // sub rsp, 216
        0x48, 0x89, 0xfb, // mov rbx, rdi
        0xff, 0x93, low("space_open"), high("space_open"), 0, 0, // call [rbx + space_open]
        0x48, 0x89, 0xc7, // mov rdi, rax
        0xff, 0x93, low("guest_open"), high("guest_open"), 0, 0, // call [rbx + guest_open]
        0x49, 0x89, 0xc4, // mov r12, rax
        0x4c, 0x89, 0xe7, // mov rdi, r12
        0x48, 0x89, 0xe6, // mov rsi, rsp: the registers
        0xba, 0x01, 0x00, 0x00, 0x00, // mov edx, 1: set
        0x48, 0x8d, 0x8c, 0x24, 0xb8, 0x00, 0x00, 0x00, // lea rcx, [rsp + 184]: why it left
        0xff, 0x93, low("guest_run"), high("guest_run"), 0, 0, // call [rbx + guest_run]
        0x4c, 0x89, 0xe7, // mov rdi, r12
        0xff, 0x93, low("guest_close"), high("guest_close"), 0, 0, // call [rbx + guest_close]
        0x8b, 0x7c, 0x24, 0x78, // mov edi, [rsp + 120]: orig_ax
        0x03, 0xbc, 0x24, 0xb8, 0x00, 0x00, 0x00, // add edi, [rsp + 184]: the reason
        0xff, 0x93, low("halt"), high("halt"), 0, 0, // call [rbx + halt]
        0x0f, 0x0b, // ud2
    ]
}

/// A host whose one thread leaves for system call 60 as soon as it runs.
#[derive(Default)]
struct OneCall {
    spaces: Recorded,
    seen: std::sync::Mutex<Vec<String>>,
    /// The kernel's code is to run in the guest's processes.
    inside: bool,
    /// They have a place for it.
    has_place: bool,
}

impl OneCall {
    fn saw(&self, what: String) {
        self.seen.lock().unwrap().push(what);
    }
}

impl Spaces for OneCall {
    fn begin(&self, _memory: &Arc<Pool>) {}
    fn branches(&self) -> u32 {
        0
    }
    fn runs_kernel(&self) -> bool {
        self.inside
    }
    fn kernel_inside(&self, _place: &KernelPlace) -> bool {
        self.has_place
    }
    fn on_gone(&self, _gone: Box<dyn Fn() + Send + Sync>) {}
    fn gone(&self, _spaces: &mut [u64]) -> usize {
        0
    }
    fn free_owners(&self, _at: u64, _len: u64) {}
    fn addresses(&self) -> (u64, u64) {
        WHOLE
    }
    fn open(&self, queue_at: u64, queue_pages: u64) -> Option<u64> {
        self.spaces.open(queue_at, queue_pages)
    }
    fn interrupt(&self, _processor: usize) {}
    fn close(&self, space: u64, shared: bool) -> bool {
        self.spaces.close(space, shared)
    }
    fn map(&self, space: u64, guest: u64, pages: u64, at: u64, access: Access) {
        self.spaces.map(space, guest, pages, at, access)
    }
    fn unmap(&self, space: u64, guest: u64, pages: u64) {
        self.spaces.unmap(space, guest, pages)
    }
    fn read_only(&self, space: u64, guest: u64, pages: u64) {
        self.spaces.read_only(space, guest, pages)
    }
    fn settle(&self, _space: u64) {}
    fn forget_file(&self, _file: u32) {}
    fn state(&self, _space: u64, _state: State) {}

    /// Its thread is never away.
    fn ran(&self, _thread: u64) -> [u64; 2] {
        [0; 2]
    }

    fn thread_open(&self, space: u64) -> Option<u64> {
        self.saw(format!("open in {space}"));
        Some(0)
    }
    fn thread_close(&self, thread: u64) -> bool {
        self.saw(format!("close {thread}"));
        true
    }
    fn run(
        &self,
        _processor: usize,
        thread: u64,
        registers: &mut Registers,
        set: bool,
        _waiting: &AtomicU64,
    ) -> Left {
        self.saw(format!("run {thread} set {set}"));
        registers[ORIG_AX] = 60;
        Left::Syscall
    }
    fn registers(&self, _thread: u64, _registers: &mut Registers) -> Told {
        Told::Nothing
    }
    fn extended(&self, thread: u64, at: u64, capacity: u64) -> Option<(u64, u64)> {
        self.saw(format!("extended of {thread} at {at:#x} in {capacity:#x}"));
        Some((40, 3))
    }
    fn set_extended(&self, thread: u64, at: u64, len: u64) -> bool {
        self.saw(format!("extended of {thread} from {at:#x} of {len}"));
        true
    }
}

/// Asks for the extended state of the kernel's thread 1, gives it back as it came, and halts
/// with the area's length, plus whether it was taken, plus the parts it has.
#[rustfmt::skip]
fn extended_user() -> Vec<u8> {
    vec![
        0x48, 0x83, 0xec, 0x18, // sub rsp, 24
        0x48, 0x89, 0xfb, // mov rbx, rdi
        0xbf, 0x01, 0x00, 0x00, 0x00, // mov edi, 1: the thread
        0xbe, 0x00, 0x30, 0x00, 0x00, // mov esi, 0x3000: where in the kernel's memory
        0xba, 0x00, 0x20, 0x00, 0x00, // mov edx, 0x2000: how much is free there
        0x48, 0x89, 0xe1, // mov rcx, rsp: the parts
        0xff, 0x93, low("guest_extended"), high("guest_extended"), 0, 0, // call [rbx + guest_extended]
        0x49, 0x89, 0xc4, // mov r12, rax
        0xbf, 0x01, 0x00, 0x00, 0x00, // mov edi, 1
        0xbe, 0x00, 0x30, 0x00, 0x00, // mov esi, 0x3000
        0x4c, 0x89, 0xe2, // mov rdx, r12
        0xff, 0x93, low("guest_set_extended"), high("guest_set_extended"), 0, 0, // call [rbx + guest_set_extended]
        0x41, 0x01, 0xc4, // add r12d, eax
        0x44, 0x03, 0x24, 0x24, // add r12d, [rsp]
        0x44, 0x89, 0xe7, // mov edi, r12d
        0xff, 0x93, low("halt"), high("halt"), 0, 0, // call [rbx + halt]
        0x0f, 0x0b, // ud2
    ]
}

#[test]
fn fr48_the_kernel_reads_and_replaces_a_threads_extended_state_through_its_host() {
    let _alone = alone();
    let host = OneCall::default();
    let ended = run_with(image_of(&extended_user()), options(), &mut |_| {}, &host);
    // 40 bytes, taken, parts 3.
    assert_eq!(ended.unwrap(), Ended::Halted(44));
    // The kernel's thread 1 is the host's thread 0.
    assert_eq!(
        *host.seen.lock().unwrap(),
        [
            "extended of 0 at 0x3000 in 0x2000".to_string(),
            "extended of 0 from 0x3000 of 40".to_string()
        ]
    );
}

#[test]
fn fr48_the_kernel_has_its_host_run_a_thread_and_hears_why_it_left() {
    let _alone = alone();
    let host = OneCall::default();
    let ended = run_with(image_of(&thread_user()), options(), &mut |_| {}, &host);
    // 60 for the call, and 1 for "it left for a system call".
    assert_eq!(ended.unwrap(), Ended::Halted(61));
    let space = host.spaces.open_now()[0];
    // The host's own number of a thread may be 0; the kernel's never is.
    assert_eq!(
        *host.seen.lock().unwrap(),
        [
            format!("open in {space}"),
            "run 0 set true".to_string(),
            "close 0".to_string()
        ]
    );
}

#[test]
fn fr48_a_host_that_holds_no_processes_gives_the_kernel_no_address_space() {
    let _alone = alone();
    let ended = run(&image_of(&space_user(true)), &options(), &mut |_| {});
    assert_eq!(ended.unwrap(), Ended::Halted(0));
}

#[test]
fn nfr5_a_kernel_that_cannot_be_started_is_an_error_with_the_reason() {
    let _alone = alone();
    let image = sample();
    let mut nothing = |_: &[u8]| panic!("nothing ran, so nothing is printed");

    let small = Options {
        memory: 4096,
        ..options()
    };
    assert_eq!(
        run(&image, &small, &mut nothing).unwrap_err().to_string(),
        "the kernel's image and its first files take 4096 bytes and its memory is only 4096"
    );

    let full = Options {
        first_files: vec![0; (1 << 20) - 4096],
        links: Vec::new(),
        ..options()
    };
    assert!(matches!(
        run(&image, &full, &mut nothing),
        Err(StartError::TooLittleMemory { .. })
    ));

    let split = Options {
        command_line: "a\0b".into(),
        ..options()
    };
    assert!(matches!(
        run(&image, &split, &mut nothing),
        Err(StartError::CommandLine)
    ));

    let ragged = Options {
        memory: (1 << 20) + 1,
        ..options()
    };
    assert!(matches!(
        run(&image, &ragged, &mut nothing),
        Err(StartError::Memory(_))
    ));

    assert!(matches!(
        run(&image[..40], &options(), &mut nothing),
        Err(StartError::Image(ImageError::Truncated("header")))
    ));

    // One that does not say where its memory must begin, as a kernel built before it said so.
    let mut silent = image.clone();
    silent[NOTE..NOTE + 4].copy_from_slice(&0u32.to_le_bytes());
    assert!(matches!(
        run(&silent, &options(), &mut nothing),
        Err(StartError::Image(ImageError::NoBlock))
    ));
}

#[test]
fn fr51_a_kernels_memory_begins_at_a_multiple_of_what_its_image_says() {
    let _alone = alone();
    // Prints the table's first word, where the kernel's memory begins, and halts with 7.
    #[rustfmt::skip]
    let code = [
        0x53, // push rbx
        0x48, 0x89, 0xfb, // mov rbx, rdi
        0xbe, 0x08, 0x00, 0x00, 0x00, // mov esi, 8
        0xff, 0x93, low("print"), high("print"), 0, 0, // call [rbx + print]
        0xbf, 0x07, 0x00, 0x00, 0x00, // mov edi, 7
        0xff, 0x93, low("halt"), high("halt"), 0, 0, // call [rbx + halt]
        0x0f, 0x0b, // ud2
    ];
    let mut printed = Vec::new();
    let ended = run(&image_of(&code), &options(), &mut |text| {
        printed.extend_from_slice(text)
    });
    assert_eq!(ended.unwrap(), Ended::Halted(7));
    let base = u64::from_le_bytes(printed.try_into().unwrap());
    assert_eq!(base % (1 << 20), 0, "the memory begins at {base:#x}");
}

#[test]
fn fr48_a_second_kernel_in_the_same_process_is_refused_while_one_runs() {
    let _alone = alone();
    let image = sample();
    let mut refused = None;
    let ended = run(&image, &options(), &mut |_| {
        // The first kernel is printing, so it is running: a second cannot start now.
        refused.get_or_insert_with(|| run(&image, &options(), &mut |_| {}));
    })
    .unwrap();
    assert_eq!(ended, Ended::Halted(7));
    assert!(matches!(refused, Some(Err(StartError::AlreadyRunning))));
}

#[test]
fn fr46_bytes_the_host_gives_the_console_reach_the_kernel_through_an_interrupt() {
    let _alone = alone();
    // The kernel prints "ready", then waits for an interrupt, takes what input waits, and
    // waits again while none does. It prints what it took and halts with 7. The bytes are
    // given while it runs, from its output, so the kernel can only print them if the host
    // woke it for them.
    #[rustfmt::skip]
    let mut code: Vec<u8> = vec![
        0x53, // push rbx
        0x48, 0x89, 0xfb, // mov rbx, rdi
        0x48, 0x83, 0xec, 0x20, // sub rsp, 32
        0x48, 0x8d, 0x3d, 0, 0, 0, 0, // lea rdi, [rip + ready]
        0xbe, 6, 0, 0, 0, // mov esi, 6
        0xff, 0x93, low("print"), high("print"), 0, 0, // call [rbx + print]
        // again:
        0xff, 0x93, low("idle"), high("idle"), 0, 0, // call [rbx + idle]
        0x48, 0x8b, 0x83, low("pending"), high("pending"), 0, 0, // mov rax, [rbx + pending]: the words of waiting interrupts
        0x48, 0xc7, 0x00, 0, 0, 0, 0, // mov qword [rax], 0: taken
        0x48, 0x89, 0xe7, // mov rdi, rsp
        0xbe, 32, 0, 0, 0, // mov esi, 32
        0xff, 0x93, low("input"), high("input"), 0, 0, // call [rbx + input]
        0x48, 0x85, 0xc0, // test rax, rax
        0x74, 0xd9, // jz again
        0x48, 0x89, 0xe7, // mov rdi, rsp
        0x48, 0x89, 0xc6, // mov rsi, rax
        0xff, 0x93, low("print"), high("print"), 0, 0, // call [rbx + print]
        0xbf, 7, 0, 0, 0, // mov edi, 7
        0xff, 0x93, low("halt"), high("halt"), 0, 0, // call [rbx + halt]
        0x0f, 0x0b, // ud2
    ];
    let ready = code.len() as i32 - 15;
    code[11..15].copy_from_slice(&ready.to_le_bytes());
    code.extend(b"ready\n");
    let mut shown = Vec::new();
    let ended = run(&image_of(&code), &options(), &mut |text| {
        shown.extend_from_slice(text);
        if shown.ends_with(b"ready\n") {
            give_input(b"typed");
        }
    })
    .unwrap();
    assert_eq!(ended, Ended::Halted(7));
    assert_eq!(shown, b"ready\ntyped");
}

/// The host has the guest's programs rest and go on: a kernel with nothing to do hears each once,
/// however often the host says the same.
#[test]
fn fr10_a_kernel_hears_that_the_guests_programs_are_to_rest_and_to_go_on() {
    let _alone = alone();
    #[rustfmt::skip]
    let mut code = vec![
        0x53, // push rbx
        0x48, 0x89, 0xfb, // mov rbx, rdi: the table
        0x48, 0x83, 0xec, 0x20, // sub rsp, 32
        0x48, 0x8d, 0x3d, 0, 0, 0, 0, // lea rdi, [rip + ready]
        0xbe, 6, 0, 0, 0, // mov esi, 6
        0xff, 0x93, low("print"), high("print"), 0, 0, // call [rbx + print]
        // again:
        0xff, 0x93, low("idle"), high("idle"), 0, 0, // call [rbx + idle]
        0x48, 0x8b, 0x83, low("pending"), high("pending"), 0, 0, // mov rax, [rbx + pending]: the words of waiting interrupts
        0xf7, 0x00, 0, 0x20, 0, 0, // test dword [rax], 8192
        0x74, 0xeb, // jz again
        0x48, 0xc7, 0x00, 0, 0, 0, 0, // mov qword [rax], 0: taken
        0xff, 0x93, low("frozen"), high("frozen"), 0, 0, // call [rbx + frozen]
        0x48, 0x85, 0xc0, // test rax, rax
        0x74, 0x14, // jz out
        0x48, 0x8d, 0x3d, 0, 0, 0, 0, // lea rdi, [rip + rest]
        0xbe, 5, 0, 0, 0, // mov esi, 5
        0xff, 0x93, low("print"), high("print"), 0, 0, // call [rbx + print]
        0xeb, 0xc5, // jmp again
        // out:
        0xbf, 7, 0, 0, 0, // mov edi, 7
        0xff, 0x93, low("halt"), high("halt"), 0, 0, // call [rbx + halt]
        0x0f, 0x0b, // ud2
    ];
    let ready = code.len() as i32 - 15;
    code[11..15].copy_from_slice(&ready.to_le_bytes());
    code.extend(b"ready\n");
    let rest = code.len() as i32 - 72;
    code[68..72].copy_from_slice(&rest.to_le_bytes());
    code.extend(b"rest\n");
    let mut shown = Vec::new();
    let ended = run(&image_of(&code), &options(), &mut |text| {
        shown.extend_from_slice(text);
        let rests = !shown.ends_with(b"rest\n");
        ask_freeze(rests);
        ask_freeze(rests);
    })
    .unwrap();
    assert_eq!(ended, Ended::Halted(7));
    assert_eq!(shown, b"ready\nrest\n");
}

/// A kernel with nothing to do hears that nobody looks at the guest any more.
#[test]
fn nfr1_a_kernel_hears_that_it_is_to_give_its_free_memory_back() {
    let _alone = alone();
    #[rustfmt::skip]
    let mut code = vec![
        0x53, // push rbx
        0x48, 0x89, 0xfb, // mov rbx, rdi: the table
        0x48, 0x83, 0xec, 0x20, // sub rsp, 32
        0x48, 0x8d, 0x3d, 0, 0, 0, 0, // lea rdi, [rip + ready]
        0xbe, 6, 0, 0, 0, // mov esi, 6
        0xff, 0x93, low("print"), high("print"), 0, 0, // call [rbx + print]
        // again:
        0xff, 0x93, low("idle"), high("idle"), 0, 0, // call [rbx + idle]
        0x48, 0x8b, 0x83, low("pending"), high("pending"), 0, 0, // mov rax, [rbx + pending]: the words of waiting interrupts
        0xf7, 0x00, 0, 0, 1, 0, // test dword [rax], 65536
        0x74, 0xeb, // jz again
        0xbf, 7, 0, 0, 0, // mov edi, 7
        0xff, 0x93, low("halt"), high("halt"), 0, 0, // call [rbx + halt]
        0x0f, 0x0b, // ud2
    ];
    let ready = code.len() as i32 - 15;
    code[11..15].copy_from_slice(&ready.to_le_bytes());
    code.extend(b"ready\n");
    let ended = run(&image_of(&code), &options(), &mut |_| ask_let_go()).unwrap();
    assert_eq!(ended, Ended::Halted(7));
}

/// A machine's power button reaches a kernel that has nothing to do, and one that has not
/// started when it is pressed.
#[test]
fn fr2_a_kernel_hears_that_it_is_to_power_off() {
    a_kernel_hears(ask_power_off, 128);
}

/// So does the order to write what it holds and end, which is another one.
#[test]
fn fr2_a_kernel_hears_that_it_is_to_write_what_it_holds_and_end() {
    a_kernel_hears(ask_end, 262144);
}

/// A kernel that waits for the interrupt `bit` ends once `ask` was called, before it started or
/// while it runs.
fn a_kernel_hears(ask: fn(), bit: u32) {
    let _alone = alone();
    let bit = bit.to_le_bytes();
    #[rustfmt::skip]
    let mut code = vec![
        0x53, // push rbx
        0x48, 0x89, 0xfb, // mov rbx, rdi: the table
        0x48, 0x83, 0xec, 0x20, // sub rsp, 32
        0x48, 0x8d, 0x3d, 0, 0, 0, 0, // lea rdi, [rip + ready]
        0xbe, 6, 0, 0, 0, // mov esi, 6
        0xff, 0x93, low("print"), high("print"), 0, 0, // call [rbx + print]
        // again:
        0xff, 0x93, low("idle"), high("idle"), 0, 0, // call [rbx + idle]
        0x48, 0x8b, 0x83, low("pending"), high("pending"), 0, 0, // mov rax, [rbx + pending]: the words of waiting interrupts
        0xf7, 0x00, bit[0], bit[1], bit[2], bit[3], // test dword [rax], bit
        0x74, 0xeb, // jz again
        0xbf, 7, 0, 0, 0, // mov edi, 7
        0xff, 0x93, low("halt"), high("halt"), 0, 0, // call [rbx + halt]
        0x0f, 0x0b, // ud2
    ];
    let ready = code.len() as i32 - 15;
    code[11..15].copy_from_slice(&ready.to_le_bytes());
    code.extend(b"ready\n");
    for before in [false, true] {
        if before {
            ask();
        }
        let ended = run(&image_of(&code), &options(), &mut |_| {
            if !before {
                ask();
            }
        })
        .unwrap();
        assert_eq!(ended, Ended::Halted(7));
    }
}
