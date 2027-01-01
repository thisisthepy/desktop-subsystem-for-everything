//! Unmodified x86-64 code in a compartment: its system calls reach the host, and it reaches no
//! memory but what is attached.
//!
//! These need the computer's hypervisor. Where it is off (most hosted CI runners), each test
//! says so and passes without running.
#![cfg(all(windows, target_arch = "x86_64"))]

use dsx_syscall::x86_64::{self, Reg, Value};
use dsx_syscall::{Access, Compartment, Exit, Pages, SyscallTrap};
use std::time::Duration;

const CODE_AT: u64 = 0x40_0000;
const DATA_AT: u64 = 0x60_0000;

/// The hypervisor's turn, for one test at a time: a process holds one compartment at a time.
/// `None` where the hypervisor is off.
fn hypervisor() -> Option<std::sync::MutexGuard<'static, ()>> {
    static ONE_AT_A_TIME: std::sync::Mutex<()> = std::sync::Mutex::new(());
    if Compartment::available() {
        return Some(
            ONE_AT_A_TIME
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()),
        );
    }
    eprintln!("skipped: this computer's hypervisor is off");
    None
}

/// A compartment with `code` at `CODE_AT` (read and execute) and one zeroed page at `DATA_AT`
/// attached as `data` says.
fn with_code(trap: SyscallTrap, code: &[u8], data: Access) -> (Compartment, Pages, Pages) {
    let compartment =
        Compartment::new(trap).unwrap_or_else(|error| panic!("a compartment: {error}"));
    let mut text = Pages::new(code.len());
    text.bytes_mut()[..code.len()].copy_from_slice(code);
    let mut page = Pages::new(1);
    // SAFETY: both allocations are returned with the compartment and outlive its use.
    unsafe {
        compartment
            .attach(
                CODE_AT,
                text.bytes_mut().as_mut_ptr(),
                text.len(),
                Access::READ_EXECUTE,
            )
            .expect("code attached");
        compartment
            .attach(DATA_AT, page.bytes_mut().as_mut_ptr(), page.len(), data)
            .expect("data attached");
    }
    (compartment, text, page)
}

// mov eax, 39; syscall; mov edi, eax; mov eax, 60; syscall
const TWO_CALLS: &[u8] = &[
    0xB8, 39, 0, 0, 0, 0x0F, 0x05, 0x89, 0xC7, 0xB8, 60, 0, 0, 0, 0x0F, 0x05,
];

fn two_calls_reach_the_host(trap: SyscallTrap) {
    let (compartment, _text, _page) = with_code(trap, TWO_CALLS, Access::READ_WRITE);
    let mut thread = compartment
        .thread(CODE_AT, DATA_AT + 0x1000)
        .expect("a thread");

    assert_eq!(thread.run().unwrap(), Exit::Syscall);
    assert_eq!(thread.get(&[Reg::Rax]).unwrap(), [39]);

    // The host's answer goes back in rax, and the code carries on behind the instruction.
    thread.set(&[(Reg::Rax, Value::Word(1234))]).unwrap();
    assert_eq!(thread.run().unwrap(), Exit::Syscall);
    assert_eq!(thread.get(&[Reg::Rax, Reg::Rdi]).unwrap(), [60, 1234]);
}

#[test]
fn fr48_a_syscall_of_unmodified_code_reaches_the_host_through_the_target() {
    if let Some(_turn) = hypervisor() {
        two_calls_reach_the_host(SyscallTrap::Target);
    }
}

#[test]
fn fr48_a_syscall_of_unmodified_code_reaches_the_host_as_an_undefined_instruction() {
    if let Some(_turn) = hypervisor() {
        two_calls_reach_the_host(SyscallTrap::Undefined);
    }
}

#[test]
fn fr48_the_kernel_reads_the_return_address_and_flags_the_processor_saves() {
    let Some(_turn) = hypervisor() else { return };
    // `syscall` leaves the address behind it in rcx and the flags in r11, on either path.
    for trap in [SyscallTrap::Target, SyscallTrap::Undefined] {
        let (compartment, _text, _page) = with_code(trap, TWO_CALLS, Access::READ_WRITE);
        let mut thread = compartment
            .thread(CODE_AT, DATA_AT + 0x1000)
            .expect("a thread");
        assert_eq!(thread.run().unwrap(), Exit::Syscall);
        let saved = thread.get(&[Reg::Rcx, Reg::R11]).unwrap();
        assert_eq!(saved[0], CODE_AT + 7, "{trap:?}");
        assert_eq!(saved[1] & 0x2, 0x2, "{trap:?}");
    }
}

#[test]
fn fr48_a_thread_reads_its_own_data_through_the_bases_the_kernel_gave_it() {
    let Some(_turn) = hypervisor() else { return };
    // mov rax, fs:[8]; mov rdi, rax; mov rax, gs:[16]; mov rsi, rax; syscall
    const READS_BOTH: &[u8] = &[
        0x64, 0x48, 0x8B, 0x04, 0x25, 8, 0, 0, 0, 0x48, 0x89, 0xC7, 0x65, 0x48, 0x8B, 0x04, 0x25,
        16, 0, 0, 0, 0x48, 0x89, 0xC6, 0x0F, 0x05,
    ];
    for trap in [SyscallTrap::Target, SyscallTrap::Undefined] {
        let (compartment, _text, mut page) = with_code(trap, READS_BOTH, Access::READ_WRITE);
        page.bytes_mut()[8..16].copy_from_slice(&0x1111_2222_3333_4444u64.to_le_bytes());
        page.bytes_mut()[0x100 + 16..0x100 + 24]
            .copy_from_slice(&0x5555_6666_7777_8888u64.to_le_bytes());
        let mut thread = compartment
            .thread(CODE_AT, DATA_AT + 0x1000)
            .expect("a thread");

        // A thread starts with no base, and gets its own from the kernel with its frame.
        let mut frame = thread.frame().unwrap();
        assert_eq!(frame[x86_64::FRAME_FS_BASE], 0, "{trap:?}");
        assert_eq!(frame[x86_64::FRAME_GS_BASE], 0, "{trap:?}");
        frame[x86_64::FRAME_FS_BASE] = DATA_AT;
        frame[x86_64::FRAME_GS_BASE] = DATA_AT + 0x100;
        thread.set_frame(&frame).unwrap();

        assert_eq!(thread.run().unwrap(), Exit::Syscall, "{trap:?}");
        assert_eq!(
            thread.get(&[Reg::Rdi, Reg::Rsi]).unwrap(),
            [0x1111_2222_3333_4444, 0x5555_6666_7777_8888],
            "{trap:?}"
        );
        // The bases stay with the thread across the call, and the kernel reads them back.
        let frame = thread.frame().unwrap();
        assert_eq!(frame[x86_64::FRAME_FS_BASE], DATA_AT, "{trap:?}");
        assert_eq!(frame[x86_64::FRAME_GS_BASE], DATA_AT + 0x100, "{trap:?}");
    }
}

