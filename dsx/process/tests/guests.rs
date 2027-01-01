//! The kernel's calls about a guest's processes, answered by host processes: what the kernel
//! takes from an address space is gone for every thread of the process.
//!
//! These need the computer's hypervisor. Where it is off, each test says so and passes without
//! running.
#![cfg(all(windows, target_arch = "x86_64"))]

use dsx_kernel::owners::Owner;
use dsx_kernel::shown::Shown;
use dsx_kernel::spaces::{
    Left, Registers, SocketKind, Spaces, State, Told, Waited, DX, FLAGS, IP, REGISTERS,
};
use dsx_memory::{Access, Pool, PAGE, VIEW};
use dsx_process::ahead::Mode;
use dsx_process::guests::{Guests, KernelMemory};
use dsx_syscall::Compartment;
use std::sync::atomic::AtomicU64;
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

const HOST: &str = env!("CARGO_BIN_EXE_dsx-process-host");
const CODE_AT: u64 = 0x40_0000;
const DATA_AT: u64 = 0x60_0000;
/// Where the pages are in the kernel's memory, behind the two of the queue.
const CODE: u64 = 2 * PAGE;
const DATA: u64 = 3 * PAGE;
const QUEUE_PAGES: u64 = 2;
const SOON: Duration = Duration::from_secs(5);

fn counter(pool: &Pool) -> u64 {
    let mut bytes = [0; 8];
    pool.read(DATA, &mut bytes).unwrap();
    u64::from_le_bytes(bytes)
}

/// A thread adds to a word of its page without end, on one of the kernel's processors. On
/// another, the kernel changes `others` pages elsewhere and takes the page away, and hears
/// that this is settled. From then on the page is the kernel's to use for something else.
fn a_page_taken_away_is_gone(others: u64) {
    if !Compartment::available() {
        eprintln!("skipped: this computer's hypervisor is off");
        return;
    }
    // again: inc qword [DATA_AT]; jmp again
    let code = [0x48, 0xFF, 0x04, 0x25, 0x00, 0x00, 0x60, 0x00, 0xEB, 0xF6];
    let pool = Arc::new(Pool::create(16 * PAGE).unwrap());
    pool.commit(0, 4 * PAGE).unwrap();
    pool.write(CODE, &code).unwrap();
    let guests = Guests::new(HOST.into());
    guests.begin(&pool);
    let space = guests.open(0, QUEUE_PAGES).unwrap();
    guests.map(space, CODE_AT, 1, CODE, Access::READ_EXECUTE);
    guests.map(space, DATA_AT, 1, DATA, Access::READ_WRITE);
    let thread = guests.thread_open(space).unwrap();

    std::thread::scope(|scope| {
        let (left, why) = mpsc::channel();
        let guests = &guests;
        scope.spawn(move || {
            let mut registers: Registers = [0; REGISTERS];
            registers[IP] = CODE_AT;
            registers[FLAGS] = 0x202;
            let nothing = AtomicU64::new(0);
            left.send(guests.run(1, thread, &mut registers, true, &nothing))
        });
        let began = Instant::now();
        while counter(&pool) == 0 && began.elapsed() < SOON {
            std::thread::yield_now();
        }

        for page in 0..others {
            guests.unmap(space, DATA_AT + (1 + page) * PAGE, 1);
        }
        guests.unmap(space, DATA_AT, 1);
        guests.settle(space);
        let settled = counter(&pool);
        std::thread::sleep(Duration::from_millis(20));
        let later = counter(&pool);
        let why = why.recv_timeout(SOON);
        // A thread that still runs is taken out, for the test to end.
        guests.interrupt(1);

        assert_ne!(settled, 0, "the thread never ran");
        assert_eq!(later, settled, "the thread wrote to a page it has no more");
        assert_eq!(
            why,
            Ok(Left::Memory {
                address: DATA_AT,
                access: Access {
                    read: false,
                    write: true,
                    execute: false
                }
            })
        );
    });
    guests.close(space, false);
}

/// Whoever asks what a thread does while a processor runs its code is told so at once: the thread
/// may stay in its code for any time.
#[test]
fn fr48_the_registers_of_a_thread_that_runs_are_not_waited_for() {
    if !Compartment::available() {
        eprintln!("skipped: this computer's hypervisor is off");
        return;
    }
    // again: inc qword [DATA_AT]; jmp again
    let code = [0x48, 0xFF, 0x04, 0x25, 0x00, 0x00, 0x60, 0x00, 0xEB, 0xF6];
    let pool = Arc::new(Pool::create(16 * PAGE).unwrap());
    pool.commit(0, 4 * PAGE).unwrap();
    pool.write(CODE, &code).unwrap();
    let guests = Guests::new(HOST.into());
    guests.begin(&pool);
    let space = guests.open(0, QUEUE_PAGES).unwrap();
    guests.map(space, CODE_AT, 1, CODE, Access::READ_EXECUTE);
    guests.map(space, DATA_AT, 1, DATA, Access::READ_WRITE);
    let thread = guests.thread_open(space).unwrap();

    std::thread::scope(|scope| {
        let (left, why) = mpsc::channel();
        let guests = &guests;
        scope.spawn(move || {
            let mut registers: Registers = [0; REGISTERS];
            registers[IP] = CODE_AT;
            registers[FLAGS] = 0x202;
            let nothing = AtomicU64::new(0);
            left.send(guests.run(1, thread, &mut registers, true, &nothing))
        });
        let began = Instant::now();
        while counter(&pool) == 0 && began.elapsed() < SOON {
            std::thread::yield_now();
        }
        let (tell, told) = mpsc::channel();
        scope.spawn(move || {
            let mut registers: Registers = [0; REGISTERS];
            tell.send(guests.registers(thread, &mut registers))
        });
        let while_it_ran = told.recv_timeout(SOON);
        guests.interrupt(1);
        let why = why.recv_timeout(SOON);
        let mut registers: Registers = [0; REGISTERS];
        let after = guests.registers(thread, &mut registers);

        assert_ne!(counter(&pool), 0, "the thread never ran");
        assert_eq!(while_it_ran, Ok(Told::Held));
        assert_eq!(why, Ok(Left::Interrupt));
        assert_eq!(after, Told::All);
        assert!((CODE_AT..CODE_AT + code.len() as u64).contains(&registers[IP]));
    });
    guests.close(space, false);
}

/// Two processes add to a word of a file that both map, and the file has what they wrote. Then
/// the kernel takes the pages away while both wait in it, and the host may shorten the file.
#[test]
fn fr51_processes_write_a_mapped_file_and_let_go_of_it_while_they_wait() {
    if !Compartment::available() {
        eprintln!("skipped: this computer's hypervisor is off");
        return;
    }
    let path = std::env::temp_dir().join(format!("dsx-mapped-{}", std::process::id()));
    std::fs::write(&path, vec![0; (VIEW + PAGE) as usize]).unwrap();
    let file = std::fs::File::options()
        .read(true)
        .write(true)
        .open(&path)
        .unwrap();
    let word = || std::fs::read(&path).unwrap()[VIEW as usize];
    // again: inc qword [DATA_AT]; syscall; jmp again
    let code = [
        0x48, 0xFF, 0x04, 0x25, 0x00, 0x00, 0x60, 0x00, 0x0F, 0x05, 0xEB, 0xF4,
    ];
    let pool = Arc::new(Pool::with_room(VIEW, 2 * VIEW).unwrap());
    pool.commit(0, VIEW).unwrap();
    let code_page = 2 * QUEUE_PAGES * PAGE;
    pool.write(code_page, &code).unwrap();
    let shown = Shown::new(pool.clone());
    let guests = Guests::new(HOST.into());
    guests.begin(&pool);
    let nothing = AtomicU64::new(0);

    // The file's second piece, which has one page, in the room's second place.
    let piece = 2 * VIEW;
    assert_eq!(shown.show(1, &file, VIEW, piece, true).unwrap(), PAGE);
    let mut registers: Registers = [0; REGISTERS];
    registers[IP] = CODE_AT;
    registers[FLAGS] = 0x202;
    let made: Vec<(u64, u64)> = (0..2)
        .map(|index| {
            let space = guests
                .open(index * QUEUE_PAGES * PAGE, QUEUE_PAGES)
                .unwrap();
            guests.map(space, CODE_AT, 1, code_page, Access::READ_EXECUTE);
            guests.map(space, DATA_AT, 1, piece, Access::READ_WRITE);
            (space, guests.thread_open(space).unwrap())
        })
        .collect();
    for (index, (_, thread)) in made.iter().enumerate() {
        let left = guests.run(0, *thread, &mut registers.clone(), true, &nothing);
        assert_eq!(left, Left::Syscall);
        assert_eq!(usize::from(word()), index + 1);
    }

    for (space, _) in &made {
        guests.unmap(*space, DATA_AT, 1);
    }
    assert!(file.set_len(1).is_err(), "the file is held");
    shown.hide(piece, &guests).unwrap();
    file.set_len(1).unwrap();

    // The page is not there now, and the file can be mapped again as it is by then.
    let (space, thread) = made[0];
    let left = guests.run(0, thread, &mut registers.clone(), false, &nothing);
    assert!(matches!(
        left,
        Left::Memory {
            address: DATA_AT,
            ..
        }
    ));
    assert_eq!(shown.show(1, &file, 0, VIEW, true).unwrap(), PAGE);
    guests.map(space, DATA_AT, 1, VIEW, Access::READ_WRITE);
    let left = guests.run(0, thread, &mut registers.clone(), false, &nothing);
    assert_eq!(left, Left::Syscall);
    assert_eq!(std::fs::read(&path).unwrap(), [1]);

    guests.unmap(space, DATA_AT, 1);
    shown.hide(VIEW, &guests).unwrap();
    for (space, _) in made {
        guests.close(space, false);
    }
    let _ = std::fs::remove_file(&path);
}

/// The kernel closes a process that still has a file mapped, and shortens the file right after.
#[test]
fn fr51_a_file_is_shortened_right_after_a_process_that_mapped_it_is_closed() {
    if !Compartment::available() {
        eprintln!("skipped: this computer's hypervisor is off");
        return;
    }
    let path = std::env::temp_dir().join(format!("dsx-mapped-end-{}", std::process::id()));
    std::fs::write(&path, vec![0; PAGE as usize]).unwrap();
    let file = std::fs::File::options()
        .read(true)
        .write(true)
        .open(&path)
        .unwrap();
    // inc qword [DATA_AT]; syscall
    let code = [0x48, 0xFF, 0x04, 0x25, 0x00, 0x00, 0x60, 0x00, 0x0F, 0x05];
    let pool = Arc::new(Pool::with_room(VIEW, VIEW).unwrap());
    pool.commit(0, VIEW).unwrap();
    pool.write(CODE, &code).unwrap();
    let shown = Shown::new(pool.clone());
    let guests = Guests::new(HOST.into());
    guests.begin(&pool);
    let mut registers: Registers = [0; REGISTERS];
    registers[IP] = CODE_AT;
    registers[FLAGS] = 0x202;
    for index in 2..6 {
        file.set_len(PAGE).unwrap();
        assert_eq!(shown.show(1, &file, 0, VIEW, true).unwrap(), PAGE);
        let space = guests
            .open(index * QUEUE_PAGES * PAGE, QUEUE_PAGES)
            .unwrap();
        guests.map(space, CODE_AT, 1, CODE, Access::READ_EXECUTE);
        guests.map(space, DATA_AT, 1, VIEW, Access::READ_WRITE);
        let thread = guests.thread_open(space).unwrap();
        let left = guests.run(0, thread, &mut registers.clone(), true, &AtomicU64::new(0));
        assert_eq!(left, Left::Syscall);
        guests.close(space, false);
        shown.hide(VIEW, &guests).unwrap();
        file.set_len(0).unwrap();
    }
    let _ = std::fs::remove_file(&path);
}

#[test]
fn fr48_a_page_taken_away_is_gone_for_a_thread_that_runs_meanwhile() {
    a_page_taken_away_is_gone(0);
}

#[test]
fn fr48_a_page_taken_away_is_gone_when_more_changes_wait_than_the_queue_holds() {
    a_page_taken_away_is_gone(600);
}

/// A guest whose processes each add to the word at `DATA_AT` and ask the kernel something, over
/// and over.
struct Adders {
    pool: Arc<Pool>,
    guests: Guests,
}

/// The kernel's page that a test hands out. Those before it are the queues' and the code's.
const PAGE_AT: u64 = 9 * PAGE;

impl Adders {
    fn new() -> Option<Self> {
        if !Compartment::available() {
            eprintln!("skipped: this computer's hypervisor is off");
            return None;
        }
        // again: inc qword [DATA_AT]; syscall; jmp again
        let code = [
            0x48, 0xFF, 0x04, 0x25, 0x00, 0x00, 0x60, 0x00, 0x0F, 0x05, 0xEB, 0xF4,
        ];
        let pool = Arc::new(Pool::create(48 * PAGE).unwrap());
        pool.commit(0, 16 * PAGE).unwrap();
        pool.write(8 * PAGE, &code).unwrap();
        let guests = Guests::new(HOST.into());
        guests.begin(&pool);
        Some(Self { pool, guests })
    }