#[test]
fn fr48_a_compartment_is_full_at_the_hosts_limit_and_has_room_again_when_a_thread_ends() {
    let Some(_turn) = hypervisor() else { return };
    let (compartment, _text, _page) = with_code(SyscallTrap::Target, TWO_CALLS, Access::READ_WRITE);
    let mut threads: Vec<_> = (0..Compartment::MAX_THREADS)
        .map(|_| {
            compartment
                .thread(CODE_AT, DATA_AT + 0x1000)
                .expect("a thread within the limit")
        })
        .collect();
    assert!(compartment.thread(CODE_AT, DATA_AT + 0x1000).is_err());

    threads.pop();
    let mut thread = compartment
        .thread(CODE_AT, DATA_AT + 0x1000)
        .expect("room again");
    assert_eq!(thread.run().unwrap(), Exit::Syscall);
}

#[test]
fn fr48_a_new_thread_starts_clean_where_an_ended_thread_ran() {
    let Some(_turn) = hypervisor() else { return };
    // mov r15, 0x1122334455667788; syscall
    const MARKS_R15: &[u8] = &[
        0x49, 0xBF, 0x88, 0x77, 0x66, 0x55, 0x44, 0x33, 0x22, 0x11, 0x0F, 0x05,
    ];
    let (compartment, _text, _page) = with_code(SyscallTrap::Target, MARKS_R15, Access::READ_WRITE);
    let mut first = compartment
        .thread(CODE_AT, DATA_AT + 0x1000)
        .expect("a thread");
    let mut frame = first.frame().unwrap();
    frame[x86_64::FRAME_FS_BASE] = DATA_AT;
    first.set_frame(&frame).unwrap();
    assert_eq!(first.run().unwrap(), Exit::Syscall);
    assert_eq!(first.get(&[Reg::R15]).unwrap(), [0x1122_3344_5566_7788]);
    drop(first);

    // The next thread runs where the first one did, and sees nothing of it.
    let second = compartment
        .thread(CODE_AT, DATA_AT + 0x800)
        .expect("a thread");
    let frame = second.frame().unwrap();
    for (register, value) in x86_64::FRAME.iter().zip(frame) {
        let expected = match register {
            Reg::Rip => CODE_AT,
            Reg::Rsp => DATA_AT + 0x800,
            Reg::Rflags => 0x2,
            _ => 0,
        };
        assert_eq!(value, expected, "{register:?}");
    }
}

#[test]
fn fr52_code_reads_no_memory_that_is_not_attached() {
    let Some(_turn) = hypervisor() else { return };
    // mov rax, [0x40000000]
    let code = [0x48, 0x8B, 0x04, 0x25, 0x00, 0x00, 0x00, 0x40];
    let (compartment, _text, _page) = with_code(SyscallTrap::Target, &code, Access::READ_WRITE);
    let mut thread = compartment
        .thread(CODE_AT, DATA_AT + 0x1000)
        .expect("a thread");
    assert_eq!(
        thread.run().unwrap(),
        Exit::Memory {
            address: 0x4000_0000,
            write: false,
            execute: false
        }
    );
}

#[test]
fn fr52_code_writes_no_memory_attached_for_reading() {
    let Some(_turn) = hypervisor() else { return };
    // mov [0x600000], eax
    let code = [0x89, 0x04, 0x25, 0x00, 0x00, 0x60, 0x00];
    let (compartment, _text, page) = with_code(SyscallTrap::Target, &code, Access::READ);
    let mut thread = compartment
        .thread(CODE_AT, CODE_AT + 0x800)
        .expect("a thread");
    thread.set(&[(Reg::Rax, Value::Word(0xDEAD_BEEF))]).unwrap();
    assert_eq!(
        thread.run().unwrap(),
        Exit::Memory {
            address: DATA_AT,
            write: true,
            execute: false
        }
    );
    assert!(page.bytes().iter().all(|byte| *byte == 0));
}

#[test]
fn fr52_code_does_not_run_memory_attached_as_data() {
    let Some(_turn) = hypervisor() else { return };
    // mov eax, 0x600000; jmp rax
    let code = [0xB8, 0x00, 0x00, 0x60, 0x00, 0xFF, 0xE0];
    let (compartment, _text, _page) = with_code(SyscallTrap::Target, &code, Access::READ_WRITE);
    let mut thread = compartment
        .thread(CODE_AT, DATA_AT + 0x1000)
        .expect("a thread");
    assert_eq!(
        thread.run().unwrap(),
        Exit::Memory {
            address: DATA_AT,
            write: false,
            execute: true
        }
    );
}

#[test]
fn fr52_code_cannot_rewrite_the_system_call_target() {
    let Some(_turn) = hypervisor() else { return };
    // mov byte [0x5000], 0x90: the target's page, which user code has no mapping of.
    let code = [0xC6, 0x04, 0x25, 0x00, 0x50, 0x00, 0x00, 0x90];
    let (compartment, _text, _page) = with_code(SyscallTrap::Target, &code, Access::READ_WRITE);
    let mut thread = compartment
        .thread(CODE_AT, DATA_AT + 0x1000)
        .expect("a thread");
    assert_eq!(
        thread.run().unwrap(),
        Exit::Memory {
            address: 0x5000,
            write: true,
            execute: false
        }
    );
}

#[test]
fn fr48_memory_detached_from_a_compartment_is_gone_for_its_code() {
    let Some(_turn) = hypervisor() else { return };
    // mov rax, [0x600000]; syscall; mov rax, [0x600000]
    let code = [
        0x48, 0x8B, 0x04, 0x25, 0x00, 0x00, 0x60, 0x00, 0x0F, 0x05, 0x48, 0x8B, 0x04, 0x25, 0x00,
        0x00, 0x60, 0x00,
    ];
    let (compartment, _text, mut page) = with_code(SyscallTrap::Target, &code, Access::READ_WRITE);
    page.bytes_mut()[..8].copy_from_slice(&77u64.to_le_bytes());
    let mut thread = compartment
        .thread(CODE_AT, CODE_AT + 0x800)
        .expect("a thread");
    assert_eq!(thread.run().unwrap(), Exit::Syscall);
    assert_eq!(thread.get(&[Reg::Rax]).unwrap(), [77]);
    compartment.detach(DATA_AT, page.len()).unwrap();
    assert_eq!(
        thread.run().unwrap(),
        Exit::Memory {
            address: DATA_AT,
            write: false,
            execute: false
        }
    );
}

// jmp to itself: code that never leaves the compartment by its own doing.
const RUNS_FOR_EVER: &[u8] = &[0xEB, 0xFE];

#[test]
fn fr48_a_thread_whose_code_runs_stops_when_the_host_asks() {
    let Some(_turn) = hypervisor() else { return };
    let (compartment, _text, _page) =
        with_code(SyscallTrap::Target, RUNS_FOR_EVER, Access::READ_WRITE);
    let mut thread = compartment
        .thread(CODE_AT, DATA_AT + 0x1000)
        .expect("a thread");
    let place = thread.place();
    let running = std::sync::Barrier::new(2);

    std::thread::scope(|scope| {
        scope.spawn(|| {
            running.wait();
            // The other host thread is in the compartment by now, or about to enter it:
            // both are covered.
            std::thread::sleep(Duration::from_millis(20));
            compartment.stop(place).unwrap();
        });
        running.wait();
        assert_eq!(thread.run().unwrap(), Exit::Stopped);
    });
    // The thread stands in its code, and runs on from there when it is run again.
    assert_eq!(thread.frame().unwrap()[x86_64::FRAME_RIP], CODE_AT);
    compartment.stop(place).unwrap();
    assert_eq!(thread.run().unwrap(), Exit::Stopped);
}

#[test]
fn fr48_a_stop_asked_while_a_thread_is_outside_reaches_it_when_it_runs_next() {
    let Some(_turn) = hypervisor() else { return };
    let (compartment, _text, _page) = with_code(SyscallTrap::Target, TWO_CALLS, Access::READ_WRITE);
    let mut thread = compartment
        .thread(CODE_AT, DATA_AT + 0x1000)
        .expect("a thread");

    // Asked twice before the thread runs: it is told once, before any of its code ran.
    compartment.stop(thread.place()).unwrap();
    compartment.stop(thread.place()).unwrap();
    assert_eq!(thread.run().unwrap(), Exit::Stopped);
    assert_eq!(thread.frame().unwrap()[x86_64::FRAME_RIP], CODE_AT);
    assert_eq!(thread.run().unwrap(), Exit::Syscall);
    assert_eq!(thread.get(&[Reg::Rax]).unwrap(), [39]);

    // And between two calls, while the host has the thread and has put the call's result in
    // its registers. The thread has not returned to its code yet, and still it stands behind
    // the call, with the result.
    thread.set(&[(Reg::Rax, Value::Word(1234))]).unwrap();
    compartment.stop(thread.place()).unwrap();
    assert_eq!(thread.run().unwrap(), Exit::Stopped);
    let frame = thread.frame().unwrap();
    assert_eq!((frame[0], frame[x86_64::FRAME_RIP]), (1234, CODE_AT + 7));
    assert_eq!(thread.run().unwrap(), Exit::Syscall);
    assert_eq!(thread.get(&[Reg::Rax, Reg::Rdi]).unwrap(), [60, 1234]);
}

#[test]
fn fr48_a_stop_that_meets_a_call_on_its_way_out_follows_the_call() {
    let Some(_turn) = hypervisor() else { return };
    let (compartment, _text, _page) = with_code(SyscallTrap::Target, TWO_CALLS, Access::READ_WRITE);
    let mut thread = compartment
        .thread(CODE_AT, DATA_AT + 0x1000)
        .expect("a thread");
    assert_eq!(thread.run().unwrap(), Exit::Syscall);

    // The code made its call and the processor entered the target, and the stop takes the
    // thread out before the target's first instruction ran. That moment cannot be met on
    // purpose, so the thread is put there: back at the start of the target.
    thread
        .set(&[(Reg::Rip, Value::Word(x86_64::SYSCALL_ENTRY))])
        .unwrap();
    compartment.stop(thread.place()).unwrap();

    // The call is told first, as if nothing had been asked, and then the stop, with the
    // thread behind the call.
    assert_eq!(thread.run().unwrap(), Exit::Syscall);
    assert_eq!(thread.get(&[Reg::Rax]).unwrap(), [39]);
    thread.set(&[(Reg::Rax, Value::Word(1234))]).unwrap();
    assert_eq!(thread.run().unwrap(), Exit::Stopped);
    let frame = thread.frame().unwrap();
    assert_eq!((frame[0], frame[x86_64::FRAME_RIP]), (1234, CODE_AT + 7));
    assert_eq!(thread.run().unwrap(), Exit::Syscall);
    assert_eq!(thread.get(&[Reg::Rax, Reg::Rdi]).unwrap(), [60, 1234]);
}

#[test]
fn fr48_a_stop_is_for_one_thread_and_dies_with_it() {
    let Some(_turn) = hypervisor() else { return };
    let (compartment, _text, _page) = with_code(SyscallTrap::Target, TWO_CALLS, Access::READ_WRITE);
    let mut other = compartment
        .thread(CODE_AT, DATA_AT + 0x1000)
        .expect("a thread");
    let ended = compartment
        .thread(CODE_AT, DATA_AT + 0x1000)
        .expect("a thread");
    let place = ended.place();
    assert_ne!(place, other.place());

    // The thread ends with a stop still asked of it. Neither the other thread nor the one
    // that takes its place is told to stop.
    compartment.stop(place).unwrap();
    drop(ended);
    let mut next = compartment
        .thread(CODE_AT, DATA_AT + 0x1000)
        .expect("a thread");
    assert_eq!(next.place(), place);
    assert_eq!(next.run().unwrap(), Exit::Syscall);
    assert_eq!(other.run().unwrap(), Exit::Syscall);

    // A place no thread ever held has nobody to stop.
    compartment.stop(Compartment::MAX_THREADS - 1).unwrap();
    compartment.stop(usize::MAX).unwrap();
}

// mov eax, 0x42; movd xmm1, eax; vpcmpeqd ymm2, ymm2, ymm2; syscall; movd eax, xmm1; syscall
const VECTORS: &[u8] = &[
    0xB8, 0x42, 0, 0, 0, 0x66, 0x0F, 0x6E, 0xC8, 0xC5, 0xED, 0x76, 0xD2, 0x0F, 0x05, 0x66, 0x0F,
    0x7E, 0xC8, 0x0F, 0x05,
];
/// Where the standard form keeps XMM1, and the upper half of YMM2 on every processor with AVX.
const XMM1: usize = 160 + 16;
const YMM2_UPPER: usize = 576 + 2 * 16;
const AVX: u64 = 1 << 2;

fn words(area: &[u8]) -> (u64, u32) {
    (
        u64::from_le_bytes(area[512..520].try_into().unwrap()),
        u32::from_le_bytes(area[XMM1..XMM1 + 4].try_into().unwrap()),
    )
}