    fn process(&self, number: u64) -> (u64, u64) {
        let space = self.guests.open(number * 2 * PAGE, QUEUE_PAGES).unwrap();
        self.guests
            .map(space, CODE_AT, 1, 8 * PAGE, Access::READ_EXECUTE);
        (space, self.guests.thread_open(space).unwrap())
    }

    /// Runs the thread from its code's beginning until it leaves it.
    fn add(&self, thread: u64) -> Left {
        let mut registers: Registers = [0; REGISTERS];
        registers[IP] = CODE_AT;
        registers[FLAGS] = 0x202;
        self.guests
            .run(0, thread, &mut registers, true, &AtomicU64::new(0))
    }

    /// The kernel takes the page for a process, as zeros. What is in it is from before.
    fn hand_out(&self, space: u64) {
        self.pool.write(PAGE_AT, &[0xEE; 64]).unwrap();
        let owners = self.guests.owners().unwrap();
        assert!(owners.ready(PAGE_AT));
        owners.set(PAGE_AT, Owner::New);
        self.guests
            .map(space, DATA_AT, 1, PAGE_AT, Access::READ_WRITE);
    }

    fn owner(&self) -> Owner {
        self.guests.owners().unwrap().of(PAGE_AT)
    }

    /// The word in the kernel's memory, after the kernel asked for it.
    fn word(&self) -> u64 {
        self.guests.bring(PAGE_AT, None);
        assert_eq!(self.owner(), Owner::Kernel);
        let mut bytes = [0; 8];
        self.pool.read(PAGE_AT, &mut bytes).unwrap();
        u64::from_le_bytes(bytes)
    }
}

/// A program that makes threads and waits for each to end, some of them two at a time: each has the registers
/// it was given, whichever of the host's threads it is, and the process ends with one waiting.
#[test]
fn nfr4_threads_that_come_after_one_another_each_run_from_their_own_start() {
    let Some(guest) = Adders::new() else {
        return;
    };
    let (space, first) = guest.process(0);
    guest.hand_out(space);
    assert_eq!(guest.add(first), Left::Syscall);
    let threads = || guest.guests.thread_open(space).unwrap();
    for round in 0..6 {
        let both = [threads(), threads()];
        for thread in both {
            assert_eq!(guest.add(thread), Left::Syscall, "round {round}");
        }
        for thread in both {
            assert!(guest.guests.thread_close(thread));
        }
        // One that ends before it ran.
        let never = threads();
        assert!(guest.guests.thread_close(never));
    }
    assert_eq!(guest.add(first), Left::Syscall);
    guest.guests.thread_close(first);
    guest.guests.close(space, false);
}

#[test]
fn fr44_a_new_page_is_the_processs_own_until_the_kernel_touches_it() {
    let Some(guest) = Adders::new() else { return };
    let (space, thread) = guest.process(0);
    guest.hand_out(space);
    let own = Owner::Space {
        space,
        guest: DATA_AT,
    };
    assert_eq!(guest.owner(), own);
    assert_eq!(guest.add(thread), Left::Syscall);
    assert_eq!(guest.add(thread), Left::Syscall);
    assert_eq!(guest.owner(), own);
    assert_eq!(guest.word(), 2);
    // From now on both have the same page.
    assert_eq!(guest.add(thread), Left::Syscall);
    assert_eq!(guest.word(), 3);
    guest.guests.close(space, false);
}

/// What Task Manager shows of a guest process follows what the guest says the process is, and it
/// still does what the kernel asks while it is behind every other program.
#[test]
fn fr44_a_guest_process_has_the_priority_of_its_state() {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{
        GetPriorityClass, GetProcessInformation, OpenProcess, ProcessMemoryPriority,
        ProcessPowerThrottling, BELOW_NORMAL_PRIORITY_CLASS, IDLE_PRIORITY_CLASS,
        MEMORY_PRIORITY_INFORMATION, MEMORY_PRIORITY_NORMAL, MEMORY_PRIORITY_VERY_LOW,
        NORMAL_PRIORITY_CLASS, PROCESS_POWER_THROTTLING_EXECUTION_SPEED,
        PROCESS_POWER_THROTTLING_STATE, PROCESS_QUERY_INFORMATION,
    };
    let Some(guest) = Adders::new() else { return };
    let (space, thread) = guest.process(0);
    guest.hand_out(space);
    let pid = guest.guests.host_ids()[&space];
    // The class, whether it is in the efficiency mode, and the priority of its memory. The host is
    // told of the mode either way: of a process that says nothing it decides by itself.
    let has = || unsafe {
        let process = OpenProcess(PROCESS_QUERY_INFORMATION, 0, pid);
        let mut throttling = PROCESS_POWER_THROTTLING_STATE {
            Version: 1,
            ControlMask: 0,
            StateMask: 0,
        };
        let mut memory = MEMORY_PRIORITY_INFORMATION { MemoryPriority: 0 };
        let size = size_of_val(&throttling) as u32;
        let told = GetProcessInformation(
            process,
            ProcessPowerThrottling,
            (&raw mut throttling).cast(),
            size,
        );
        assert_ne!(told, 0, "{}", std::io::Error::last_os_error());
        let size = size_of_val(&memory) as u32;
        let told = GetProcessInformation(
            process,
            ProcessMemoryPriority,
            (&raw mut memory).cast(),
            size,
        );
        assert_ne!(told, 0, "{}", std::io::Error::last_os_error());
        let class = GetPriorityClass(process);
        CloseHandle(process);
        let said = throttling.ControlMask & PROCESS_POWER_THROTTLING_EXECUTION_SPEED;
        assert_ne!(said, 0, "the host is left to decide how fast it runs");
        let saves = throttling.StateMask & PROCESS_POWER_THROTTLING_EXECUTION_SPEED != 0;
        (class, saves, memory.MemoryPriority)
    };
    assert_eq!(
        has(),
        (NORMAL_PRIORITY_CLASS, false, MEMORY_PRIORITY_NORMAL)
    );
    guest.guests.state(space, State::Background);
    let low = (BELOW_NORMAL_PRIORITY_CLASS, true, MEMORY_PRIORITY_NORMAL);
    assert_eq!(has(), low);
    guest.guests.state(space, State::Cached);
    assert_eq!(has(), (IDLE_PRIORITY_CLASS, true, MEMORY_PRIORITY_VERY_LOW));
    assert_eq!(guest.add(thread), Left::Syscall);
    assert_eq!(guest.word(), 1);
    guest.guests.state(space, State::Front);
    assert_eq!(
        has(),
        (NORMAL_PRIORITY_CLASS, false, MEMORY_PRIORITY_NORMAL)
    );
    guest.guests.close(space, false);
}

#[link(name = "ntdll")]
extern "system" {
    /// Stops every thread of `process`.
    fn NtSuspendProcess(process: windows_sys::Win32::Foundation::HANDLE) -> i32;
    /// Has them go on.
    fn NtResumeProcess(process: windows_sys::Win32::Foundation::HANDLE) -> i32;
}

/// One thread stands for a processor of the kernel's here. A process that is asked for a socket and
/// says nothing, as every thread of it stands still, holds the task that waits for it. On the same
/// processor another process makes its socket and runs, and the first is killed.
#[test]
fn nfr5_a_process_that_stands_still_when_asked_for_a_socket_holds_its_own_task_alone() {
    use windows_sys::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0};
    use windows_sys::Win32::System::Threading::{
        OpenProcess, WaitForSingleObject, PROCESS_SUSPEND_RESUME, PROCESS_SYNCHRONIZE,
    };
    const KIND: SocketKind = SocketKind {
        ipv6: false,
        datagrams: false,
        echoes: false,
    };
    let Some(guest) = Adders::new() else { return };
    let (wake, wakes) = mpsc::channel();
    let wake = Mutex::new(wake);
    guest.guests.on_wake(Box::new(move || {
        let _ = wake.lock().unwrap().send(());
    }));
    let (silent, other) = (guest.process(0), guest.process(1));
    guest.hand_out(other.0);
    let pid = guest.guests.host_ids()[&silent.0];
    // SAFETY: a process of this test's own.
    let process = unsafe { OpenProcess(PROCESS_SUSPEND_RESUME | PROCESS_SYNCHRONIZE, 0, pid) };
    assert!(!process.is_null(), "{}", std::io::Error::last_os_error());
    // SAFETY: as above.
    assert!(unsafe { NtSuspendProcess(process) } >= 0);
    let (tell, told) = mpsc::channel();
    let went = std::thread::scope(|scope| {
        let guest = &guest;
        scope.spawn(move || {
            let guests = &guest.guests;
            assert!(!guests.make_socket(silent.1, KIND).unwrap());
            assert_eq!(guests.wait(silent.1, 7), Waited::Kept);

            // As many as a call takes, of both kinds, and no more.
            let ipv6 = SocketKind { ipv6: true, ..KIND };
            let both = || {
                guests.make_several(other.1, KIND, 2).unwrap()
                    && guests.make_several(other.1, ipv6, 1).unwrap()
            };
            while !both() {
                while guests.wait(other.1, 8) != Waited::Asked {
                    wakes.recv().unwrap();
                    let mut woken = [0; 4];
                    let count = guests.woken(&mut woken);
                    assert!(woken[..count].iter().all(|&it| it == 8));
                }
            }
            for kind in [KIND, ipv6, KIND] {
                dsx_kernel::links::give_up(guests.socket(other.1, kind).unwrap(), false);
            }
            for kind in [KIND, ipv6] {
                let none = guests.socket(other.1, kind).unwrap_err();
                assert_eq!(none.kind(), std::io::ErrorKind::WouldBlock);
            }
            assert_eq!(guest.add(other.1), Left::Syscall);

            assert!(guests.unwait(silent.1, 7));
            assert!(!guests.thread_close(silent.1));
            guests.close(silent.0, false);
            tell.send(()).unwrap();
        });
        let went = told.recv_timeout(SOON);
        if went.is_err() {
            // For the test to end.
            // SAFETY: as above.
            unsafe { NtResumeProcess(process) };
        }
        went
    });
    went.expect("the processor waited for a process that stands still");
    // SAFETY: as above, and the handle is closed once.
    let ended = unsafe {
        let ended = WaitForSingleObject(process, SOON.as_millis() as u32);
        CloseHandle(process);
        ended
    };
    assert_eq!(ended, WAIT_OBJECT_0, "the process was not ended");
    guest.guests.close(other.0, false);
}

/// Windows hands a low class down to a child, so the kernel's process may have been started behind
/// every other program, and so may each process it starts. They have what the guest says all the
/// same.
#[test]
fn fr44_a_guest_process_has_its_own_priority_whatever_started_the_kernel() {
    use std::os::windows::process::CommandExt;
    use windows_sys::Win32::System::Threading::IDLE_PRIORITY_CLASS;
    let run = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "fr44_a_guest_process_has_the_priority_of_its_state",
            "--exact",
        ])
        .creation_flags(IDLE_PRIORITY_CLASS)
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&run.stdout);
    assert!(run.status.success(), "{said}");
    assert!(said.contains("1 passed"), "{said}");
}

#[test]
fn fr44_the_thread_that_waits_in_the_kernel_brings_its_processs_page() {
    let Some(guest) = Adders::new() else { return };
    let ((space, thread), (_, other)) = (guest.process(0), guest.process(1));
    guest.hand_out(space);
    assert_eq!(guest.add(thread), Left::Syscall);
    guest.guests.bring(PAGE_AT, Some(thread));
    assert_eq!(guest.word(), 1);
    // The call it waits in is answered as if nothing had been asked of it meanwhile.
    let mut registers: Registers = [0; REGISTERS];
    let left = guest
        .guests
        .run(0, thread, &mut registers, false, &AtomicU64::new(0));
    assert_eq!(left, Left::Syscall);
    assert_eq!(guest.word(), 2);

    // A thread of another process cannot, and the page comes all the same.
    guest.guests.unmap(space, DATA_AT, 1);
    guest.guests.drop_pages(PAGE_AT, 1);
    guest.hand_out(space);
    assert_eq!(guest.add(thread), Left::Syscall);
    guest.guests.bring(PAGE_AT, Some(other));
    assert_eq!(guest.word(), 1);
}

/// The kernel's memory is committed when it is first touched. A process touches it through a view
/// of its own, where nobody answers.
#[test]
fn nfr1_a_process_has_pages_of_memory_the_kernel_never_touched() {
    let Some(guest) = Adders::new() else { return };
    let (space, thread) = guest.process(0);
    let read = |at: u64| {
        let mut bytes = [0; 8];
        guest.pool.read(at, &mut bytes).unwrap();
        u64::from_le_bytes(bytes)
    };
    // One the process writes in its own memory, which comes to the kernel's, and one that is
    // the kernel's from the start.
    for (at, owner) in [(20 * PAGE, Owner::New), (40 * PAGE, Owner::Kernel)] {
        let owners = guest.guests.owners().unwrap();
        assert!(owners.ready(at));
        owners.set(at, owner);
        guest.guests.map(space, DATA_AT, 1, at, Access::READ_WRITE);
        assert_eq!(guest.add(thread), Left::Syscall);
        guest.guests.bring(at, None);
        assert_eq!(read(at), 1);
        guest.guests.unmap(space, DATA_AT, 1);
    }
}