/// Whether XMM1 and the upper half of YMM2 are zero, as a processor starts with them. A part
/// the area says holds no values is.
fn vectors_are_clear(area: &[u8]) -> bool {
    let (valued, xmm1) = words(area);
    (valued & 2 == 0 || xmm1 == 0)
        && (valued & AVX == 0 || area[YMM2_UPPER..YMM2_UPPER + 16] == [0; 16])
}

#[test]
fn fr48_a_threads_vector_registers_are_read_and_written_from_outside() {
    let Some(_turn) = hypervisor() else { return };
    let (compartment, _text, _page) = with_code(SyscallTrap::Target, VECTORS, Access::READ_WRITE);
    let mut thread = compartment.thread(CODE_AT, DATA_AT + 0x1000).unwrap();
    if thread.features() & AVX == 0 {
        eprintln!("skipped: this computer's hypervisor gives a thread no AVX");
        return;
    }
    assert!(vectors_are_clear(&thread.extended().unwrap()));

    assert_eq!(thread.run().unwrap(), Exit::Syscall);
    let mut area = thread.extended().unwrap();
    let (valued, xmm1) = words(&area);
    assert_eq!(valued & 6, 6, "the SSE and AVX parts hold values");
    assert_eq!(xmm1, 0x42);
    assert_eq!(area[YMM2_UPPER..YMM2_UPPER + 16], [0xFF; 16]);

    // What the kernel writes is what the code computes with next.
    area[XMM1..XMM1 + 4].copy_from_slice(&0x1234_5678u32.to_le_bytes());
    assert!(thread.set_extended(&area).unwrap());
    assert_eq!(thread.run().unwrap(), Exit::Syscall);
    assert_eq!(thread.get(&[Reg::Rax]).unwrap(), [0x1234_5678]);
}

/// A signal's handler may leave a frame that holds the first registers alone. What the handler had in
/// the others does not stay.
#[test]
fn fr48_an_extended_state_leaves_nothing_of_the_one_before_it() {
    let Some(_turn) = hypervisor() else { return };
    let (compartment, _text, _page) = with_code(SyscallTrap::Target, VECTORS, Access::READ_WRITE);
    let mut thread = compartment.thread(CODE_AT, DATA_AT + 0x1000).unwrap();
    if thread.features() & AVX == 0 {
        eprintln!("skipped: this computer's hypervisor gives a thread no AVX");
        return;
    }
    assert_eq!(thread.run().unwrap(), Exit::Syscall);
    let mut area = thread.extended().unwrap();
    assert_eq!(area[YMM2_UPPER..YMM2_UPPER + 16], [0xFF; 16]);
    // The x87 and SSE parts hold values, and no other does.
    area[512..520].copy_from_slice(&3u64.to_le_bytes());
    assert!(thread.set_extended(&area).unwrap());
    let given = thread.extended().unwrap();
    let (valued, xmm1) = words(&given);
    assert_eq!(xmm1, 0x42);
    assert!(valued & AVX == 0 || given[YMM2_UPPER..YMM2_UPPER + 16] == [0; 16]);

    // And one with nothing in it has the thread start anew.
    area[512..520].fill(0);
    assert!(thread.set_extended(&area).unwrap());
    assert!(vectors_are_clear(&thread.extended().unwrap()));
    assert_eq!(thread.run().unwrap(), Exit::Syscall);
    assert_eq!(thread.get(&[Reg::Rax]).unwrap(), [0]);
}

#[test]
fn fr48_an_extended_state_the_thread_cannot_take_is_refused_and_leaves_it_as_it_was() {
    let Some(_turn) = hypervisor() else { return };
    let (compartment, _text, _page) = with_code(SyscallTrap::Target, VECTORS, Access::READ_WRITE);
    let mut thread = compartment.thread(CODE_AT, DATA_AT + 0x1000).unwrap();
    if thread.features() & AVX == 0 {
        eprintln!("skipped: this computer's hypervisor gives a thread no AVX");
        return;
    }
    assert_eq!(thread.run().unwrap(), Exit::Syscall);
    let area = thread.extended().unwrap();

    assert!(!thread.set_extended(&area[..600]).unwrap(), "too short");
    let mut unknown = area.clone();
    unknown[519] = 0x40;
    assert!(
        !thread.set_extended(&unknown).unwrap(),
        "a part no thread has"
    );
    let mut mxcsr = area.clone();
    mxcsr[27] = 0x80;
    assert!(!thread.set_extended(&mxcsr).unwrap(), "a bit MXCSR lacks");

    assert_eq!(thread.extended().unwrap(), area);
    assert_eq!(thread.run().unwrap(), Exit::Syscall);
    assert_eq!(thread.get(&[Reg::Rax]).unwrap(), [0x42]);
}

#[test]
fn fr48_a_thread_does_not_start_with_the_vector_registers_of_the_one_before() {
    let Some(_turn) = hypervisor() else { return };
    let (compartment, _text, _page) = with_code(SyscallTrap::Target, VECTORS, Access::READ_WRITE);
    let place = {
        let mut first = compartment.thread(CODE_AT, DATA_AT + 0x1000).unwrap();
        assert_eq!(first.run().unwrap(), Exit::Syscall);
        assert!(!vectors_are_clear(&first.extended().unwrap()));
        first.place()
    };
    // movd eax, xmm1; syscall
    let mut second = compartment.thread(CODE_AT + 15, DATA_AT + 0x1000).unwrap();
    assert_eq!(
        second.place(),
        place,
        "the thread runs where the first one did"
    );
    let area = second.extended().unwrap();
    assert!(
        vectors_are_clear(&area),
        "the first thread's values are gone"
    );
    // MXCSR is what a processor starts with: every exception masked.
    assert!(words(&area).0 & 2 == 0 || area[24..28] == 0x1F80u32.to_le_bytes());
    assert_eq!(second.run().unwrap(), Exit::Syscall);
    assert_eq!(second.get(&[Reg::Rax]).unwrap(), [0]);
}

/// The leaves a program asks about: every basic leaf with its first subleaves, the
/// hypervisor's first leaf, and every extended leaf.
fn cpuid_leaves() -> Vec<(u32, u32)> {
    let basic = core::arch::x86_64::__cpuid(0).eax;
    let extended = core::arch::x86_64::__cpuid(0x8000_0000).eax;
    let mut leaves = Vec::new();
    for leaf in 0..=basic {
        for subleaf in 0..4 {
            leaves.push((leaf, subleaf));
        }
    }
    leaves.push((0x4000_0000, 0));
    leaves.extend((0x8000_0000..=extended).map(|leaf| (leaf, 0)));
    leaves
}

/// mov eax, leaf; mov ecx, subleaf; cpuid; mov r8d, ecx; syscall, for each leaf. The
/// `syscall` writes over rcx, so ecx's answer is kept in r8.
fn cpuid_code(leaves: &[(u32, u32)]) -> Vec<u8> {
    let mut code = Vec::new();
    for (leaf, subleaf) in leaves {
        code.push(0xB8);
        code.extend(leaf.to_le_bytes());
        code.push(0xB9);
        code.extend(subleaf.to_le_bytes());
        code.extend([0x0F, 0xA2, 0x41, 0x89, 0xC8, 0x0F, 0x05]);
    }
    code
}

#[test]
fn fr54_cpuid_in_a_compartment_gives_the_host_processors_own_values() {
    let Some(_turn) = hypervisor() else { return };
    // One processor for the whole test: some values (the APIC id) are the processor's own.
    // SAFETY: the pseudo handle of this thread, and a mask of one processor it may run on.
    unsafe {
        use windows_sys::Win32::System::Threading::{GetCurrentThread, SetThreadAffinityMask};
        assert_ne!(SetThreadAffinityMask(GetCurrentThread(), 1), 0);
    }
    let leaves = cpuid_leaves();
    let code = cpuid_code(&leaves);
    let (compartment, _text, _page) = with_code(SyscallTrap::Target, &code, Access::READ_WRITE);
    let mut thread = compartment
        .thread(CODE_AT, DATA_AT + 0x1000)
        .expect("a thread");
    let mut differ = Vec::new();
    for (leaf, subleaf) in leaves {
        assert_eq!(thread.run().unwrap(), Exit::Syscall);
        let got = thread
            .get(&[Reg::Rax, Reg::Rbx, Reg::R8, Reg::Rdx])
            .unwrap();
        let host = core::arch::x86_64::__cpuid_count(leaf, subleaf);
        let want = [host.eax, host.ebx, host.ecx, host.edx].map(u64::from);
        if got != want {
            differ.push(format!(
                "leaf {leaf:#x}.{subleaf}: the compartment gave {got:08x?}, the host {want:08x?}"
            ));
        }
    }
    assert!(differ.is_empty(), "{}", differ.join("\n"));
}

// nop; inc eax; mov eax, 39; syscall; int3; nop; syscall
const STEPS: &[u8] = &[
    0x90, 0xFF, 0xC0, 0xB8, 39, 0, 0, 0, 0x0F, 0x05, 0xCC, 0x90, 0x0F, 0x05,
];

#[test]
fn fr48_a_breakpoint_leaves_the_thread_behind_it() {
    let Some(_turn) = hypervisor() else { return };
    for trap in [SyscallTrap::Target, SyscallTrap::Undefined] {
        let (compartment, _text, _page) = with_code(trap, STEPS, Access::READ_WRITE);
        let mut thread = compartment
            .thread(CODE_AT, DATA_AT + 0x1000)
            .expect("a thread");
        assert_eq!(thread.run().unwrap(), Exit::Syscall, "{trap:?}");
        assert_eq!(thread.run().unwrap(), Exit::Fault { vector: 3 }, "{trap:?}");
        assert_eq!(
            thread.frame().unwrap()[x86_64::FRAME_RIP],
            CODE_AT + 11,
            "{trap:?}"
        );
        // Run again, the code goes on rather than meeting the breakpoint for ever.
        assert_eq!(thread.run().unwrap(), Exit::Syscall, "{trap:?}");
    }
}

#[test]
fn fr48_a_thread_with_the_trap_flag_leaves_after_each_instruction() {
    let Some(_turn) = hypervisor() else { return };
    const TRAP_FLAG: u64 = 0x100;
    for trap in [SyscallTrap::Target, SyscallTrap::Undefined] {
        let (compartment, _text, _page) = with_code(trap, STEPS, Access::READ_WRITE);
        let mut thread = compartment
            .thread(CODE_AT, DATA_AT + 0x1000)
            .expect("a thread");
        let step = Exit::Fault { vector: 1 };
        // A step over a system call is told as the call, with the thread behind it.
        for (exit, behind) in [
            (step, 1),
            (step, 3),
            (step, 8),
            (Exit::Syscall, 10),
            (Exit::Fault { vector: 3 }, 11),
            (step, 12),
        ] {
            let mut frame = thread.frame().unwrap();
            frame[x86_64::FRAME_RFLAGS] |= TRAP_FLAG;
            thread.set_frame(&frame).unwrap();
            assert_eq!(thread.run().unwrap(), exit, "{trap:?} to +{behind}");
            let frame = thread.frame().unwrap();
            assert_eq!(frame[x86_64::FRAME_RIP], CODE_AT + behind, "{trap:?}");
            // What the kernel reads are the code's own flags and the one it asked for.
            assert_eq!(frame[x86_64::FRAME_RFLAGS] & !0xFF, TRAP_FLAG, "{trap:?}");
        }
    }
}

/// Longer than a processor rests before another thread may have it.
const A_WHILE: std::time::Duration = Duration::from_millis(5);

#[test]
fn nfr1_threads_that_wait_leave_their_processors_to_others_and_keep_their_registers() {
    let Some(_turn) = hypervisor() else { return };
    let (compartment, _text, _page) = with_code(SyscallTrap::Target, VECTORS, Access::READ_WRITE);
    let mut threads: Vec<_> = (0..40)
        .map(|number| {
            let mut thread = compartment
                .thread(CODE_AT, DATA_AT + 0x1000)
                .expect("a thread");
            let mut frame = thread.frame().unwrap();
            frame[x86_64::FRAME_FS_BASE] = DATA_AT + number;
            frame[15] = number;
            thread.set_frame(&frame).unwrap();
            assert_eq!(thread.run().unwrap(), Exit::Syscall);
            std::thread::sleep(A_WHILE);
            (number, thread)
        })
        .collect();
    let made = compartment.processors();
    assert!(made < 8, "{made} processors for threads that only wait");

    for (number, thread) in &mut threads {
        assert_eq!(thread.get(&[Reg::R15]).unwrap(), [*number]);
        // The second call reads the vector register the code set before the first.
        assert_eq!(thread.run().unwrap(), Exit::Syscall);
        let frame = thread.frame().unwrap();
        assert_eq!(frame[0], 0x42, "thread {number}");
        assert_eq!(frame[15], *number);
        assert_eq!(frame[x86_64::FRAME_FS_BASE], DATA_AT + *number);
        if thread.features() & AVX != 0 {
            let area = thread.extended().unwrap();
            assert_eq!(area[YMM2_UPPER..][..16], [0xFF; 16], "thread {number}");
        }
        std::thread::sleep(A_WHILE / 2);
    }
}