#[test]
fn fr44_a_page_another_process_has_too_is_the_same_page_for_both() {
    let Some(guest) = Adders::new() else { return };
    let ((maker, first), (made, second)) = (guest.process(0), guest.process(1));
    guest.hand_out(maker);
    assert_eq!(guest.add(first), Left::Syscall);
    guest
        .guests
        .map(made, DATA_AT, 1, PAGE_AT, Access::READ_WRITE);
    assert_eq!(guest.owner(), Owner::Kernel);
    assert_eq!(guest.add(second), Left::Syscall);
    assert_eq!(guest.add(first), Left::Syscall);
    assert_eq!(guest.word(), 3);
    guest.guests.close(maker, true);
    guest.guests.close(made, false);
}

#[test]
fn fr44_what_a_process_wrote_outlives_it_when_another_has_the_page() {
    let Some(guest) = Adders::new() else { return };
    let (space, thread) = guest.process(0);
    guest.hand_out(space);
    assert_eq!(guest.add(thread), Left::Syscall);
    guest.guests.unmap(space, DATA_AT, 1);
    guest.guests.thread_close(thread);
    guest.guests.close(space, true);
    assert_eq!(guest.word(), 1);
}

/// The host ends a guest process, as its user can, and the kernel hears nothing of it. What was in
/// its page is lost, and is not taken for zeros: another process that has the page too comes back to
/// the kernel for it, and has it once the kernel filled it again.
#[test]
fn fr51_a_page_whose_process_the_host_ended_is_the_kernels_to_fill_again() {
    use windows_sys::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0};
    use windows_sys::Win32::System::Threading::{
        OpenProcess, TerminateProcess, WaitForSingleObject, PROCESS_SYNCHRONIZE, PROCESS_TERMINATE,
    };
    let Some(guest) = Adders::new() else { return };
    let ((space, thread), (other, second)) = (guest.process(0), guest.process(1));
    guest.hand_out(space);
    assert_eq!(guest.add(thread), Left::Syscall);
    // The other one runs already, with nothing at the page's address.
    assert!(matches!(guest.add(second), Left::Memory { .. }));
    // SAFETY: plain calls on a process of this test's own, whose handle is closed after them.
    unsafe {
        let access = PROCESS_TERMINATE | PROCESS_SYNCHRONIZE;
        let process = OpenProcess(access, 0, guest.guests.host_ids()[&space]);
        assert_ne!(TerminateProcess(process, 1), 0);
        assert_eq!(WaitForSingleObject(process, 5000), WAIT_OBJECT_0);
        CloseHandle(process);
    }

    let show = || {
        (guest.guests).map(other, DATA_AT, 1, PAGE_AT, Access::READ_WRITE);
        guest.add(second)
    };
    let left = show();
    assert_eq!(guest.owner(), Owner::Lost);
    assert!(
        matches!(
            left,
            Left::Memory {
                address: DATA_AT,
                ..
            }
        ),
        "the other process had a page of zeros: {left:?}"
    );
    guest.guests.bring(PAGE_AT, Some(second));
    assert_eq!(guest.owner(), Owner::Lost);
    // As the kernel reads a page of a file anew.
    guest.pool.write(PAGE_AT, &41u64.to_le_bytes()).unwrap();
    guest.guests.owners().unwrap().set(PAGE_AT, Owner::Kernel);
    assert_eq!(show(), Left::Syscall);
    assert_eq!(guest.word(), 42);
    guest.guests.close(space, false);
    guest.guests.close(other, false);
}

#[test]
fn fr44_a_freed_page_holds_nothing_of_the_process_that_had_it() {
    let Some(guest) = Adders::new() else { return };
    let (space, thread) = guest.process(0);
    for _ in 0..3 {
        guest.hand_out(space);
        assert_eq!(guest.add(thread), Left::Syscall);
        guest.guests.unmap(space, DATA_AT, 1);
        guest.guests.drop_pages(PAGE_AT, 1);
        assert_eq!(guest.owner(), Owner::Kernel);
    }
    guest.hand_out(space);
    assert_eq!(guest.add(thread), Left::Syscall);
    assert_eq!(guest.word(), 1);
    guest.guests.close(space, false);
}

/// The kernel frees a page of a process that is closing while the host brings that process's
/// pages, and fills it with a file's bytes at once. The bring does not write over them.
#[test]
fn fr44_a_page_freed_while_its_process_closes_keeps_what_the_kernel_puts_in_it() {
    let Some(guest) = Adders::new() else { return };
    let file = [0x5A; 64];
    for _ in 0..50 {
        let (space, thread) = guest.process(0);
        guest.hand_out(space);
        assert_eq!(guest.add(thread), Left::Syscall);
        guest.guests.thread_close(thread);
        let start = std::sync::Barrier::new(2);
        std::thread::scope(|scope| {
            let (guest, start) = (&guest, &start);
            scope.spawn(move || {
                start.wait();
                guest.guests.close(space, true);
            });
            start.wait();
            guest.guests.drop_pages(PAGE_AT, 1);
            guest.pool.write(PAGE_AT, &file).unwrap();
        });
        let mut there = [0; 64];
        guest.pool.read(PAGE_AT, &mut there).unwrap();
        assert_eq!(
            there, file,
            "the closing process's bring wrote over a page the kernel had freed"
        );
    }
}

#[test]
fn fr44_a_new_page_for_a_program_that_does_not_run_yet_is_zeros_in_the_kernels_memory() {
    let Some(guest) = Adders::new() else { return };
    let space = guest.guests.open(0, QUEUE_PAGES).unwrap();
    guest.hand_out(space);
    assert_eq!(guest.owner(), Owner::Kernel);
    let mut there = [1; 64];
    guest.pool.read(PAGE_AT, &mut there).unwrap();
    assert_eq!(there, [0; 64]);
    guest.guests.close(space, false);
}

impl Adders {
    /// The word at `at` of the kernel's memory, read where the host keeps it, or `None` when the
    /// host did not read it there.
    fn own_word(&self, at: u64) -> Option<u64> {
        let mut bytes = [0u8; 8];
        // SAFETY: eight bytes of this function's own, to be written.
        let read = unsafe { (self.guests).own_bytes(at, bytes.as_mut_ptr(), 8, false) };
        read.then(|| u64::from_le_bytes(bytes))
    }

    /// Writes the word at `at` where the host keeps it. `false` when the host did not.
    fn set_own_word(&self, at: u64, word: u64) -> bool {
        let mut bytes = word.to_le_bytes();
        // SAFETY: eight bytes of this function's own, to be read.
        unsafe { (self.guests).own_bytes(at, bytes.as_mut_ptr(), 8, true) }
    }
}

/// What the kernel copies to and from a process (a read or write call, a signal's frame) stays in
/// the process's own memory, where the host counts it as the process's.
#[test]
fn fr44_the_kernel_reads_and_writes_a_processs_own_page_where_it_is() {
    let Some(guest) = Adders::new() else { return };
    let (space, thread) = guest.process(0);
    guest.hand_out(space);
    assert_eq!(guest.add(thread), Left::Syscall);
    assert_eq!(guest.own_word(PAGE_AT), Some(1));
    assert!(guest.set_own_word(PAGE_AT, 41));
    assert_eq!(guest.add(thread), Left::Syscall);
    assert_eq!(guest.own_word(PAGE_AT), Some(42));
    let own = Owner::Space {
        space,
        guest: DATA_AT,
    };
    assert_eq!(guest.owner(), own);
    // A page that is the kernel's is not read there.
    assert_eq!(guest.own_word(PAGE_AT + PAGE), None);
    guest.guests.close(space, false);
}

/// A process at rest was told to give a page back, and does that once its code runs again. The kernel
/// reads and writes its other pages where they are meanwhile, and none comes into the kernel's memory for it.
#[test]
fn x_nfr7_the_pages_of_a_process_at_rest_are_in_reach_after_one_was_given_back() {
    let Some(guest) = Adders::new() else { return };
    let (space, thread) = guest.process(0);
    guest.hand_out(space);
    let owners = guest.guests.owners().unwrap();
    let other = PAGE_AT + PAGE;
    owners.set(other, Owner::New);
    (guest.guests).map(space, DATA_AT + PAGE, 1, other, Access::READ_WRITE);
    assert_eq!(guest.add(thread), Left::Syscall);
    for word in [1, 42] {
        guest.guests.unmap(space, DATA_AT + PAGE, 1);
        guest.guests.drop_pages(other, 1);
        assert_eq!(guest.own_word(PAGE_AT), Some(word));
        assert!(guest.set_own_word(PAGE_AT, 41));
        assert_eq!(guest.add(thread), Left::Syscall);
        // There is one to give back once more.
        owners.set(other, Owner::New);
        (guest.guests).map(space, DATA_AT + PAGE, 1, other, Access::READ_WRITE);
    }
    guest.guests.close(space, false);
}

/// Much that the kernel copies at once goes to pages that lie side by side in the process's memory. It
/// ends with the last byte before a page that is not the process's, however many come after it, and the
/// kernel is told how many bytes that were: the count a program's read returns is made of it.
#[test]
fn nfr4_the_kernel_copies_side_by_side_pages_of_a_process_up_to_one_that_is_not_its() {
    const PAGES: u64 = 6;
    const INTO: u64 = 100;
    let Some(guest) = Adders::new() else { return };
    let (space, _) = guest.process(0);
    let owners = guest.guests.owners().unwrap();
    // The page before the last stays the kernel's.
    for page in (0..PAGES).filter(|page| *page != PAGES - 2) {
        let at = PAGE_AT + page * PAGE;
        assert!(owners.ready(at));
        owners.set(at, Owner::New);
        let access = Access::READ_WRITE;
        (guest.guests).map(space, DATA_AT + page * PAGE, 1, at, access);
    }
    let len = PAGES * PAGE - 2 * INTO;
    let there = (PAGES - 2) * PAGE - INTO;
    let copy = |bytes: &mut [u8], write| {
        let len = bytes.len() as u64;
        // SAFETY: the bytes are the caller's own.
        unsafe { (guest.guests).own_run(PAGE_AT + INTO, bytes.as_mut_ptr(), len, write) }
    };
    let written: Vec<u8> = (0..len).map(|at| (at / 7 % 251) as u8 + 1).collect();
    assert_eq!(copy(&mut written.clone(), true), there);
    let mut read = vec![0xEE; len as usize];
    assert_eq!(copy(&mut read, false), there);
    let there = there as usize;
    assert!(read[..there] == written[..there], "other bytes came back");
    assert!(read[there..].iter().all(|&byte| byte == 0xEE), "it went on");
    // What ends inside a page is done to its last byte.
    assert_eq!(copy(&mut read[..there - 9], false), there as u64 - 9);
    let mut kernels = [0; 8];
    (guest.pool.read(PAGE_AT + (PAGES - 2) * PAGE, &mut kernels)).unwrap();
    assert_eq!(kernels, [0; 8], "a page of the kernel's was written");

    // A page goes away: what is copied next ends before it.
    guest.guests.unmap(space, DATA_AT + PAGE, 1);
    guest.guests.drop_pages(PAGE_AT + PAGE, 1);
    guest.guests.settle(space);
    let done = copy(&mut read, false);
    assert!(
        done == PAGE - INTO || done == 0,
        "{done} bytes of a page that is gone"
    );
    guest.guests.close(space, false);
    assert_eq!(copy(&mut read, false), 0, "the process is gone");
}

/// A page the process has not touched yet is zeros where it will be, also for the kernel.
#[test]
fn fr44_the_kernel_reads_a_new_page_of_a_process_as_zeros() {
    let Some(guest) = Adders::new() else { return };
    let (space, _) = guest.process(0);
    guest.hand_out(space);
    assert_eq!(guest.own_word(PAGE_AT), Some(0));
    guest.guests.close(space, false);
}

/// The place of a page the process gave back holds what it held until the process has applied
/// that. The process does so before the kernel reads there, which never finds what the page held.
#[test]
fn fr44_the_kernel_reaches_no_place_whose_memory_is_still_to_go_back() {
    let Some(guest) = Adders::new() else { return };
    let (space, thread) = guest.process(0);
    guest.hand_out(space);
    assert_eq!(guest.add(thread), Left::Syscall);
    guest.guests.unmap(space, DATA_AT, 1);
    guest.guests.drop_pages(PAGE_AT, 1);
    guest.hand_out(space);
    assert_eq!(guest.own_word(PAGE_AT), Some(0), "what the page held");
    assert_eq!(guest.add(thread), Left::Syscall);
    assert_eq!(guest.own_word(PAGE_AT), Some(1));
    guest.guests.close(space, false);
}