#[test]
fn fr48_a_stop_finds_a_thread_whose_processor_another_one_has() {
    let Some(_turn) = hypervisor() else { return };
    let (compartment, _text, _page) = with_code(SyscallTrap::Target, TWO_CALLS, Access::READ_WRITE);
    let mut waits = compartment
        .thread(CODE_AT, DATA_AT + 0x1000)
        .expect("a thread");
    assert_eq!(waits.run().unwrap(), Exit::Syscall);
    std::thread::sleep(A_WHILE);
    let mut other = compartment
        .thread(CODE_AT, DATA_AT + 0x1000)
        .expect("a thread");
    // It is put on a processor once something is to be had of its registers.
    other.frame().unwrap();
    assert_eq!(compartment.processors(), 1);

    compartment.stop(waits.place()).unwrap();
    assert_eq!(other.run().unwrap(), Exit::Syscall);
    assert_eq!(waits.run().unwrap(), Exit::Stopped);
    assert_eq!(waits.run().unwrap(), Exit::Syscall);
}

#[test]
fn fr48_more_threads_than_the_host_has_processors_for_run_at_once() {
    let Some(_turn) = hypervisor() else { return };
    const THREADS: u64 = 300;
    // again: syscall; jmp again
    let (compartment, _text, _page) = with_code(
        SyscallTrap::Target,
        &[0x0F, 0x05, 0xEB, 0xFC],
        Access::READ_WRITE,
    );
    let ready = std::sync::Barrier::new(THREADS as usize);
    std::thread::scope(|scope| {
        for number in 0..THREADS {
            let (compartment, ready) = (&compartment, &ready);
            scope.spawn(move || {
                let mut thread = compartment
                    .thread(CODE_AT, DATA_AT + 0x1000)
                    .expect("a thread");
                thread.set(&[(Reg::R15, Value::Word(number))]).unwrap();
                ready.wait();
                for _ in 0..200 {
                    assert_eq!(thread.run().unwrap(), Exit::Syscall);
                    assert_eq!(thread.get(&[Reg::R15]).unwrap(), [number]);
                }
            });
        }
    });
}

#[test]
fn fr54_the_time_stamp_goes_forward_from_one_processor_to_another() {
    let Some(_turn) = hypervisor() else { return };
    // again: rdtsc; syscall; jmp again
    let (compartment, _text, _page) = with_code(
        SyscallTrap::Target,
        &[0x0F, 0x31, 0x0F, 0x05, 0xEB, 0xFA],
        Access::READ_WRITE,
    );
    let mut threads: Vec<_> = (0..4)
        .map(|_| {
            compartment
                .thread(CODE_AT, DATA_AT + 0x1000)
                .expect("a thread")
        })
        .collect();
    let mut last = 0;
    for _ in 0..1000 {
        for thread in &mut threads {
            assert_eq!(thread.run().unwrap(), Exit::Syscall);
            let half = thread.get(&[Reg::Rdx, Reg::Rax]).unwrap();
            let now = half[0] << 32 | half[1];
            assert!(now > last, "{now} after {last}");
            last = now;
        }
    }
}

/// A processor says by how much its counter is behind the host's, or 0 where that could not be told as near
/// as the slack has room for, as while the computer is busy. Its code then asks its kernel for the time, and
/// that has it looked at again. So the test asks too, as the kernel is asked, and what a processor says of its
/// counter is right each time. Most readings are ones that it says it of: to find out once is enough for the
/// partition, and one that found nothing looks again after twice as many questions as the time before.
#[test]
fn fr49_every_processor_of_every_compartment_counts_with_the_host() {
    let Some(_turn) = hypervisor() else { return };
    use dsx_syscall::counter::{self, Unsure};
    let counter = match counter::of_this_host() {
        Ok(counter) => counter,
        Err(why @ Unsure::Failed(_)) => panic!("{why}"),
        // What the computer is like: its kernel does not use the counter then.
        Err(why) => {
            eprintln!("skipped: {why}");
            return;
        }
    };
    // A process has one compartment at a time, so the second is made after the first is gone.
    for _ in 0..2 {
        // again: rdtscp; mov ebx, ecx; syscall; jmp again. The call spoils ecx.
        let (compartment, _text, _page) = with_code(
            SyscallTrap::Target,
            &[0x0F, 0x01, 0xF9, 0x89, 0xCB, 0x0F, 0x05, 0xEB, 0xF7],
            Access::READ_WRITE,
        );
        let mut threads: Vec<_> = (0..4)
            .map(|_| {
                compartment
                    .thread(CODE_AT, DATA_AT + 0x1000)
                    .expect("a thread")
            })
            .collect();
        // A processor says nothing of its counter before the code asked for the time.
        assert_eq!(threads[0].run().unwrap(), Exit::Syscall);
        assert_eq!(threads[0].get(&[Reg::Rbx]).unwrap(), [0]);
        threads[0].wants_clock();
        // Each way out of the compartment takes longer than the wait after a reading.
        let mut last = 0;
        let mut unknown = 0;
        for round in 0..1000 {
            for thread in &mut threads {
                let before = (counter.now)();
                assert_eq!(thread.run().unwrap(), Exit::Syscall);
                let after = (counter.now)();
                let said = thread.get(&[Reg::Rdx, Reg::Rax, Reg::Rbx]).unwrap();
                if said[2] == 0 {
                    unknown += 1;
                    thread.wants_clock();
                    continue;
                }
                let lag = said[2] & ((1 << counter::LAG_BITS) - 1);
                assert_eq!(
                    said[2] - lag,
                    u64::from((counter.epoch)()),
                    "it is said of a counter from before the computer slept"
                );
                let now = (said[0] << 32 | said[1]) + (lag << counter::LAG_GRAIN);
                assert!(
                    now + counter.slack >= before,
                    "{now} is too far behind {before}"
                );
                assert!(now <= after + counter.slack, "{now} is ahead of {after}");
                assert!(now >= last, "{now} after {last}");
                last = now;
                // Nor does one that stood still for long read an earlier time than the others did.
                if round % 250 == 0 {
                    std::thread::sleep(Duration::from_millis(5));
                }
            }
        }
        let readings = 1000 * threads.len();
        println!("{unknown} of {readings} readings were of a counter that nothing was known of");
        assert!(
            unknown < readings / 2,
            "nothing was known of the counter at {unknown} of {readings} readings, the last time as {}, with \
             {} counts to wait at {} a second",
            counter::untold().map_or("nobody looked".into(), |why| why.to_string()),
            counter.slack,
            counter.frequency
        );
    }
}

#[test]
fn nfr1_a_compartment_that_rests_goes_on_where_it_was() {
    let Some(_turn) = hypervisor() else { return };
    let (compartment, _text, _page) = with_code(SyscallTrap::Target, VECTORS, Access::READ_WRITE);
    let mut threads: Vec<_> = (0..5)
        .map(|number| {
            let mut thread = compartment
                .thread(CODE_AT, DATA_AT + 0x1000)
                .expect("a thread");
            let mut frame = thread.frame().unwrap();
            frame[x86_64::FRAME_FS_BASE] = DATA_AT + number;
            frame[15] = number;
            thread.set_frame(&frame).unwrap();
            assert_eq!(thread.run().unwrap(), Exit::Syscall);
            (number, thread)
        })
        .collect();
    let hour = Duration::from_secs(3600);
    assert!(!compartment.rest(hour).unwrap(), "a thread just ran");
    assert!(compartment.rest(Duration::ZERO).unwrap());
    assert!(compartment.rests());
    assert_eq!(compartment.processors(), 0);
    // Each thread has its registers now, of which most are zeros, and what was in the tables is
    // folded: neither takes what the hypervisor gave and was given for them.
    let takes = compartment.takes();
    assert_eq!((takes.waiting, takes.tables), (5, 0));
    assert!((1..5 * 1536).contains(&takes.registers), "{takes:?}");
    assert!((1..256).contains(&takes.folded), "{takes:?}");
    assert!(
        !compartment.rest(Duration::ZERO).unwrap(),
        "it rests already"
    );

    // One that ends meanwhile and one that is asked to stop do not wake it.
    threads.pop();
    compartment.stop(threads[0].1.place()).unwrap();
    assert!(compartment.rests());
    assert_eq!(threads[0].1.run().unwrap(), Exit::Stopped);
    assert!(!compartment.rests());

    for (number, thread) in &mut threads {
        assert_eq!(thread.run().unwrap(), Exit::Syscall);
        let frame = thread.frame().unwrap();
        assert_eq!(frame[0], 0x42, "thread {number}");
        assert_eq!(frame[15], *number);
        assert_eq!(frame[x86_64::FRAME_FS_BASE], DATA_AT + *number);
    }
}

#[test]
fn fr48_a_stop_after_a_rest_finds_a_thread_whose_processor_another_one_had() {
    let Some(_turn) = hypervisor() else { return };
    let (compartment, _text, _page) = with_code(SyscallTrap::Target, TWO_CALLS, Access::READ_WRITE);
    let some = || -> Vec<_> {
        (0..8)
            .map(|_| {
                let mut thread = compartment
                    .thread(CODE_AT, DATA_AT + 0x1000)
                    .expect("a thread");
                assert_eq!(thread.run().unwrap(), Exit::Syscall);
                thread
            })
            .collect()
    };
    // While another thread runs on the first processor, so on others. The later ones take those of the first.
    // jmp to itself
    let mut turns = Pages::new(2);
    turns.bytes_mut()[..2].copy_from_slice(&[0xEB, 0xFE]);
    let (at, len) = (turns.bytes_mut().as_mut_ptr(), turns.len());
    // SAFETY: the pages outlive the compartment's use of them, which ends with this test.
    unsafe { compartment.attach(DATA_AT + 0x10_0000, at, len, Access::READ_EXECUTE) }.unwrap();
    let (says, place) = std::sync::mpsc::channel();
    let mut first = std::thread::scope(|scope| {
        let runs = scope.spawn(|| {
            let mut busy = compartment
                .thread(DATA_AT + 0x10_0000, DATA_AT + 0x1000)
                .expect("a thread");
            busy.get(&[Reg::Rip]).unwrap();
            says.send(busy.place()).unwrap();
            busy.run().unwrap()
        });
        let place = place.recv().unwrap();
        while compartment.processors() < 2 {
            drop(some());
        }
        let first = some();
        compartment.stop(place).unwrap();
        assert_eq!(runs.join().unwrap(), Exit::Stopped);
        first
    });
    std::thread::sleep(A_WHILE);
    let mut later = some();

    assert!(compartment.rest(Duration::ZERO).unwrap());
    assert_eq!(later[0].run().unwrap(), Exit::Syscall);
    assert_eq!(compartment.processors(), 1);
    for thread in &first {
        compartment.stop(thread.place()).unwrap();
    }
    for thread in &mut first {
        assert_eq!(thread.run().unwrap(), Exit::Stopped);
        assert_eq!(thread.run().unwrap(), Exit::Syscall);
    }
}

#[test]
fn nfr1_what_changes_while_a_compartment_rests_is_so_when_it_runs_again() {
    let Some(_turn) = hypervisor() else { return };
    // syscall; mov rax, [rdi]; syscall
    let code = [0x0F, 0x05, 0x48, 0x8B, 0x07, 0x0F, 0x05];
    let (compartment, _text, mut page) = with_code(SyscallTrap::Target, &code, Access::READ_WRITE);
    page.bytes_mut()[..8].copy_from_slice(&7u64.to_le_bytes());
    let mut other = Pages::new(1);
    other.bytes_mut()[..8].copy_from_slice(&8u64.to_le_bytes());
    const OTHER_AT: u64 = 0x7000_0000;

    let mut threads: Vec<_> = [DATA_AT, OTHER_AT]
        .map(|at| {
            let mut thread = compartment
                .thread(CODE_AT, DATA_AT + 0x1000)
                .expect("a thread");
            assert_eq!(thread.run().unwrap(), Exit::Syscall);
            thread.set(&[(Reg::Rdi, Value::Word(at))]).unwrap();
            (at, thread)
        })
        .into();
    assert!(compartment.rest(Duration::ZERO).unwrap());
    compartment.detach(DATA_AT, page.len()).unwrap();
    // SAFETY: the page outlives the compartment's use of it.
    unsafe {
        let start = other.bytes_mut().as_mut_ptr();
        let attached = compartment.attach(OTHER_AT, start, other.len(), Access::READ_WRITE);
        attached.expect("attached");
    }
    assert!(compartment.rests(), "nobody ran");

    let gone = Exit::Memory {
        address: DATA_AT,
        write: false,
        execute: false,
    };
    assert_eq!(threads[0].1.run().unwrap(), gone);
    assert_eq!(threads[1].1.run().unwrap(), Exit::Syscall);
    assert_eq!(threads[1].1.get(&[Reg::Rax]).unwrap(), [8]);
}