/// A process that writes to a page it shares, or may only read, gets a copy of its own. The copy
/// is in its own memory from the start, and the kernel never holds it: in a debug build the
/// kernel's memory for the page is shut, and touching it there would fault.
#[test]
fn fr44_a_copy_for_one_process_is_in_its_own_memory() {
    let Some(guest) = Adders::new() else { return };
    let (space, thread) = guest.process(0);
    let (from, to) = (PAGE_AT + PAGE, PAGE_AT);
    guest.pool.commit(from, PAGE).unwrap();
    guest.pool.write(from, &7u64.to_le_bytes()).unwrap();
    guest.pool.write(to, &[0xEE; 64]).unwrap();
    assert!(guest.guests.own_copy(to, from, thread));
    assert!(matches!(guest.owner(), Owner::Space { space: whose, .. } if whose == space));
    assert_eq!(guest.own_word(to), Some(7));
    // What the kernel had there before is not held beside it.
    guest.pool.shut(to, PAGE, false).unwrap();
    let mut before = [1; 64];
    guest.pool.read(to, &mut before).unwrap();
    assert_eq!(before, [0; 64]);
    guest.pool.shut(to, PAGE, true).unwrap();
    guest.guests.map(space, DATA_AT, 1, to, Access::READ_WRITE);
    assert_eq!(guest.add(thread), Left::Syscall);
    assert_eq!(guest.own_word(to), Some(8));
    guest.guests.close(space, false);
}

/// A process's page is copied to another of its own, as a collector of garbage moves what it keeps.
/// The copy has what the page held then, and each is written alone after.
#[test]
fn fr44_a_copy_of_a_processs_own_page_is_in_its_memory_too() {
    let Some(guest) = Adders::new() else { return };
    let (space, thread) = guest.process(0);
    guest.hand_out(space);
    assert_eq!(guest.add(thread), Left::Syscall);
    let copy = PAGE_AT + PAGE;
    assert!(guest.guests.own_copy(copy, PAGE_AT, thread));
    guest
        .guests
        .map(space, DATA_AT, 1, copy, Access::READ_WRITE);
    assert_eq!(guest.add(thread), Left::Syscall);
    assert_eq!(guest.own_word(copy), Some(2));
    assert_eq!(guest.own_word(PAGE_AT), Some(1));
    guest.guests.close(space, false);
}

/// The page that such a copy goes to may be new, with nothing in the kernel's memory: the process makes
/// the copy, and the kernel holds nothing of it. One that no process can make stays new.
#[test]
fn nfr4_a_new_page_is_filled_with_a_processs_own_without_the_kernels_memory() {
    let Some(guest) = Adders::new() else { return };
    let (space, thread) = guest.process(0);
    let (copy, shared) = (PAGE_AT + PAGE, PAGE_AT + 2 * PAGE);
    let owners = guest.guests.owners().unwrap();
    guest.hand_out(space);
    assert_eq!(guest.add(thread), Left::Syscall);
    assert!(owners.ready(copy));
    owners.set(copy, Owner::New);
    // What the kernel has itself is the kernel's to copy.
    guest.pool.commit(shared, PAGE).unwrap();
    assert!(!guest.guests.own_copy(copy, shared, thread));
    assert_eq!(owners.of(copy), Owner::New);
    assert!(guest.guests.own_copy(copy, PAGE_AT, thread));
    assert!(matches!(owners.of(copy), Owner::Space { space: whose, .. } if whose == space));
    guest
        .guests
        .map(space, DATA_AT, 1, copy, Access::READ_WRITE);
    assert_eq!(guest.add(thread), Left::Syscall);
    assert_eq!(guest.own_word(copy), Some(2));
    assert_eq!(guest.own_word(PAGE_AT), Some(1));
    guest.guests.close(space, false);
}

/// What each part of a write to a page that a process shares takes: the test prints the times, and
/// checks only that each copy is right.
#[test]
fn nfr4_the_parts_of_a_write_to_a_shared_page_are_timed() {
    const ROUNDS: usize = 500;
    const STATE_AT: u64 = 24 * PAGE;
    let Some(guest) = Adders::new() else { return };
    let (space, thread) = guest.process(0);
    let (from, to) = (PAGE_AT + PAGE, PAGE_AT);
    guest.pool.commit(from, PAGE).unwrap();
    guest.pool.write(from, &7u64.to_le_bytes()).unwrap();
    let mut took: Vec<(&str, Vec<Duration>)> = Vec::new();
    for _ in 0..ROUNDS {
        let mut part = 0;
        let mut timed = |what, act: &mut dyn FnMut()| {
            let began = Instant::now();
            act();
            let one = began.elapsed();
            if took.len() == part {
                took.push((what, Vec::new()));
            }
            took[part].1.push(one);
            part += 1;
        };
        guest
            .guests
            .map(space, DATA_AT, 1, from, Access::READ_EXECUTE);
        timed("the shared page attached, and a write refused", &mut || {
            assert!(matches!(guest.add(thread), Left::Memory { .. }));
        });
        timed("a write refused again", &mut || {
            assert!(matches!(guest.add(thread), Left::Memory { .. }));
        });
        timed("the copy", &mut || {
            assert!(guest.guests.own_copy(to, from, thread));
        });
        timed("the shared page taken away, and the copy said", &mut || {
            guest.guests.unmap(space, DATA_AT, 1);
            guest.guests.settle(space);
            guest.guests.map(space, DATA_AT, 1, to, Access::READ_WRITE);
        });
        timed("both done by the process, and its write", &mut || {
            assert_eq!(guest.add(thread), Left::Syscall);
        });
        timed("a write to the page once more, and a call", &mut || {
            assert_eq!(guest.add(thread), Left::Syscall);
        });
        // What a signal's handler takes besides two calls and the copies of its frame.
        let mut registers: Registers = [0; REGISTERS];
        timed("all registers asked for", &mut || {
            guest.guests.registers(thread, &mut registers);
        });
        let mut state = (0, 0);
        timed("the extended state taken", &mut || {
            state = (guest.guests.extended(thread, STATE_AT, 4 * PAGE)).unwrap();
        });
        timed("the extended state given back", &mut || {
            assert!(guest.guests.set_extended(thread, STATE_AT, state.0));
        });
        let mut bytes = [0u8; 960];
        timed("960 bytes read from the page", &mut || {
            // SAFETY: the bytes are this test's own.
            assert!(unsafe { (guest.guests).own_bytes(to, bytes.as_mut_ptr(), 960, false) });
        });
        timed("960 bytes written to the page", &mut || {
            // SAFETY: as above.
            assert!(unsafe { (guest.guests).own_bytes(to, bytes.as_mut_ptr(), 960, true) });
        });
        assert_eq!(guest.own_word(to), Some(9));
        guest.guests.unmap(space, DATA_AT, 1);
        guest.guests.drop_pages(to, 1);
        timed("the copy given back, and a page not there", &mut || {
            assert!(matches!(guest.add(thread), Left::Memory { .. }));
        });
        // A new page of its own beside it, which nothing is copied into.
        guest.hand_out(space);
        timed("a new page attached and written", &mut || {
            assert_eq!(guest.add(thread), Left::Syscall);
        });
        guest.guests.unmap(space, DATA_AT, 1);
        guest.guests.drop_pages(to, 1);
        assert!(matches!(guest.add(thread), Left::Memory { .. }));
    }
    println!("nanoseconds, 10th/100, median, 90th/100:");
    for (what, times) in &mut took {
        times.sort();
        let at = |hundredths: usize| times[ROUNDS * hundredths / 100].as_nanos();
        println!("{:>9}{:>9}{:>9}  {what}", at(10), at(50), at(90));
    }
    guest.guests.close(space, false);
}

/// The kernel filled a page for one process in its own memory, from a file the host cannot read
/// for it, and then has the page be that process's: a copy of the page into itself. What the
/// process finds is what the kernel wrote, and the kernel's memory for it is free again.
#[test]
fn fr44_a_page_the_kernel_filled_moves_into_the_memory_of_its_process() {
    let Some(guest) = Adders::new() else { return };
    let (space, thread) = guest.process(0);
    guest.pool.commit(PAGE_AT, PAGE).unwrap();
    guest.pool.write(PAGE_AT, &7u64.to_le_bytes()).unwrap();
    assert!(guest.guests.own_copy(PAGE_AT, PAGE_AT, thread));
    assert!(matches!(guest.owner(), Owner::Space { space: whose, .. } if whose == space));
    assert_eq!(guest.own_word(PAGE_AT), Some(7));
    guest.pool.shut(PAGE_AT, PAGE, false).unwrap();
    let mut before = [1; 64];
    guest.pool.read(PAGE_AT, &mut before).unwrap();
    assert_eq!(before, [0; 64]);
    guest.pool.shut(PAGE_AT, PAGE, true).unwrap();
    guest
        .guests
        .map(space, DATA_AT, 1, PAGE_AT, Access::READ_WRITE);
    assert_eq!(guest.add(thread), Left::Syscall);
    assert_eq!(guest.own_word(PAGE_AT), Some(8));
    guest.guests.close(space, false);
}

/// The kernel copies a page for a process that writes to it, and lets go of the copy without
/// mapping it when another thread changed the mapping meanwhile. It is the first page of its own
/// the process ever had. The next page there is zeros all the same.
#[test]
fn fr44_a_copy_that_was_never_mapped_leaves_nothing_in_the_next_page() {
    let Some(guest) = Adders::new() else { return };
    let (space, thread) = guest.process(0);
    let from = PAGE_AT + PAGE;
    guest.pool.commit(from, PAGE).unwrap();
    guest.pool.write(from, &7u64.to_le_bytes()).unwrap();
    assert!(guest.guests.own_copy(PAGE_AT, from, thread));
    guest.guests.drop_pages(PAGE_AT, 1);
    guest.hand_out(space);
    assert_eq!(guest.add(thread), Left::Syscall);
    assert_eq!(guest.own_word(PAGE_AT), Some(1));
    guest.guests.close(space, false);
}

/// The pieces of the kernel's memory that no process was given are the kernel's own, and are
/// told apart from those processes share, so that each counts once; one that goes counts no more.
#[test]
fn nfr1_the_kernels_own_pieces_are_told_apart_from_those_processes_share() {
    let Some(guest) = Adders::new() else { return };
    let (space, thread) = guest.process(0);
    // The code adds to the word at `DATA_AT`, so a page is there, as the process's own.
    guest.hand_out(space);
    assert_eq!(guest.add(thread), Left::Syscall);
    guest.pool.commit(32 * PAGE, PAGE).unwrap();
    let shared = KernelMemory {
        alone: VIEW,
        shared: VIEW,
        own: 0,
    };
    assert_eq!(
        guest.guests.memory(),
        shared,
        "the queue's and the code's piece is shared"
    );
    guest.pool.give_back(32 * PAGE, VIEW).unwrap();
    assert_eq!(
        guest.guests.memory(),
        KernelMemory {
            alone: 0,
            shared: VIEW,
            own: 0
        }
    );
}

/// A piece that the kernel keeps for pages of one process alone counts as that process's own
/// while no other process was given it, and as shared once one is; one the kernel lets go of
/// counts as before.
#[test]
fn nfr1_a_piece_of_one_process_alone_counts_as_its_own() {
    let Some(guest) = Adders::new() else { return };
    let (space, thread) = guest.process(0);
    // The code adds to the word at `DATA_AT`, so a page is there, as the process's own.
    guest.hand_out(space);
    assert_eq!(guest.add(thread), Left::Syscall);
    guest.guests.own_piece(0, Some(space));
    assert_eq!(
        guest.guests.memory(),
        KernelMemory {
            alone: 0,
            shared: 0,
            own: VIEW
        },
        "the piece holds the pages of the one process given it"
    );
    let (made, other) = guest.process(1);
    // A page of the other process's own, in the same piece.
    let page = PAGE_AT + PAGE;
    let owners = guest.guests.owners().unwrap();
    assert!(owners.ready(page));
    owners.set(page, Owner::New);
    guest.guests.map(made, DATA_AT, 1, page, Access::READ_WRITE);
    assert_eq!(guest.add(other), Left::Syscall);
    assert_eq!(
        guest.guests.memory(),
        KernelMemory {
            alone: 0,
            shared: VIEW,
            own: 0
        },
        "another process was given the piece"
    );
    guest.guests.own_piece(0, None);
    assert_eq!(
        guest.guests.memory(),
        KernelMemory {
            alone: 0,
            shared: VIEW,
            own: 0
        }
    );
}