#[test]
fn nfr1_a_compartment_rests_between_the_runs_of_many_threads() {
    let Some(_turn) = hypervisor() else { return };
    // again: inc rbx; mov rax, [rdi]; syscall; jmp again
    let code = [0x48, 0xFF, 0xC3, 0x48, 0x8B, 0x07, 0x0F, 0x05, 0xEB, 0xF6];
    let (compartment, _text, mut page) = with_code(SyscallTrap::Target, &code, Access::READ_WRITE);
    page.bytes_mut()[..8].copy_from_slice(&7u64.to_le_bytes());
    let rested = std::thread::scope(|scope| {
        let threads = [(); 8].map(|()| {
            scope.spawn(|| {
                let mut thread = compartment
                    .thread(CODE_AT, DATA_AT + 0x1000)
                    .expect("a thread");
                thread.set(&[(Reg::Rdi, Value::Word(DATA_AT))]).unwrap();
                for round in 1..=40 {
                    assert_eq!(thread.run().unwrap(), Exit::Syscall);
                    let now = thread.get(&[Reg::Rbx, Reg::Rax]).unwrap();
                    assert_eq!(now, [round, 7]);
                    std::thread::sleep(Duration::from_millis(2));
                }
            })
        });
        let mut rested = 0;
        // One that fails is over too, and the test fails with it.
        while !threads.iter().all(|thread| thread.is_finished()) {
            rested += u32::from(compartment.rest(Duration::ZERO).unwrap());
            std::thread::yield_now();
        }
        rested
    });
    assert!(rested > 5, "it rested {rested} times");
}

#[test]
fn fr54_the_time_stamp_is_the_hosts_before_and_after_a_rest() {
    let Some(_turn) = hypervisor() else { return };
    // again: rdtsc; syscall; jmp again
    let code = [0x0F, 0x31, 0x0F, 0x05, 0xEB, 0xFA];
    let (compartment, _text, _page) = with_code(SyscallTrap::Target, &code, Access::READ_WRITE);
    let mut thread = compartment
        .thread(CODE_AT, DATA_AT + 0x1000)
        .expect("a thread");
    // SAFETY: the instruction reads a counter and nothing else.
    let host = || unsafe { core::arch::x86_64::_rdtsc() };
    // A few thousandths of a second: what the calls that set the counter may take.
    const NEAR: u64 = 10_000_000;
    let mut last = 0;
    for round in 0..4 {
        for _ in 0..100 {
            let before = host();
            assert_eq!(thread.run().unwrap(), Exit::Syscall);
            let after = host();
            let half = thread.get(&[Reg::Rdx, Reg::Rax]).unwrap();
            let now = half[0] << 32 | half[1];
            assert!(now > last, "round {round}: {now} after {last}");
            let near = before - NEAR..=after + NEAR;
            assert!(near.contains(&now), "round {round}: {before} {now} {after}");
            last = now;
        }
        assert!(compartment.rest(Duration::ZERO).unwrap());
    }
}

#[test]
fn nfr1_threads_that_wake_a_compartment_together_do_not_wait_for_each_other() {
    let Some(_turn) = hypervisor() else { return };
    // jmp self
    let code = [0xEB, 0xFE];
    let (compartment, _text, _page) = with_code(SyscallTrap::Target, &code, Access::READ_WRITE);
    const THREADS: usize = 4;
    for _ in 0..20 {
        assert!(compartment.rest(Duration::ZERO).unwrap());
        let start = std::sync::Barrier::new(THREADS);
        let (inside, places) = std::sync::mpsc::channel();
        std::thread::scope(|scope| {
            for _ in 0..THREADS {
                let (compartment, start, inside) = (&compartment, &start, inside.clone());
                scope.spawn(move || {
                    let mut thread = compartment
                        .thread(CODE_AT, DATA_AT + 0x1000)
                        .expect("a thread");
                    inside.send(thread.place()).unwrap();
                    start.wait();
                    assert_eq!(thread.run().unwrap(), Exit::Stopped);
                });
            }
            // Each is stopped while the others still run.
            for _ in 0..THREADS {
                let place = places.recv().unwrap();
                std::thread::sleep(Duration::from_millis(5));
                compartment.stop(place).unwrap();
            }
        });
    }
}

#[test]
fn nfr1_a_compartment_over_pieces_of_a_pool_rests_and_wakes_with_what_the_kernel_wrote() {
    use dsx_memory::{AddressSpace, Change, Pool, PAGE};
    use std::sync::Arc;
    let Some(_turn) = hypervisor() else { return };
    // again: mov rax, [rdi]; syscall; jmp again
    let code = [0x48, 0x8B, 0x07, 0x0F, 0x05, 0xEB, 0xF9];
    let kernels = Pool::create(16 * PAGE).unwrap();
    kernels.commit(0, 2 * PAGE).unwrap();
    kernels.write(0, &code).unwrap();
    let pool = Arc::new(opened(&kernels));
    let compartment = Compartment::new(SyscallTrap::Target).expect("made");
    let mut space = AddressSpace::new(pool.clone());
    let map = |guest, at, access| Change::Map {
        guest,
        pages: 1,
        at,
        access,
    };
    let changes = [
        map(CODE_AT, 0, Access::READ_EXECUTE),
        map(DATA_AT, PAGE, Access::READ_WRITE),
    ];
    space.apply(&compartment, changes).unwrap();
    let mut thread = compartment
        .thread(CODE_AT, DATA_AT + 0x1000)
        .expect("a thread");
    thread.set(&[(Reg::Rdi, Value::Word(DATA_AT))]).unwrap();
    for round in 1..5u64 {
        kernels.write(PAGE, &round.to_le_bytes()).unwrap();
        assert_eq!(thread.run().unwrap(), Exit::Syscall);
        assert_eq!(thread.get(&[Reg::Rax]).unwrap(), [round]);
        assert!(compartment.rest(Duration::ZERO).unwrap());
        if round == 3 {
            let awake = compartment.awake().unwrap();
            assert!(!compartment.rest(Duration::ZERO).unwrap(), "it is in use");
            let mut read = [0; 8];
            pool.read(PAGE, &mut read).unwrap();
            assert_eq!(u64::from_le_bytes(read), round);
            drop(awake);
        }
    }
}

/// Another view of `pool` in this process, as a guest process has it: given each piece of it
/// that is committed now, through a handle of its own.
fn opened(pool: &dsx_memory::Pool) -> dsx_memory::Pool {
    use windows_sys::Win32::Foundation::{DuplicateHandle, DUPLICATE_SAME_ACCESS, HANDLE};
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    let there = dsx_memory::Pool::open(pool.len()).unwrap();
    for at in (0..pool.len()).step_by(dsx_memory::VIEW as usize) {
        let Some((handle, _)) = pool.piece(at) else {
            continue;
        };
        let mut own: HANDLE = std::ptr::null_mut();
        // SAFETY: a second handle of this process to the same piece.
        let done = unsafe {
            DuplicateHandle(
                GetCurrentProcess(),
                handle as HANDLE,
                GetCurrentProcess(),
                &mut own,
                0,
                0,
                DUPLICATE_SAME_ACCESS,
            )
        };
        assert_ne!(done, 0);
        // SAFETY: the handle was made above for this view alone.
        unsafe { there.give(at, own as usize) }.unwrap();
    }
    there
}