/// Asks `look` again until it says yes, and says whether it did in time. What it looks at is another
/// process's, which nothing tells this test of.
fn comes_to_be(look: impl Fn() -> bool) -> bool {
    let until = Instant::now() + SOON;
    while !look() {
        if Instant::now() > until {
            return false;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    true
}

/// A piece of the kernel's memory as this test has it by itself, also once the pool let go of it.
struct OwnView(*mut u64);

impl OwnView {
    fn of(pool: &Pool, piece: u64) -> OwnView {
        use windows_sys::Win32::System::Memory::{MapViewOfFile, FILE_MAP_WRITE};
        let (section, _) = pool.piece(piece).unwrap();
        // SAFETY: the pool has the piece, so the handle is a section's. The view keeps the
        // section when the pool closes its handle.
        let view = unsafe { MapViewOfFile(section as _, FILE_MAP_WRITE, 0, 0, 0) };
        assert!(!view.Value.is_null(), "{}", std::io::Error::last_os_error());
        OwnView(view.Value.cast())
    }

    /// Writes `word` at the piece's byte `at`, a multiple of 8.
    fn write(&self, at: usize, word: u64) {
        // SAFETY: the view has the whole piece, and the guest's code does not use this word.
        unsafe { self.0.add(at / 8).write_volatile(word) };
    }
}

impl Drop for OwnView {
    fn drop(&mut self) {
        use windows_sys::Win32::System::Memory::{UnmapViewOfFile, MEMORY_MAPPED_VIEW_ADDRESS};
        let view = MEMORY_MAPPED_VIEW_ADDRESS {
            Value: self.0.cast(),
        };
        // SAFETY: the view this made, which nobody uses any more.
        unsafe { UnmapViewOfFile(view) };
    }
}

/// Whether process `pid` shows memory whose bytes 64 on are `mark`, as the host says which memory
/// of others it has.
fn shows_mark(pid: u32, mark: u64) -> bool {
    use windows_sys::Win32::System::Memory::MEM_MAPPED;
    has_word(pid, mark, |kind| kind == MEM_MAPPED, VIEW, 64)
}

/// Whether process `pid` has a page of any memory that begins with `mark`.
fn holds_mark(pid: u32, mark: u64) -> bool {
    has_word(pid, mark, |_| true, PAGE, 0)
}

/// Whether process `pid` has `mark` in its memory of a kind that `of` takes, `into` bytes into one of
/// the pieces of `step` bytes there.
fn has_word(pid: u32, mark: u64, of: impl Fn(u32) -> bool, step: u64, into: usize) -> bool {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Diagnostics::Debug::ReadProcessMemory;
    use windows_sys::Win32::System::Memory::{
        VirtualQueryEx, MEMORY_BASIC_INFORMATION, MEM_COMMIT,
    };
    use windows_sys::Win32::System::Threading::{
        OpenProcess, PROCESS_QUERY_INFORMATION, PROCESS_VM_READ,
    };
    // SAFETY: each call gets memory of this function's to write to, and a process that is asked
    // for what it has and changed in nothing.
    unsafe {
        let process = OpenProcess(PROCESS_QUERY_INFORMATION | PROCESS_VM_READ, 0, pid);
        assert!(!process.is_null(), "{}", std::io::Error::last_os_error());
        let (mut at, mut found) = (0usize, false);
        let mut region: MEMORY_BASIC_INFORMATION = std::mem::zeroed();
        while !found
            && VirtualQueryEx(process, at as _, &mut region, size_of_val(&region))
                == size_of_val(&region)
        {
            if region.State == MEM_COMMIT && of(region.Type) {
                // A view may be of several pieces side by side.
                for piece in (0..region.RegionSize).step_by(step as usize) {
                    let from = region.BaseAddress as usize + piece + into;
                    let mut word = 0u64;
                    let read = (&raw mut word).cast();
                    if ReadProcessMemory(process, from as _, read, 8, std::ptr::null_mut()) != 0 {
                        found |= word == mark;
                    }
                }
            }
            at = region.BaseAddress as usize + region.RegionSize;
        }
        CloseHandle(process);
        found
    }
}

/// The host has a piece of the kernel's memory back only once no process shows it any more. One
/// whose threads all wait in the kernel lets go of it all the same, and runs on as before.
#[test]
fn nfr1_a_process_that_waits_lets_go_of_a_piece_the_kernel_freed() {
    let Some(guest) = Adders::new() else { return };
    let (space, thread) = guest.process(0);
    let piece = 2 * VIEW;
    guest.pool.commit(piece, PAGE).unwrap();
    let mark = 0x7E57_ED00_0000_0000 | u64::from(std::process::id());
    guest.pool.write(piece + 64, &mark.to_le_bytes()).unwrap();
    guest
        .guests
        .map(space, DATA_AT, 1, piece, Access::READ_WRITE);
    assert_eq!(guest.add(thread), Left::Syscall);
    let shows = || shows_mark(guest.guests.host_ids()[&space], mark);
    assert!(shows());
    guest.guests.unmap(space, DATA_AT, 1);
    let own = OwnView::of(&guest.pool, piece);
    let gone = guest.pool.give_back(piece, VIEW).unwrap();
    assert_eq!(gone.len(), 1);
    // The bytes went with the pages, and who still has the piece has whatever it holds now.
    own.write(64, mark);
    assert!(shows(), "nothing told the process yet");
    guest.guests.pieces_gone(&gone);
    assert!(comes_to_be(|| !shows()), "the process keeps the piece");

    guest.hand_out(space);
    assert_eq!(guest.add(thread), Left::Syscall);
    assert_eq!(guest.own_word(PAGE_AT), Some(1));
    guest.guests.close(space, false);
}

/// A page of a process's own that the kernel frees while its threads all wait goes back too, as the
/// kernel gives the host its free memory.
#[test]
fn nfr1_a_process_that_waits_gives_back_its_own_page_that_was_freed() {
    let Some(guest) = Adders::new() else { return };
    let (space, thread) = guest.process(0);
    guest.hand_out(space);
    assert_eq!(guest.add(thread), Left::Syscall);
    let mark = 0x7E57_0300_0000_0000 | u64::from(std::process::id());
    assert!(guest.set_own_word(PAGE_AT, mark));
    // The host is asked for what the process has: a read of the kernel's would have the page go.
    let holds = || holds_mark(guest.guests.host_ids()[&space], mark);
    assert!(holds());
    guest.guests.unmap(space, DATA_AT, 1);
    guest.guests.drop_pages(PAGE_AT, 1);
    guest.hand_out(space);
    assert!(holds(), "nothing told the process yet");
    guest.guests.pieces_gone(&[]);
    assert!(comes_to_be(|| !holds()), "the process keeps the page");
    assert_eq!(guest.own_word(PAGE_AT), Some(0));
    guest.guests.close(space, false);
}

/// Runs `count` programs one after another, each a process of its own that a program in the space
/// `maker` makes and that ends with its first call, and gives how long each took from the kernel's
/// beginning of it until its first instruction had run.
fn short_programs(guests: &Guests, pool: &Pool, maker: u64, count: usize) -> Vec<Duration> {
    // syscall
    pool.write(CODE, &[0x0F, 0x05]).unwrap();
    let nothing = AtomicU64::new(0);
    (0..count)
        .map(|_| {
            pool.write(0, &[0; (QUEUE_PAGES * PAGE) as usize]).unwrap();
            let began = Instant::now();
            let space = guests.open(0, QUEUE_PAGES).unwrap();
            guests.begins(space, maker, None);
            guests.map(space, CODE_AT, 1, CODE, Access::READ_EXECUTE);
            let thread = guests.thread_open(space).unwrap();
            let mut registers: Registers = [0; REGISTERS];
            registers[IP] = CODE_AT;
            registers[FLAGS] = 0x202;
            let left = guests.run(1, thread, &mut registers, true, &nothing);
            let took = began.elapsed();
            assert!(matches!(left, Left::Syscall), "{left:?}");
            guests.leaves(space, maker);
            guests.thread_close(thread);
            guests.close(space, false);
            // The queue's pages are the next one's once the host has ended the process.
            while guests.leaving() {
                std::thread::sleep(Duration::from_millis(1));
            }
            took
        })
        .collect()
}

#[test]
fn x_fr23_a_process_made_ahead_runs_the_program_it_is_told_of() {
    if !Compartment::available() {
        eprintln!("skipped: this computer's hypervisor is off");
        return;
    }
    // Without a word of it the process is the one of the child before.
    let with = |mode| Guests::new(HOST.into()).with_ahead(mode);
    for (guests, kept) in [(with(Mode::All), 0), (Guests::new(HOST.into()), 3)] {
        let pool = Arc::new(Pool::create(16 * PAGE).unwrap());
        pool.commit(0, 4 * PAGE).unwrap();
        guests.begin(&pool);
        guests.on_wake(Box::new(|| {}));
        short_programs(&guests, &pool, u64::MAX, 4);
        let counts = guests.made_ahead();
        assert_eq!((counts.used, counts.begun), (2, 2), "{counts:?}");
        assert_eq!((counts.made, counts.kept), (3, kept), "{counts:?}");
        guests.rests();
        assert_eq!(guests.made_ahead().wrong, 1);
    }
}

/// How long 50 short programs in a row take to start, with their processes made ahead and without. It
/// only prints: a computer that does something else meanwhile takes longer.
#[test]
fn x_fr23_the_time_of_fifty_short_programs_in_a_row_is_said() {
    if !Compartment::available() {
        eprintln!("skipped: this computer's hypervisor is off");
        return;
    }
    for mode in [Mode::Off, Mode::Begun, Mode::All, Mode::TakenOver] {
        let pool = Arc::new(Pool::create(16 * PAGE).unwrap());
        pool.commit(0, 4 * PAGE).unwrap();
        let guests = Guests::new(HOST.into()).with_ahead(mode);
        guests.begin(&pool);
        guests.on_wake(Box::new(|| {}));
        let mut took = short_programs(&guests, &pool, u64::MAX, 50);
        let whole: Duration = took.iter().sum();
        took.sort();
        eprintln!(
            "50 short programs in a row, made ahead {mode:?}: {} us in all, median {} us, longest \
             {} us, {:?}",
            whole.as_micros(),
            took[25].as_micros(),
            took[49].as_micros(),
            guests.made_ahead()
        );
    }
}

/// How long a process takes to go on with a new program, from the kernel's asking until the new
/// program's first instruction had run, against the time of a new process for it that
/// [`x_fr23_the_time_of_fifty_short_programs_in_a_row_is_said`] prints. The old program leaves nothing
/// but its code behind, 100 pages of the kernel's memory, or 100 of the process's own. It only prints.
#[test]
fn x_fr23_the_time_of_fifty_new_programs_in_one_process_is_said() {
    const PAGES: u64 = 100;
    /// Behind the queues of the old program and the new one.
    const CODE: u64 = 2 * QUEUE_PAGES * PAGE;
    const DATA: u64 = 8 * PAGE;
    if !Compartment::available() {
        eprintln!("skipped: this computer's hypervisor is off");
        return;
    }
    // syscall; mov ecx, 100; mov eax, DATA_AT; again: inc qword [rax]; add rax, 4096; dec ecx;
    // jnz again; syscall
    let code = [
        0x0F, 0x05, 0xB9, 100, 0, 0, 0, 0xB8, 0x00, 0x00, 0x60, 0x00, 0x48, 0xFF, 0x00, 0x48, 0x05,
        0x00, 0x10, 0x00, 0x00, 0xFF, 0xC9, 0x75, 0xF3, 0x0F, 0x05,
    ];
    for (left, pages, own) in [
        ("nothing", 0, false),
        ("100 pages of the kernel's memory", PAGES, false),
        ("100 pages of the process's own", PAGES, true),
    ] {
        let pool = Arc::new(Pool::create(DATA + PAGES * PAGE).unwrap());
        pool.commit(0, DATA + PAGES * PAGE).unwrap();
        pool.write(CODE, &code).unwrap();
        let guests = Guests::new(HOST.into()).with_ahead(Mode::Off);
        guests.begin(&pool);
        let open = |queue: u64| {
            let at = queue * QUEUE_PAGES * PAGE;
            pool.write(at, &[0; (QUEUE_PAGES * PAGE) as usize]).unwrap();
            let space = guests.open(at, QUEUE_PAGES).unwrap();
            guests.map(space, CODE_AT, 1, CODE, Access::READ_EXECUTE);
            space
        };
        let nothing = AtomicU64::new(0);
        let runs = |thread: u64, from: u64| {
            let mut registers: Registers = [0; REGISTERS];
            registers[IP] = from;
            registers[FLAGS] = 0x202;
            let left = guests.run(1, thread, &mut registers, true, &nothing);
            assert!(matches!(left, Left::Syscall), "{left:?}");
        };
        let mut space = open(0);
        let thread = guests.thread_open(space).unwrap();
        runs(thread, CODE_AT);
        let mut took: Vec<Duration> = (1..=50)
            .map(|round| {
                if pages != 0 {
                    for page in 0..pages {
                        let at = DATA + page * PAGE;
                        if own {
                            let owners = guests.owners().unwrap();
                            assert!(owners.ready(at));
                            owners.set(at, Owner::New);
                        }
                        guests.map(space, DATA_AT + page * PAGE, 1, at, Access::READ_WRITE);
                    }
                    runs(thread, CODE_AT + 2);
                }
                let next = open(round % 2);
                let began = Instant::now();
                guests.pass(space, next, thread);
                runs(thread, CODE_AT);
                let took = began.elapsed();
                assert_eq!(guests.host_ids().len(), 1, "it has another process");
                guests.close(space, false);
                if own {
                    guests.free_owners(DATA, pages * PAGE);
                }
                space = next;
                took
            })
            .collect();
        guests.close(space, false);
        took.sort();
        eprintln!(
            "50 new programs in one process, the old one left {left}: median {} us, 90th {} us, \
             longest {} us",
            took[25].as_micros(),
            took[45].as_micros(),
            took[49].as_micros()
        );
    }
}

/// The pages each child of [`Children`] has at `DATA_AT`.
const CHILD_PAGES: u64 = 100;
/// The program that makes the children of [`Children`].
const MAKER: u64 = u64::MAX;

/// Children of one program, one after another, whose process is the next one's once they ended.
struct Children {
    pool: Arc<Pool>,
    guests: Guests,
    made: std::cell::Cell<u64>,
    /// What the children write, which is nowhere else in this computer's memory.
    mark: u64,
}

struct Child {
    space: u64,
    thread: u64,
    pid: u32,
}

impl Children {
    /// Behind the queues, one after another for as many children.
    const QUEUES: u64 = 4;
    const CODE: u64 = Self::QUEUES * QUEUE_PAGES * PAGE;
    const DATA: u64 = Self::CODE + PAGE;
    /// Where each part of the code begins: writes the mark to every page, ors a word of each, and reads
    /// one page alone, which every 16 bytes from there on do.
    const WRITES: u64 = CODE_AT;
    const READS: u64 = CODE_AT + 0x40;
    const TOUCHES: u64 = CODE_AT + 0x100;

    fn new() -> Option<Self> {
        if !Compartment::available() {
            eprintln!("skipped: this computer's hypervisor is off");
            return None;
        }
        let since = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
        let mark = 0x7E57_0000_0000_0000 | since.unwrap().as_nanos() as u64 >> 16;
        // The mark is not in the code itself, which the next child has too.
        // mov ecx, 100; mov eax, DATA_AT; mov rdx, !mark; not rdx; again: mov [rax], rdx; add rax, 4096;
        // dec ecx; jnz again; movq xmm3, rdx; mov rbx, rdx; syscall
        let mut code = vec![0xB9, CHILD_PAGES as u8, 0, 0, 0, 0xB8, 0, 0, 0x60, 0];
        code.extend([0x48, 0xBA]);
        code.extend((!mark).to_le_bytes());
        code.extend([
            0x48, 0xF7, 0xD2, 0x48, 0x89, 0x10, 0x48, 0x05, 0, 0x10, 0, 0, 0xFF, 0xC9, 0x75, 0xF3,
        ]);
        code.extend([0x66, 0x48, 0x0F, 0x6E, 0xDA, 0x48, 0x89, 0xD3, 0x0F, 0x05]);
        code.resize((Self::READS - CODE_AT) as usize, 0xCC);
        // xor edx, edx; mov ecx, 100; mov eax, DATA_AT; again: or rdx, [rax]; add rax, 4096;
        // dec ecx; jnz again; syscall
        code.extend([0x31, 0xD2, 0xB9, CHILD_PAGES as u8, 0, 0, 0]);
        code.extend([0xB8, 0, 0, 0x60, 0]);
        code.extend([
            0x48, 0x0B, 0x10, 0x48, 0x05, 0, 0x10, 0, 0, 0xFF, 0xC9, 0x75, 0xF3, 0x0F, 0x05,
        ]);
        code.resize((Self::TOUCHES - CODE_AT) as usize, 0xCC);
        for page in 0..CHILD_PAGES {
            // mov rax, [the page]; syscall
            code.extend([0x48, 0xA1]);
            code.extend((DATA_AT + page * PAGE).to_le_bytes());
            code.extend([0x0F, 0x05, 0xCC, 0xCC, 0xCC, 0xCC]);
        }
        let len = Self::DATA + CHILD_PAGES * PAGE;
        let pool = Arc::new(Pool::create(len.next_multiple_of(VIEW)).unwrap());
        pool.commit(0, len).unwrap();
        pool.write(Self::CODE, &code).unwrap();
        let guests = Guests::new(HOST.into()).with_ahead(Mode::TakenOver);
        guests.begin(&pool);
        // Who waits for a process here is told by its bell.
        guests.on_wake(Box::new(|| {}));
        Some(Self {
            pool,
            guests,
            made: Default::default(),
            mark,
        })
    }

    /// The kernel begins a child of `maker`, whose first thread waits to run.
    fn begins(&self, maker: u64) -> Child {
        let number = self.made.replace(self.made.get() + 1);
        let queue = number % Self::QUEUES * QUEUE_PAGES * PAGE;
        let nothing = [0; (QUEUE_PAGES * PAGE) as usize];
        self.pool.write(queue, &nothing).unwrap();
        let space = self.guests.open(queue, QUEUE_PAGES).unwrap();
        self.guests.begins(space, maker, None);
        self.guests
            .map(space, CODE_AT, 1, Self::CODE, Access::READ_EXECUTE);
        let thread = self.guests.thread_open(space).unwrap();
        let pid = self.guests.host_ids()[&space];
        Child { space, thread, pid }
    }

    /// Runs the child from `from` on, and says why it left and what it had in its third argument.
    fn runs(&self, child: &Child, from: u64) -> (Left, u64) {
        let mut registers: Registers = [0; REGISTERS];
        registers[IP] = from;
        registers[FLAGS] = 0x202;
        let nothing = AtomicU64::new(0);
        let left = (self.guests).run(1, child.thread, &mut registers, true, &nothing);
        (left, registers[DX])
    }

    /// The child has its pages, as its own memory or as the kernel's.
    fn gives(&self, child: &Child, own: bool) {
        let owners = self.guests.owners().unwrap();
        for page in 0..CHILD_PAGES {
            let at = Self::DATA + page * PAGE;
            assert!(owners.ready(at));
            // The kernel says whose a page is whenever it hands one out. What the last child had is
            // lost until then.
            owners.set(at, if own { Owner::New } else { Owner::Kernel });
            self.guests.map(
                child.space,
                DATA_AT + page * PAGE,
                1,
                at,
                Access::READ_WRITE,
            );
        }
    }

    /// The child writes the mark to pages that it has as its own memory.
    fn writes(&self, child: &Child) {
        self.gives(child, true);
        assert_eq!(self.runs(child, Self::WRITES), (Left::Syscall, self.mark));
    }

    /// The kernel lets go of the child, which ended `by_itself`. Whether its process is kept.
    fn ends(&self, child: Child, by_itself: bool) -> bool {
        let kept = by_itself && self.guests.leaves(child.space, MAKER);
        self.guests.thread_close(child.thread);
        self.guests.close(child.space, false);
        self.guests.free_owners(Self::DATA, CHILD_PAGES * PAGE);
        // Its queue is another's in a while.
        while self.guests.leaving() {
            std::thread::sleep(Duration::from_millis(1));
        }
        kept
    }

    /// Two children of the maker came and went, so that the process of the second is there for a third.
    /// The second wrote the mark. Its process.
    fn two(&self) -> u32 {
        let first = self.begins(MAKER);
        assert!(!self.ends(first, true), "nobody knows that more come");
        let second = self.begins(MAKER);
        self.writes(&second);
        let pid = second.pid;
        assert!(self.ends(second, true), "the process is not kept");
        pid
    }
}

/// Another process of this computer, looked at.
struct Looked(windows_sys::Win32::Foundation::HANDLE);

impl Looked {
    fn at(pid: u32) -> Self {
        use windows_sys::Win32::System::Threading::{
            OpenProcess, PROCESS_QUERY_INFORMATION, PROCESS_SUSPEND_RESUME, PROCESS_SYNCHRONIZE,
            PROCESS_VM_READ,
        };
        let rights = PROCESS_QUERY_INFORMATION
            | PROCESS_VM_READ
            | PROCESS_SUSPEND_RESUME
            | PROCESS_SYNCHRONIZE;
        // SAFETY: it only opens the process.
        let process = unsafe { OpenProcess(rights, 0, pid) };
        assert!(!process.is_null(), "{}", std::io::Error::last_os_error());
        Self(process)
    }

    fn ended(&self) -> bool {
        use windows_sys::Win32::{
            Foundation::WAIT_OBJECT_0, System::Threading::WaitForSingleObject,
        };
        // SAFETY: the handle is this value's own.
        unsafe { WaitForSingleObject(self.0, 0) == WAIT_OBJECT_0 }
    }

    /// How many handles it has, and how many bytes of memory of its own.
    fn holds(&self) -> (u32, usize) {
        use windows_sys::Win32::System::ProcessStatus::{
            GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS_EX,
        };
        use windows_sys::Win32::System::Threading::GetProcessHandleCount;
        let mut handles = 0;
        // SAFETY: both write to what is this function's, of the size they are told.
        unsafe {
            let mut memory: PROCESS_MEMORY_COUNTERS_EX = std::mem::zeroed();
            let size = size_of_val(&memory) as u32;
            assert_ne!(GetProcessHandleCount(self.0, &mut handles), 0);
            let told = GetProcessMemoryInfo(self.0, (&raw mut memory).cast(), size);
            assert_ne!(told, 0, "{}", std::io::Error::last_os_error());
            (handles, memory.PrivateUsage)
        }
    }

    /// How often `word` is in the memory the process may write, at any address.
    fn has(&self, word: u64) -> usize {
        self.places(word).len()
    }

    /// Where `word`, which is not 0, is in the memory the process may write, at any address.
    fn places(&self, word: u64) -> Vec<usize> {
        use windows_sys::Win32::System::Memory::{
            MEM_COMMIT, PAGE_EXECUTE_READWRITE, PAGE_GUARD, PAGE_READWRITE, PAGE_WRITECOPY,
        };
        /// So much is passed over at once where there are only zeros, as in most memory.
        const STEP: usize = 256;
        let zeros = [0; STEP + 7];
        let (word, mut found, mut at) = (word.to_le_bytes(), Vec::new(), 0);
        while let Some(region) = self.region(at) {
            let base = region.BaseAddress as usize;
            at = base + region.RegionSize;
            let writes = PAGE_READWRITE | PAGE_WRITECOPY | PAGE_EXECUTE_READWRITE;
            if region.State != MEM_COMMIT
                || region.Protect & writes == 0
                || region.Protect & PAGE_GUARD != 0
            {
                continue;
            }
            let bytes = self.reads(base, region.RegionSize);
            for start in (0..bytes.len()).step_by(STEP) {
                // With the words that begin in this step and end in the next.
                let step = &bytes[start..bytes.len().min(start + STEP + 7)];
                if *step == zeros[..step.len()] {
                    continue;
                }
                let begins = step.windows(8).enumerate();
                let there = begins.filter(|(_, bytes)| *bytes == word);
                found.extend(there.map(|(into, _)| base + start + into));
            }
        }
        found
    }

    /// The pages from `at` on that are alike, as the host knows them. `None` behind the last ones.
    fn region(
        &self,
        at: usize,
    ) -> Option<windows_sys::Win32::System::Memory::MEMORY_BASIC_INFORMATION> {
        let mut region = Default::default();
        let size = size_of_val(&region);
        // SAFETY: the call writes to what is this function's, of the size it is told.
        let told = unsafe {
            windows_sys::Win32::System::Memory::VirtualQueryEx(self.0, at as _, &mut region, size)
        };
        (told == size).then_some(region)
    }

    /// The bytes from `at` on, as many of `len` as could be read.
    fn reads(&self, at: usize, len: usize) -> Vec<u8> {
        use windows_sys::Win32::System::Diagnostics::Debug::ReadProcessMemory;
        let (mut bytes, mut read) = (vec![0u8; len], 0);
        // SAFETY: the call writes to what is this function's, no more than its length.
        unsafe { ReadProcessMemory(self.0, at as _, bytes.as_mut_ptr().cast(), len, &mut read) };
        bytes.truncate(read);
        bytes
    }

    /// What is at `at`, in words: whose memory it is, and the 64 bytes before it and from it on.
    fn tells(&self, at: usize) -> String {
        use windows_sys::Win32::System::Memory::{MEM_IMAGE, MEM_MAPPED, MEM_PRIVATE};
        // First: whatever asks the process for more may change it.
        let around: Vec<String> = [at - 64, at]
            .iter()
            .map(|&from| {
                let bytes = self.reads(from, 64);
                let words = bytes.chunks_exact(8);
                let words = words.map(|word| u64::from_le_bytes(word.try_into().unwrap()));
                let words: Vec<String> = words.map(|word| format!("{word:x}")).collect();
                words.join(" ")
            })
            .collect();
        let Some(region) = self.region(at) else {
            return format!("{at:#x}, which is gone");
        };
        let (base, whole) = (region.BaseAddress as usize, region.AllocationBase as usize);
        let kind = match region.Type {
            MEM_PRIVATE => match self.stack_at(at) {
                Some(stack) => stack,
                None if self.heaps().contains(&whole) => "a heap".into(),
                None => "its own memory, no thread's stack and not the first part of a heap".into(),
            },
            MEM_MAPPED => format!("a view of {}", self.file_at(at)),
            MEM_IMAGE => format!("the module {}", self.file_at(at)),
            other => format!("memory of kind {other:#x}"),
        };
        format!(
            "{at:#x}: {kind}; {:#x} into {} KiB of protection {:#x}, {:#x} into what was reserved at \
             {whole:#x}\n      before: {}\n      from it: {}",
            at - base,
            region.RegionSize >> 10,
            region.Protect,
            at - whole,
            around[0],
            around[1],
        )
    }

    /// The file whose pages are at `at`.
    fn file_at(&self, at: usize) -> String {
        use windows_sys::Win32::System::ProcessStatus::K32GetMappedFileNameW;
        let mut name = [0; 512];
        // SAFETY: the call writes to what is this function's, no more than its length.
        let len = unsafe { K32GetMappedFileNameW(self.0, at as _, name.as_mut_ptr(), 512) };
        match len {
            0 => "no file".into(),
            len => String::from_utf16_lossy(&name[..len as usize]),
        }
    }

    /// Where each of the process's heaps begins.
    fn heaps(&self) -> Vec<usize> {
        use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
        use windows_sys::Win32::System::Diagnostics::ToolHelp::{
            CreateToolhelp32Snapshot, Heap32ListFirst, Heap32ListNext, HEAPLIST32,
            TH32CS_SNAPHEAPLIST,
        };
        use windows_sys::Win32::System::Threading::GetProcessId;
        let mut heaps = Vec::new();
        // SAFETY: the list is this function's to close, and each call writes to what is this function's, of
        // the size that it says.
        unsafe {
            let list = CreateToolhelp32Snapshot(TH32CS_SNAPHEAPLIST, GetProcessId(self.0));
            if list == INVALID_HANDLE_VALUE {
                return heaps;
            }
            let mut heap: HEAPLIST32 = std::mem::zeroed();
            heap.dwSize = size_of_val(&heap) as _;
            let mut more = Heap32ListFirst(list, &mut heap);
            while more != 0 {
                heaps.push(heap.th32HeapID as usize);
                more = Heap32ListNext(list, &mut heap);
            }
            CloseHandle(list);
        }
        heaps
    }

    /// Whose stack `at` is in, how far from its top, and whether a function has that place now.
    fn stack_at(&self, at: usize) -> Option<String> {
        use windows_sys::Wdk::System::Threading::{
            NtQueryInformationThread, ThreadBasicInformation,
        };
        use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
        use windows_sys::Win32::System::Diagnostics::Debug::{
            GetThreadContext, CONTEXT, CONTEXT_CONTROL_AMD64,
        };
        use windows_sys::Win32::System::Diagnostics::ToolHelp::{
            CreateToolhelp32Snapshot, Thread32First, Thread32Next, TH32CS_SNAPTHREAD, THREADENTRY32,
        };
        use windows_sys::Win32::System::Threading::{
            GetProcessId, OpenThread, ResumeThread, SuspendThread, THREAD_GET_CONTEXT,
            THREAD_QUERY_INFORMATION, THREAD_SUSPEND_RESUME,
        };
        /// The host writes the registers to an aligned place.
        #[repr(C, align(16))]
        struct Aligned(CONTEXT);

        let mut ids = Vec::new();
        // SAFETY: as in `heaps`.
        unsafe {
            let list = CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0);
            if list == INVALID_HANDLE_VALUE {
                return None;
            }
            let mut entry: THREADENTRY32 = std::mem::zeroed();
            entry.dwSize = size_of_val(&entry) as u32;
            let mut more = Thread32First(list, &mut entry);
            while more != 0 {
                if entry.th32OwnerProcessID == GetProcessId(self.0) {
                    ids.push(entry.th32ThreadID);
                }
                more = Thread32Next(list, &mut entry);
            }
            CloseHandle(list);
        }
        ids.into_iter().find_map(|id| {
            let rights = THREAD_QUERY_INFORMATION | THREAD_GET_CONTEXT | THREAD_SUSPEND_RESUME;
            // The second of these words says where the thread's block is, whose second and third say from
            // where down to where its stack is.
            let mut about = [0usize; 6];
            // SAFETY: the registers are plain numbers. The thread is opened and closed here, it goes on
            // once its registers are read, and each call writes to what is this function's.
            let pointer = unsafe {
                let thread = OpenThread(rights, 0, id);
                if thread.is_null() {
                    return None;
                }
                let into = about.as_mut_ptr().cast();
                let size = size_of_val(&about) as u32;
                let none = std::ptr::null_mut();
                NtQueryInformationThread(thread, ThreadBasicInformation, into, size, none);
                let mut registers: Aligned = std::mem::zeroed();
                registers.0.ContextFlags = CONTEXT_CONTROL_AMD64;
                if SuspendThread(thread) != u32::MAX {
                    GetThreadContext(thread, &mut registers.0);
                    ResumeThread(thread);
                }
                CloseHandle(thread);
                registers.0.Rsp as usize
            };
            let block = self.reads(about[1], 24);
            let word = |index: usize| {
                let bytes = block.get(index * 8..index * 8 + 8)?;
                Some(usize::from_le_bytes(bytes.try_into().unwrap()))
            };
            let (top, low) = (word(1)?, word(2)?);
            (low..top).contains(&at).then(|| {
                let place = match pointer {
                    0 => "its stack pointer is not known".into(),
                    pointer if at >= pointer => {
                        format!("{:#x} above its stack pointer, in use", at - pointer)
                    }
                    pointer => format!("{:#x} below its stack pointer, free", pointer - at),
                };
                format!(
                    "the stack of thread {id}, {:#x} from its top, {place}",
                    top - at
                )
            })
        })
    }
}

impl Drop for Looked {
    fn drop(&mut self) {
        // SAFETY: the handle is this value's own, and is closed once.
        unsafe { windows_sys::Win32::Foundation::CloseHandle(self.0) };
    }
}

#[test]
fn x_fr23_the_next_child_faults_where_the_last_one_had_memory_and_new_memory_is_zeros() {
    let Some(children) = Children::new() else {
        return;
    };
    let mut process = children.two();
    // The last child had memory of its own, and then the kernel's.
    for own in [true, false] {
        let next = children.begins(MAKER);
        assert_eq!(next.pid, process, "it has another process");
        for page in 0..CHILD_PAGES {
            let (left, _) = children.runs(&next, Children::TOUCHES + page * 16);
            let address = DATA_AT + page * PAGE;
            assert!(
                matches!(left, Left::Memory { address: at, access } if at == address && access.read),
                "it reached {address:#x}: {left:?}"
            );
        }
        children.gives(&next, true);
        assert_eq!(children.runs(&next, Children::READS), (Left::Syscall, 0));
        assert!(children.ends(next, true));

        let last = children.begins(MAKER);
        assert_eq!(last.pid, process);
        children.gives(&last, own);
        let wrote = children.runs(&last, Children::WRITES);
        assert_eq!(wrote, (Left::Syscall, children.mark));
        process = last.pid;
        assert!(children.ends(last, true));
    }
    let after = children.begins(MAKER);
    assert_eq!(after.pid, process);
    let (left, _) = children.runs(&after, Children::TOUCHES);
    assert!(matches!(left, Left::Memory { .. }), "{left:?}");
    children.ends(after, false);
    let counts = children.guests.made_ahead();
    assert_eq!((counts.kept, counts.used), (5, 5), "{counts:?}");
}

/// The whole memory that the process may write is looked through, its stacks and its heap too, and so is
/// every piece of the kernel's memory that it shows. One child after another writes the mark, and each time it
/// is looked for once the next one has the process: what a stack still has differs from time to time.
#[test]
fn x_fr23_nothing_of_the_last_child_is_anywhere_in_its_process() {
    const TIMES: usize = 20;
    let mut left = Vec::new();
    for own in [true, false] {
        let Some(children) = Children::new() else {
            return;
        };
        let first = children.begins(MAKER);
        children.ends(first, true);
        let mut child = children.begins(MAKER);
        let pid = child.pid;
        let process = Looked::at(pid);
        let began = Instant::now();
        for time in 0..TIMES {
            children.gives(&child, own);
            let wrote = children.runs(&child, Children::WRITES);
            assert_eq!(wrote, (Left::Syscall, children.mark));
            if time == 0 {
                assert!(process.has(children.mark) >= CHILD_PAGES as usize);
            }
            assert!(children.ends(child, true));
            // The first piece has the code too, so the next child is given it. Those behind it still have
            // the mark in the kernel's memory, which never had what the child kept as its own.
            if !own {
                let first_piece = vec![0; (VIEW - Children::DATA) as usize];
                children.pool.write(Children::DATA, &first_piece).unwrap();
            }
            // Nobody is told when it is empty but the next child, which has it from then on.
            child = children.begins(MAKER);
            assert_eq!(child.pid, pid, "it has another process");
            let places = process.places(children.mark);
            if !places.is_empty() {
                let told = places.iter().take(4).map(|&at| process.tells(at));
                let told: Vec<String> = told.collect();
                let count = places.len();
                left.push(format!(
                    "own memory {own}, time {time}, {count} left:\n    {}",
                    told.join("\n    ")
                ));
            }
        }
        eprintln!(
            "own memory {own}: {TIMES} times in {} ms",
            began.elapsed().as_millis()
        );
        children.ends(child, false);
    }
    assert!(
        left.is_empty(),
        "the mark was left {} times of {}:\n{}",
        left.len(),
        2 * TIMES,
        left.join("\n")
    );
}

/// After 200 children the process has as many handles as after one, and its memory is a new one's.
#[test]
fn x_fr23_a_process_of_many_children_has_no_more_than_one_of_few() {
    let Some(children) = Children::new() else {
        return;
    };
    // The code page is there, and nothing else was reached.
    let holds = |child: &Child| {
        let (left, _) = children.runs(child, Children::TOUCHES);
        assert!(matches!(left, Left::Memory { .. }), "{left:?}");
        Looked::at(child.pid).holds()
    };
    let first = children.begins(MAKER);
    let new = holds(&first);
    children.ends(first, true);
    let mut child = children.begins(MAKER);
    let process = child.pid;
    let mut early = None;
    for _ in 0..200 {
        children.writes(&child);
        assert!(children.ends(child, true));
        child = children.begins(MAKER);
        assert_eq!(child.pid, process, "it has another process");
        early.get_or_insert_with(|| holds(&child));
    }
    let (early, late) = (early.unwrap(), holds(&child));
    eprintln!(
        "handles and bytes of its own: new {new:?}, after a child {early:?}, after 200 {late:?}"
    );
    assert_eq!(late.0, early.0, "handles are left");
    // The host's own blocks for a process are of this size.
    assert!(
        late.1 <= new.1 + VIEW as usize,
        "it has more memory than a new one"
    );
    children.ends(child, false);
}

#[test]
fn x_fr23_the_next_child_has_the_priority_of_its_own_state() {
    use windows_sys::Win32::System::Threading::{
        GetPriorityClass, BELOW_NORMAL_PRIORITY_CLASS, NORMAL_PRIORITY_CLASS,
    };
    let Some(children) = Children::new() else {
        return;
    };
    let process = Looked::at(children.two());
    // SAFETY: the handle is there while `process` is.
    let class = || unsafe { GetPriorityClass(process.0) };
    let last = children.begins(MAKER);
    children.guests.state(last.space, State::Background);
    assert_eq!(class(), BELOW_NORMAL_PRIORITY_CLASS);
    let pid = last.pid;
    assert!(children.ends(last, true));
    let next = children.begins(MAKER);
    assert_eq!((next.pid, class()), (pid, NORMAL_PRIORITY_CLASS));
    children.ends(next, false);
}

/// The kernel says nothing of a child that a signal ended or that was another user. A child
/// of another program has a process of its own all the same.
#[test]
fn x_fr23_a_process_is_kept_for_the_next_child_of_the_same_program_alone() {
    let Some(children) = Children::new() else {
        return;
    };
    let kept = Looked::at(children.two());
    let other = children.begins(MAKER - 1);
    let next = children.begins(MAKER);
    assert_ne!(other.pid, next.pid);
    assert!(!kept.ended());
    assert!(!children.ends(other, true), "nobody makes another one");

    // A signal ended it.
    assert!(!children.ends(next, false));
    assert!(comes_to_be(|| kept.ended()), "its process stays");
    let next = children.begins(MAKER);

    // The process was asked for a socket, which another may have too.
    let last = Looked::at(next.pid);
    let kind = SocketKind {
        ipv6: false,
        datagrams: false,
        echoes: false,
    };
    let _ = children.guests.make_socket(next.thread, kind);
    assert!(!children.ends(next, true), "a socket of its may be there");
    assert!(comes_to_be(|| last.ended()), "its process stays");

    // Two in a row left none, so one is made as the next child begins, and there are never two. The
    // child after it leaves its own again.
    let next = children.begins(MAKER);
    assert!(!children.ends(next, true), "one is there already");
    let next = children.begins(MAKER);
    assert!(children.ends(next, true));
}

/// A child with more threads than one, whichever of them is the last, leaves its process too, as one that
/// started a program without a copy does. Nothing that any of them had is anywhere in it: not on a stack, not on
/// a processor, and the next child's threads begin as new ones.
#[test]
fn x_fr23_a_child_with_more_threads_leaves_its_process_with_nothing_of_theirs() {
    let Some(children) = Children::new() else {
        return;
    };
    let first = children.begins(MAKER);
    children.ends(first, true);
    let mut child = children.begins(MAKER);
    let pid = child.pid;
    let process = Looked::at(pid);
    let guests = &children.guests;
    // The process has the maker's own thread as the last one, another one, and one that waited to be next.
    for (time, first_stays) in [true, false, true, false].into_iter().enumerate() {
        children.gives(&child, true);
        let second = guests.thread_open(child.space).unwrap();
        for thread in [child.thread, second] {
            let one = Child { thread, ..child };
            let wrote = children.runs(&one, Children::WRITES);
            assert_eq!(wrote, (Left::Syscall, children.mark));
        }
        // It is the next one's again, and ends as well.
        let third = guests.thread_open(child.space).unwrap();
        guests.thread_close(third);
        let (stays, goes) = match first_stays {
            true => (child.thread, second),
            false => (second, child.thread),
        };
        guests.thread_close(goes);
        let last = Child {
            thread: stays,
            ..child
        };
        assert!(children.ends(last, true), "time {time}: its process goes");
        child = children.begins(MAKER);
        assert_eq!(child.pid, pid, "time {time}: it has another process");
        let places = process.places(children.mark);
        let told: Vec<String> = (places.iter().take(4))
            .map(|&at| process.tells(at))
            .collect();
        assert!(places.is_empty(), "time {time}:\n{}", told.join("\n"));
        // A thread that begins on a processor of one that ended has zeros where that had the mark.
        children.gives(&child, true);
        let next = guests.thread_open(child.space).unwrap();
        let begun = Child {
            thread: next,
            ..child
        };
        assert_eq!(children.runs(&begun, Children::READS), (Left::Syscall, 0));
        guests.thread_close(next);
        assert!(children.ends(child, true));
        child = children.begins(MAKER);
        assert_eq!(child.pid, pid);
    }
    children.ends(child, false);
}

#[test]
fn x_fr23_a_process_that_does_not_empty_itself_is_ended_and_another_is_made() {
    let Some(children) = Children::new() else {
        return;
    };
    let first = children.begins(MAKER);
    children.ends(first, true);
    let second = children.begins(MAKER);
    let (pid, process) = (second.pid, Looked::at(second.pid));
    // SAFETY: a process of this test's own.
    assert!(unsafe { NtSuspendProcess(process.0) } >= 0);
    // The kernel is told that it is kept, and waits for nothing.
    assert!(children.ends(second, true));
    assert!(!process.ended());
    let guests = &children.guests;
    let ended = std::thread::scope(|scope| {
        // What the kernel's process does with one that one of its processors waits for too long.
        let ends = scope.spawn(|| {
            std::thread::sleep(Duration::from_millis(100));
            guests.end_silent(pid)
        });
        let third = children.begins(MAKER);
        assert_ne!(third.pid, pid);
        children.ends(third, false);
        ends.join().unwrap()
    });
    assert!(ended, "nobody knew the process");
    assert!(comes_to_be(|| process.ended()));
}

#[test]
fn x_fr23_no_process_is_kept_while_the_guest_rests_or_its_maker_waits() {
    let ends: [fn(&Guests); 2] = [|guests| guests.rests(), |guests| guests.waits(MAKER)];
    for end in ends {
        let Some(children) = Children::new() else {
            return;
        };
        let kept = Looked::at(children.two());
        assert!(!kept.ended());
        end(&children.guests);
        assert!(comes_to_be(|| kept.ended()), "the process stays");
        assert_eq!(children.guests.made_ahead().used, 0);
        // And the maker goes on as before.
        let next = children.begins(MAKER);
        children.ends(next, false);
    }
}

/// The kernel shortens a file right after the child that had it mapped, whose process goes on.
#[test]
fn x_fr23_a_file_of_the_last_child_is_the_hosts_again_at_once() {
    if !Compartment::available() {
        eprintln!("skipped: this computer's hypervisor is off");
        return;
    }
    let path = std::env::temp_dir().join(format!("dsx-mapped-kept-{}", std::process::id()));
    std::fs::write(&path, vec![0; PAGE as usize]).unwrap();
    let file = (std::fs::File::options().read(true).write(true))
        .open(&path)
        .unwrap();
    // inc qword [DATA_AT]; syscall
    let code = [0x48, 0xFF, 0x04, 0x25, 0x00, 0x00, 0x60, 0x00, 0x0F, 0x05];
    let pool = Arc::new(Pool::with_room(VIEW, VIEW).unwrap());
    pool.commit(0, VIEW).unwrap();
    pool.write(CODE, &code).unwrap();
    let shown = Shown::new(pool.clone());
    let guests = Guests::new(HOST.into()).with_ahead(Mode::TakenOver);
    guests.begin(&pool);
    guests.on_wake(Box::new(|| {}));
    let mut registers: Registers = [0; REGISTERS];
    registers[IP] = CODE_AT;
    registers[FLAGS] = 0x202;
    let mut last = None;
    for index in 2..8 {
        file.set_len(PAGE).unwrap();
        assert_eq!(shown.show(1, &file, 0, VIEW, true).unwrap(), PAGE);
        let queue = index * QUEUE_PAGES * PAGE;
        let space = guests.open(queue, QUEUE_PAGES).unwrap();
        guests.begins(space, MAKER, None);
        guests.map(space, CODE_AT, 1, CODE, Access::READ_EXECUTE);
        guests.map(space, DATA_AT, 1, VIEW, Access::READ_WRITE);
        let thread = guests.thread_open(space).unwrap();
        let pid = guests.host_ids()[&space];
        assert!(
            last.is_none_or(|last| last == pid),
            "it has another process"
        );
        let left = guests.run(0, thread, &mut registers.clone(), true, &AtomicU64::new(0));
        assert_eq!(left, Left::Syscall);
        assert_eq!(std::fs::read(&path).unwrap()[0], 1);
        last = guests.leaves(space, MAKER).then_some(pid);
        assert_eq!(last.is_some(), index > 2);
        guests.thread_close(thread);
        guests.close(space, false);
        shown.hide(VIEW, &guests).unwrap();
        file.set_len(0).unwrap();
    }
    let _ = std::fs::remove_file(&path);
}

/// A guest whose processes write a file that they have mapped, and ask the kernel something after.
struct Mapping {
    path: std::path::PathBuf,
    file: std::fs::File,
    pool: Arc<Pool>,
    shown: Shown,
    guests: Guests,
}

impl Mapping {
    fn new(name: &str) -> Option<Self> {
        if !Compartment::available() {
            eprintln!("skipped: this computer's hypervisor is off");
            return None;
        }
        let path = std::env::temp_dir().join(format!("dsx-{name}-{}", std::process::id()));
        std::fs::write(&path, vec![0; PAGE as usize]).unwrap();
        let file = (std::fs::File::options().read(true).write(true))
            .open(&path)
            .unwrap();
        // again: inc qword [DATA_AT]; syscall; jmp again
        let code = [
            0x48, 0xFF, 0x04, 0x25, 0x00, 0x00, 0x60, 0x00, 0x0F, 0x05, 0xEB, 0xF4,
        ];
        let pool = Arc::new(Pool::with_room(VIEW, VIEW).unwrap());
        pool.commit(0, VIEW).unwrap();
        pool.write(CODE, &code).unwrap();
        let shown = Shown::new(pool.clone());
        let guests = Guests::new(HOST.into()).with_ahead(Mode::TakenOver);
        guests.begin(&pool);
        guests.on_wake(Box::new(|| {}));
        Some(Self {
            path,
            file,
            pool,
            shown,
            guests,
        })
    }

    /// The file is as long as a page again, and a child in the queue of `index` has it mapped.
    fn child(&self, index: u64) -> (u64, u64) {
        self.file.set_len(PAGE).unwrap();
        assert_eq!(self.shown.show(1, &self.file, 0, VIEW, true).unwrap(), PAGE);
        let guests = &self.guests;
        let queue = index * QUEUE_PAGES * PAGE;
        // Another one had it before, and is through with it.
        let zeros = vec![0; (QUEUE_PAGES * PAGE) as usize];
        self.pool.write(queue, &zeros).unwrap();
        let space = guests.open(queue, QUEUE_PAGES).unwrap();
        guests.begins(space, MAKER, None);
        guests.map(space, CODE_AT, 1, CODE, Access::READ_EXECUTE);
        guests.map(space, DATA_AT, 1, VIEW, Access::READ_WRITE);
        (space, guests.thread_open(space).unwrap())
    }

    fn runs(&self, thread: u64, processor: usize) -> Left {
        let mut registers: Registers = [0; REGISTERS];
        registers[IP] = CODE_AT;
        registers[FLAGS] = 0x202;
        (self.guests).run(processor, thread, &mut registers, true, &AtomicU64::new(0))
    }

    /// The kernel takes the file's page from the program in `space` and has no use for the file any more. The
    /// host may shorten it from then on.
    fn forgets(&self, space: u64) {
        self.guests.unmap(space, DATA_AT, 1);
        self.shown.hide(VIEW, &self.guests).unwrap();
        self.file.set_len(0).unwrap();
    }
}

impl Drop for Mapping {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// Has `test` run to its end, or fails: what it is about is a wait without one.
fn comes_to_its_end(test: impl FnOnce() + Send + 'static) {
    let (tell, told) = std::sync::mpsc::channel();
    let runs = std::thread::spawn(move || {
        test();
        let _ = tell.send(());
    });
    if told.recv_timeout(Duration::from_secs(120))
        == Err(std::sync::mpsc::RecvTimeoutError::Timeout)
    {
        panic!("somebody waits for what never comes");
    }
    runs.join().unwrap();
}

/// The kernel forgets a file while the child that has it mapped ends on another processor, and that
/// child's process is kept for the next one.
#[test]
fn x_fr23_a_file_is_forgotten_while_the_process_that_has_it_is_kept() {
    comes_to_its_end(|| {
        let Some(mapping) = Mapping::new("kept-meanwhile") else {
            return;
        };
        for index in 2..202 {
            // The queues take turns: two are never in use at once.
            let (space, thread) = mapping.child(2 + index % 4);
            assert_eq!(mapping.runs(thread, 0), Left::Syscall);
            let kept = mapping.guests.leaves(space, MAKER);
            assert_eq!(kept, index > 2, "time {index}");
            mapping.guests.thread_close(thread);
            let start = std::sync::Barrier::new(2);
            std::thread::scope(|scope| {
                scope.spawn(|| {
                    start.wait();
                    // Each time a little later in what the other does.
                    (0..(index % 50) * 100).for_each(|_| std::hint::spin_loop());
                    mapping.guests.close(space, false);
                });
                start.wait();
                mapping.forgets(space);
            });
        }
    });
}

/// Somebody ends the host process of a program that has a file mapped, as a user can with the task manager:
/// while it waits in the kernel, and while its code runs. The kernel forgets the file at once.
#[test]
fn fr51_a_file_is_forgotten_right_after_somebody_ended_the_process_that_has_it() {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{OpenProcess, TerminateProcess, PROCESS_TERMINATE};
    let ends = |pid: u32| {
        // SAFETY: plain calls on a process of this test's own, whose handle is closed after them.
        unsafe {
            let process = OpenProcess(PROCESS_TERMINATE, 0, pid);
            assert_ne!(TerminateProcess(process, 1), 0);
            CloseHandle(process);
        }
    };
    comes_to_its_end(move || {
        let Some(mapping) = Mapping::new("ended-outside") else {
            return;
        };
        for index in 0..20 {
            let (space, thread) = mapping.child(2 + index % 4);
            // A second thread of the same program, in some of them.
            let second = (index % 3 == 2).then(|| mapping.guests.thread_open(space).unwrap());
            assert_eq!(mapping.runs(thread, 0), Left::Syscall);
            let pid = mapping.guests.host_ids()[&space];
            if index % 2 == 0 {
                ends(pid);
                mapping.forgets(space);
            } else {
                let start = std::sync::Barrier::new(2);
                std::thread::scope(|scope| {
                    scope.spawn(|| {
                        start.wait();
                        while mapping.runs(thread, 1) == Left::Syscall {}
                    });
                    start.wait();
                    ends(pid);
                    mapping.forgets(space);
                });
            }
            for thread in [Some(thread), second].into_iter().flatten() {
                mapping.guests.thread_close(thread);
            }
            mapping.guests.close(space, false);
        }
    });
}
