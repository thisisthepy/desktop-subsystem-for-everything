//! A guest process in a host process of its own, and the kernel's side in this one: the code's
//! system calls and faults cross to the kernel's process, and what the kernel decides about
//! memory is what the code sees.
//!
//! These need the computer's hypervisor. Where it is off, each test says so and passes without
//! running.
#![cfg(all(windows, target_arch = "x86_64"))]

use dsx_memory::file::POOL;
use dsx_memory::{Access, Change, FileMemory, Pool, PAGE};
use dsx_process::guests::{Handing, Process};
use dsx_process::kernel::{Asked, Ends, Guest, Waiting};
use dsx_syscall::channel::STATE;
use dsx_syscall::x86_64::{FRAME_FS_BASE, FRAME_RFLAGS, FRAME_RIP};
use dsx_syscall::{Call, Compartment, Frame, Reply, Request};
use std::net::{Ipv4Addr, SocketAddrV4, TcpListener, TcpStream};
use std::path::Path;
use std::sync::Arc;

const HOST: &str = env!("CARGO_BIN_EXE_dsx-process-host");
const CODE_AT: u64 = 0x40_0000;
const DATA_AT: u64 = 0x60_0000;
const GETPID: u64 = 39;
const EXIT: u64 = 60;
const CLONE: u64 = 56;
const GETTID: u64 = 186;
const EXIT_GROUP: u64 = 231;
const SECOND_AT: u64 = CODE_AT + 0x40;
const MARK: u64 = 0x0BAD_CAFE_F00D_D00D;

/// A process of two threads, both waiting in the kernel: the first made the second with
/// `clone`, went on with the new thread's number (77) and asked `getpid` with it; the second
/// read the mark through its thread pointer and asked `gettid` with it. Returns the process,
/// the second thread's channel and the pool.
fn two_threads() -> (Guest, Arc<dsx_syscall::Channel>, Arc<Pool>) {
    two_threads_of(Path::new(HOST))
}

/// The same, with `program` as the program of the guest process.
fn two_threads_of(program: &Path) -> (Guest, Arc<dsx_syscall::Channel>, Arc<Pool>) {
    // mov eax, 56; syscall; mov edi, eax; mov eax, 39; syscall; mov eax, 231; syscall
    let first = [
        0xB8, 0x38, 0x00, 0x00, 0x00, 0x0F, 0x05, 0x89, 0xC7, 0xB8, 0x27, 0x00, 0x00, 0x00, 0x0F,
        0x05, 0xB8, 0xE7, 0x00, 0x00, 0x00, 0x0F, 0x05,
    ];
    // mov rdi, fs:[0]; mov eax, 186; syscall; mov eax, 60; syscall
    let second = [
        0x64, 0x48, 0x8B, 0x3C, 0x25, 0x00, 0x00, 0x00, 0x00, 0xB8, 0xBA, 0x00, 0x00, 0x00, 0x0F,
        0x05, 0xB8, 0x3C, 0x00, 0x00, 0x00, 0x0F, 0x05,
    ];
    let (queue, text, data) = (0, 2 * PAGE, 3 * PAGE);
    let pool = Arc::new(Pool::create(16 * PAGE).unwrap());
    pool.commit(0, 4 * PAGE).unwrap();
    pool.write(text, &first).unwrap();
    pool.write(text + (SECOND_AT - CODE_AT), &second).unwrap();
    pool.write(data, &MARK.to_le_bytes()).unwrap();
    let guest = Guest::start(program, &pool, queue, 2, [0; 9], &Asked::default()).unwrap();
    let channel = guest.channel.clone();

    started(channel.next());
    assert!(guest.changes.push(map(CODE_AT, text, Access::READ_EXECUTE)));
    assert!(guest.changes.push(map(DATA_AT, data, Access::READ)));
    channel.reply(Reply::SetFrame(entry()));

    // The first thread asks for a second one. The kernel makes its channel, the process
    // starts the thread, and the thread asks for its registers on its own channel.
    assert_eq!(number_and_first(channel.next()).0, CLONE);
    let second = guest.thread().unwrap();
    started(second.next());
    let mut frame = entry();
    frame[FRAME_RIP] = SECOND_AT;
    frame[FRAME_FS_BASE] = DATA_AT;
    second.reply(Reply::SetFrame(frame));
    channel.reply(Reply::Return(77));

    // Both run at once, each to its next call.
    assert_eq!(number_and_first(second.next()), (GETTID, MARK));
    assert_eq!(number_and_first(channel.next()), (GETPID, 77));
    (guest, second, pool)
}

fn hypervisor() -> bool {
    if !Compartment::available() {
        eprintln!("skipped: this computer's hypervisor is off");
    }
    Compartment::available()
}

fn map(guest: u64, at: u64, access: Access) -> Change {
    Change::Map {
        guest,
        pages: 1,
        at,
        access,
    }
}

/// The frame a thread starts with: at the code, with a stack pointer and clean flags.
fn entry() -> Frame {
    let mut frame: Frame = [0; dsx_syscall::channel::FRAME];
    frame[FRAME_RIP] = CODE_AT;
    frame[FRAME_RFLAGS] = 0x2;
    frame
}

/// The call with one argument whose next instruction is at `next`.
fn syscall(number: u64, first: u64, next: u64) -> Request {
    let mut arguments = [0; 6];
    arguments[0] = first;
    Request::Syscall(Call {
        number,
        arguments,
        next,
    })
}

/// The place a new thread says it runs in, with its first request.
fn started(request: Option<Request>) -> u32 {
    match request {
        Some(Request::Start { place }) => place,
        other => panic!("a new thread was expected, not {other:?}"),
    }
}

/// A system call's number and first argument, whatever the other registers hold.
fn number_and_first(request: Option<Request>) -> (u64, u64) {
    match request {
        Some(Request::Syscall(call)) => (call.number, call.arguments[0]),
        other => panic!("a system call was expected, not {other:?}"),
    }
}

#[test]
fn fr48_a_thread_starts_while_every_other_thread_of_the_process_runs_its_code() {
    if !hypervisor() {
        return;
    }
    // jmp $: the first thread runs its code and never asks the kernel for anything, as a
    // thread on another processor does.
    let spin = [0xEB, 0xFE];
    // mov edi, 5; mov eax, 231; syscall
    let second = [
        0xBF, 0x05, 0x00, 0x00, 0x00, 0xB8, 0xE7, 0x00, 0x00, 0x00, 0x0F, 0x05,
    ];
    let (queue, text) = (0, 2 * PAGE);
    let pool = Arc::new(Pool::create(16 * PAGE).unwrap());
    pool.commit(0, 3 * PAGE).unwrap();
    pool.write(text, &spin).unwrap();
    pool.write(text + (SECOND_AT - CODE_AT), &second).unwrap();
    let guest = Guest::start(Path::new(HOST), &pool, queue, 2, [0; 9], &Asked::default()).unwrap();
    let channel = guest.channel.clone();
    started(channel.next());
    assert!(guest.changes.push(map(CODE_AT, text, Access::READ_EXECUTE)));
    channel.reply(Reply::SetFrame(entry()));

    // No thread of the process waits in the kernel, and a second one starts all the same.
    let second = guest.thread().unwrap();
    started(second.next());
    let mut frame = entry();
    frame[FRAME_RIP] = SECOND_AT;
    second.reply(Reply::SetFrame(frame));
    assert_eq!(number_and_first(second.next()), (EXIT_GROUP, 5));
    second.reply(Reply::Exit(5));
    assert_eq!(guest.wait().unwrap().code(), Some(5));
}

#[test]
fn fr48_a_guest_process_runs_code_whose_calls_and_faults_reach_the_kernel_process() {
    if !hypervisor() {
        return;
    }
    // mov eax, 39; syscall; mov [DATA_AT], eax; mov edi, [DATA_AT]; mov eax, 60; syscall
    let code = [
        0xB8, 0x27, 0x00, 0x00, 0x00, 0x0F, 0x05, 0x89, 0x04, 0x25, 0x00, 0x00, 0x60, 0x00, 0x8B,
        0x3C, 0x25, 0x00, 0x00, 0x60, 0x00, 0xB8, 0x3C, 0x00, 0x00, 0x00, 0x0F, 0x05,
    ];
    // Pool pages: the queue of changes, the code, and one page of data handed out later.
    let (queue, text, data) = (0, 2 * PAGE, 3 * PAGE);
    let pool = Arc::new(Pool::create(16 * PAGE).unwrap());
    pool.commit(0, 3 * PAGE).unwrap();
    pool.write(text, &code).unwrap();
    let guest = Guest::start(Path::new(HOST), &pool, queue, 2, [0; 9], &Asked::default()).unwrap();
    let (channel, changes) = (guest.channel.clone(), &guest.changes);

    // The thread asks for its registers; the kernel maps the code and gives them.
    started(channel.next());
    assert!(changes.push(map(CODE_AT, text, Access::READ_EXECUTE)));
    channel.reply(Reply::SetFrame(entry()));

    // The first system call. The kernel looks at the whole frame before it answers, and
    // answers by setting the whole frame, as it does when a signal handler returns.
    assert_eq!(number_and_first(channel.next()), (GETPID, 0));
    channel.reply(Reply::WantFrame);
    let Some(Request::Frame(mut frame)) = channel.next() else {
        panic!("the frame was expected");
    };
    assert_eq!(frame[0], GETPID, "rax holds the call's number");
    assert_eq!(
        frame[FRAME_RIP],
        CODE_AT + 7,
        "the code stands behind its call"
    );
    frame[0] = 1234;
    channel.reply(Reply::SetFrame(frame));

    // The store goes to an address with nothing behind it. The kernel hands out a page.
    assert_eq!(
        channel.next(),
        Some(Request::Memory {
            address: DATA_AT,
            write: true,
            execute: false
        })
    );
    pool.commit(data, PAGE).unwrap();
    assert!(changes.push(map(DATA_AT, data, Access::READ_WRITE)));
    channel.reply(Reply::Resume);

    // The code read back what it stored and ends with it as its first argument.
    assert_eq!(
        channel.next(),
        Some(syscall(EXIT, 1234, CODE_AT + code.len() as u64))
    );
    channel.reply(Reply::Exit(7));
    assert_eq!(guest.wait().unwrap().code(), Some(7));
    let mut stored = [0; 4];
    pool.read(data, &mut stored).unwrap();
    assert_eq!(u32::from_le_bytes(stored), 1234);
}

#[test]
fn fr44_a_process_writes_to_a_page_of_its_own_and_the_kernel_has_it_brought() {
    if !hypervisor() {
        return;
    }
    // mov eax, 39; syscall; mov [DATA_AT], eax; mov edi, [DATA_AT]; mov eax, 60; syscall
    let code = [
        0xB8, 0x27, 0x00, 0x00, 0x00, 0x0F, 0x05, 0x89, 0x04, 0x25, 0x00, 0x00, 0x60, 0x00, 0x8B,
        0x3C, 0x25, 0x00, 0x00, 0x60, 0x00, 0xB8, 0x3C, 0x00, 0x00, 0x00, 0x0F, 0x05,
    ];
    let (queue, text, data) = (0, 2 * PAGE, 3 * PAGE);
    let pool = Arc::new(Pool::create(16 * PAGE).unwrap());
    pool.commit(0, 4 * PAGE).unwrap();
    pool.write(text, &code).unwrap();
    let guest = Guest::start(Path::new(HOST), &pool, queue, 2, [0; 9], &Asked::default()).unwrap();
    let (channel, changes) = (guest.channel.clone(), &guest.changes);
    started(channel.next());
    assert!(changes.push(map(CODE_AT, text, Access::READ_EXECUTE)));
    channel.reply(Reply::SetFrame(entry()));
    assert_eq!(number_and_first(channel.next()), (GETPID, 0));
    channel.reply(Reply::Return(1234));
    assert!(matches!(channel.next(), Some(Request::Memory { .. })));
    assert!(changes.push(Change::MapOwn {
        guest: DATA_AT,
        pages: 1,
        at: data,
        own: data,
        access: Access::READ_WRITE,
    }));
    channel.reply(Reply::Resume);
    assert_eq!(number_and_first(channel.next()), (EXIT, 1234));
    let mut there = [0; 4];
    pool.read(data, &mut there).unwrap();
    assert_eq!(there, [0; 4], "the pool has nothing of the page");

    // No thread of the process has to wait in the kernel for it.
    assert!(changes.push(Change::Bring {
        guest: DATA_AT,
        pages: 1,
        at: data,
        own: data,
    }));
    assert!(guest.settle());
    pool.read(data, &mut there).unwrap();
    assert_eq!(there, 1234u32.to_le_bytes());
    channel.reply(Reply::Exit(0));
    assert_eq!(guest.wait().unwrap().code(), Some(0));
}

#[test]
fn fr48_two_guest_processes_share_a_page_until_each_writes_to_it() {
    if !hypervisor() {
        return;
    }
    // mov eax, 39; syscall; add [DATA_AT], al; mov eax, 60; syscall
    let code = [
        0xB8, 0x27, 0x00, 0x00, 0x00, 0x0F, 0x05, 0x00, 0x04, 0x25, 0x00, 0x00, 0x60, 0x00, 0xB8,
        0x3C, 0x00, 0x00, 0x00, 0x0F, 0x05,
    ];
    // Pool pages: a queue for each process, the code and one data page both share, and a
    // private copy of the data for each.
    let (text, shared) = (4 * PAGE, 5 * PAGE);
    let copies = [6 * PAGE, 7 * PAGE];
    let pool = Arc::new(Pool::create(16 * PAGE).unwrap());
    pool.commit(0, 8 * PAGE).unwrap();
    pool.write(text, &code).unwrap();
    pool.write(shared, &[40]).unwrap();

    // As after a fork: both processes have the same pages, the data read-only.
    let guests: Vec<Guest> = [0, 2 * PAGE]
        .into_iter()
        .map(|queue| {
            Guest::start(Path::new(HOST), &pool, queue, 2, [0; 9], &Asked::default()).unwrap()
        })
        .collect();
    for guest in &guests {
        started(guest.channel.next());
        assert!(guest.changes.push(map(CODE_AT, text, Access::READ_EXECUTE)));
        assert!(guest.changes.push(map(DATA_AT, shared, Access::READ)));
        guest.channel.reply(Reply::SetFrame(entry()));
    }
    // Each gets its own answer, and each then writes to the page both still share.
    for (guest, answer) in guests.iter().zip([1, 2]) {
        assert_eq!(number_and_first(guest.channel.next()), (GETPID, 0));
        guest.channel.reply(Reply::Return(answer));
        assert_eq!(
            guest.channel.next(),
            Some(Request::Memory {
                address: DATA_AT,
                write: true,
                execute: false
            })
        );
    }
    // Both stand at their write, with the page attached to both compartments. The kernel
    // gives each a copy of its own.
    for (guest, copy) in guests.iter().zip(copies) {
        pool.copy(shared, copy, PAGE).unwrap();
        assert!(guest.changes.push(map(DATA_AT, copy, Access::READ_WRITE)));
        guest.channel.reply(Reply::Resume);
        assert_eq!(number_and_first(guest.channel.next()).0, EXIT);
        guest.channel.reply(Reply::Exit(0));
    }
    for guest in guests {
        assert_eq!(guest.wait().unwrap().code(), Some(0));
    }
    let byte = |at| {
        let mut byte = [0];
        pool.read(at, &mut byte).unwrap();
        byte[0]
    };
    assert_eq!(byte(copies[0]), 41);
    assert_eq!(byte(copies[1]), 42);
    assert_eq!(byte(shared), 40, "the shared page is as it was");
}

/// The names of the libraries in the host process of `guest`, in lower case.
fn libraries_of(guest: &Guest) -> Vec<String> {
    modules_of(guest)
        .into_iter()
        .map(|(name, _)| name)
        .collect()
}

/// The program of `guest`'s host process, which is the first, and its libraries: their names in
/// lower case and where they are.
fn modules_of(guest: &Guest) -> Vec<(String, usize)> {
    use windows_sys::Win32::Foundation::{CloseHandle, ERROR_BAD_LENGTH, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Module32FirstW, Module32NextW, MODULEENTRY32W, TH32CS_SNAPMODULE,
    };
    let mut libraries = Vec::new();
    // SAFETY: each entry says its own size, and the list is closed once it was read.
    unsafe {
        let list = loop {
            let list = CreateToolhelp32Snapshot(TH32CS_SNAPMODULE, guest.host_id());
            if list != INVALID_HANDLE_VALUE {
                break list;
            }
            // What the host says when the process loads a library just then: ask again.
            let error = std::io::Error::last_os_error();
            assert_eq!(error.raw_os_error(), Some(ERROR_BAD_LENGTH as i32));
        };
        let mut entry: MODULEENTRY32W = std::mem::zeroed();
        entry.dwSize = size_of::<MODULEENTRY32W>() as u32;
        let mut more = Module32FirstW(list, &mut entry);
        while more != 0 {
            let name = entry.szModule.split(|&unit| unit == 0).next().unwrap();
            let name = String::from_utf16_lossy(name).to_lowercase();
            libraries.push((name, entry.modBaseAddr as usize));
            more = Module32NextW(list, &mut entry);
        }
        CloseHandle(list);
    }
    libraries
}

/// Whether the code of the program of `guest` itself has asked for `library`, which it loads when it
/// first does. The library may be there without that: another one of the host's may have loaded it.
fn asked_itself(guest: &Guest, library: &str) -> bool {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Diagnostics::Debug::ReadProcessMemory;
    use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_VM_READ};
    let base = modules_of(guest)[0].1;
    // SAFETY: a plain call. The handle it makes is closed below.
    let process = unsafe { OpenProcess(PROCESS_VM_READ, 0, guest.host_id()) };
    assert!(!process.is_null());
    let read = |at: usize, len: usize| {
        let mut bytes = vec![0u8; len];
        // SAFETY: the bytes are as many as the length says, and the call only reads the other's.
        let told = unsafe {
            let to = bytes.as_mut_ptr().cast();
            ReadProcessMemory(process, (base + at) as _, to, len, std::ptr::null_mut())
        };
        assert_ne!(told, 0, "{}", std::io::Error::last_os_error());
        bytes
    };
    let word = |at: usize| u32::from_le_bytes(read(at, 4).try_into().unwrap()) as usize;
    // The fourteenth of the tables that the program's header names is of the libraries that are
    // loaded later. The second word of a record there says where the name is, the third where the
    // library's address goes once it is loaded.
    let table = word(word(0x3C) + 24 + 112 + 13 * 8);
    let asked = (table..)
        .step_by(32)
        .take_while(|&record| word(record + 4) != 0)
        .find(|&record| {
            let name = read(word(record + 4), library.len() + 1);
            name.eq_ignore_ascii_case(format!("{library}\0").as_bytes())
        })
        .map(|record| read(word(record + 8), 8) != [0; 8]);
    // SAFETY: as above.
    unsafe { CloseHandle(process) };
    asked.expect("the program loads it later")
}

/// The processes this process started.
fn guests_started() -> Vec<u32> {
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W,
        TH32CS_SNAPPROCESS,
    };
    let mut started = Vec::new();
    // SAFETY: each entry says its own size, and the list is closed once it was read.
    unsafe {
        let list = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        assert_ne!(list, INVALID_HANDLE_VALUE);
        let mut entry: PROCESSENTRY32W = std::mem::zeroed();
        entry.dwSize = size_of::<PROCESSENTRY32W>() as u32;
        let mut more = Process32FirstW(list, &mut entry);
        while more != 0 {
            if entry.th32ParentProcessID == std::process::id() {
                started.push(entry.th32ProcessID);
            }
            more = Process32NextW(list, &mut entry);
        }
        CloseHandle(list);
    }
    started
}

#[test]
fn fr48_a_guest_process_starts_without_connecting_to_a_console() {
    use windows_sys::Win32::System::Console::GetConsoleProcessList;
    if !hypervisor() {
        return;
    }
    let (guest, _second, _pool) = two_threads();
    let mut attached = vec![0u32; 4096];
    // SAFETY: the list holds as many entries as its length says.
    let count = unsafe { GetConsoleProcessList(attached.as_mut_ptr(), attached.len() as u32) };
    attached.truncate(count.min(attached.len() as u32) as usize);
    let started = guests_started();
    assert!(!started.is_empty(), "a guest process runs");
    for process in started {
        assert!(
            !attached.contains(&process),
            "guest process {process} is attached to this process's console"
        );
    }
    drop(guest);
}

#[test]
fn nfr1_a_guest_process_loads_what_reaches_the_network_when_it_first_does() {
    if !hypervisor() {
        return;
    }
    let (guest, second, _pool) = two_threads();
    let has = |library: &str| libraries_of(&guest).iter().any(|name| name == library);
    assert!(has("winhvplatform.dll"), "the process runs its code");
    assert!(!has("ws2_32.dll"), "it has asked for no socket");
    // Windows itself takes a random number for each compartment, in some of its versions.
    let asked = |library: &str| asked_itself(&guest, library);
    assert!(!asked("bcryptprimitives.dll"), "nothing in it is random");
    assert!(!asked("ws2_32.dll"));
    let kind = dsx_syscall::channel::Socket {
        ipv6: false,
        datagrams: false,
        echoes: false,
    };
    let socket = socket_of(&guest, &second, kind).unwrap();
    assert_ne!(socket, 0);
    assert!(has("ws2_32.dll") && asked("ws2_32.dll"));
    assert!(!has("dnsapi.dll"), "it has asked for no name");
}

/// Has the thread of `guest` on `channel`, which waits for the kernel's answer, make a socket, and
/// returns this process's own handle of it.
fn socket_of(
    guest: &Guest,
    channel: &dsx_syscall::Channel,
    kind: dsx_syscall::channel::Socket,
) -> std::io::Result<usize> {
    channel.reply(Reply::Socket(kind));
    match Process::socket_said(guest, 0, channel.next())? {
        Handing::Made(socket) => Ok(socket),
        Handing::Shared => panic!("the thread is to say something more"),
    }
}

/// Connects a socket that `guest` made on `channel` to `to`, in this process, as the kernel's
/// process does.
fn connected(
    guest: &Guest,
    channel: &dsx_syscall::Channel,
    to: SocketAddrV4,
) -> std::io::Result<TcpStream> {
    use std::os::windows::io::{FromRawSocket, RawSocket};
    use windows_sys::Win32::Networking::WinSock::{connect, AF_INET, SOCKADDR_IN};
    let kind = dsx_syscall::channel::Socket {
        ipv6: false,
        datagrams: false,
        echoes: false,
    };
    let socket = socket_of(guest, channel, kind)?;
    // SAFETY: the handle is this process's own, and the stream closes it.
    let stream = unsafe { TcpStream::from_raw_socket(socket as RawSocket) };
    // SAFETY: zeros are an address of no kind, which is filled in.
    let mut address: SOCKADDR_IN = unsafe { std::mem::zeroed() };
    address.sin_family = AF_INET;
    address.sin_port = to.port().to_be();
    address.sin_addr.S_un.S_addr = u32::from_ne_bytes(to.ip().octets());
    // SAFETY: an open socket, and an address of the size given.
    let error = unsafe {
        connect(
            socket,
            (&raw const address).cast(),
            size_of_val(&address) as i32,
        )
    };
    match error {
        0 => Ok(stream),
        _ => Err(std::io::Error::last_os_error()),
    }
}

/// The process that the host says has the connection from port `from` of this computer.
fn owner_of(from: u16) -> Option<u32> {
    use windows_sys::Win32::NetworkManagement::IpHelper::{
        GetExtendedTcpTable, MIB_TCPROW_OWNER_PID, TCP_TABLE_OWNER_PID_CONNECTIONS,
    };
    use windows_sys::Win32::Networking::WinSock::AF_INET;
    // A count, and as many rows.
    let mut table = vec![0_u32; 1 << 18];
    let mut size = size_of_val(&table[..]) as u32;
    // SAFETY: the table has room for `size` bytes, at the start of a word.
    let error = unsafe {
        GetExtendedTcpTable(
            table.as_mut_ptr().cast(),
            &mut size,
            0,
            u32::from(AF_INET),
            TCP_TABLE_OWNER_PID_CONNECTIONS,
            0,
        )
    };
    assert_eq!(error, 0);
    let (count, rows) = table.split_first().unwrap();
    rows.chunks_exact(size_of::<MIB_TCPROW_OWNER_PID>() / 4)
        .take(*count as usize)
        // SAFETY: a row is six words, whatever they hold.
        .map(|row| unsafe { row.as_ptr().cast::<MIB_TCPROW_OWNER_PID>().read_unaligned() })
        .find(|row| (row.dwLocalPort as u16).to_be() == from)
        .map(|row| row.dwOwningPid)
}

/// The host knows each app's connection as one of the app's own process, though the kernel's
/// process connects it and carries its bytes. That the guest has no network device to go out by
/// instead is a test of the kernel's options.
#[test]
fn fr28_each_app_reaches_the_network_through_its_own_host_program() {
    if !hypervisor() {
        return;
    }
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let to = SocketAddrV4::new(Ipv4Addr::LOCALHOST, listener.local_addr().unwrap().port());
    let apps = [two_threads(), two_threads()];
    let owners = apps.each_ref().map(|(guest, thread, _)| {
        let stream = connected(guest, thread, to).unwrap();
        owner_of(stream.local_addr().unwrap().port()).expect("the host lists the connection")
    });
    let guests = guests_started();
    for owner in owners {
        assert_ne!(owner, std::process::id(), "the kernel's process has it");
        assert!(guests.contains(&owner), "{owner} is no guest process");
    }
    assert_ne!(owners[0], owners[1], "each app has its own");
}

/// The program that the host's firewall blocks has no way out, and another program of another guest
/// process has: the firewall knows them by their files.
///
/// Only an administrator may add the rule, and the rule changes the computer, so the kernel's
/// Windows job runs this one. Windows' firewall passes over what stays on the computer, so what is
/// reached is elsewhere.
#[test]
#[ignore = "adds a rule to the computer's firewall; the kernel's Windows job runs it"]
fn fr28_a_program_the_hosts_firewall_blocks_is_cut_off_and_no_other_is() {
    use std::net::{SocketAddr, ToSocketAddrs};
    use std::process::Command;
    assert!(hypervisor());
    let folder = Path::new(env!("CARGO_TARGET_TMPDIR")).join("blocked-program");
    std::fs::create_dir_all(&folder).unwrap();
    let programs = ["blocked.exe", "other.exe"].map(|name| folder.join(name));
    for program in &programs {
        std::fs::copy(HOST, program).unwrap();
    }
    let far = ("github.com", 443)
        .to_socket_addrs()
        .unwrap()
        .find_map(|address| match address {
            SocketAddr::V4(address) => Some(address),
            SocketAddr::V6(_) => None,
        })
        .unwrap();
    let apps = programs.each_ref().map(|program| two_threads_of(program));
    let reached = || {
        apps.each_ref()
            .map(|(guest, thread, _)| connected(guest, thread, far).map(drop))
    };
    for reached in reached() {
        reached.expect("the network is there with no rule");
    }

    let rule = format!("name=dsx.test.blocked.{}", std::process::id());
    let netsh = |arguments: &[&str]| {
        let ran = Command::new("netsh")
            .args(["advfirewall", "firewall"])
            .args(arguments)
            .output()
            .unwrap();
        assert!(ran.status.success(), "{arguments:?}: {ran:?}");
    };
    let program = format!("program={}", programs[0].display());
    netsh(&[
        "add",
        "rule",
        &rule,
        "dir=out",
        "action=block",
        &program,
        "enable=yes",
    ]);
    let [blocked, other] = reached();
    netsh(&["delete", "rule", &rule]);
    assert!(blocked.is_err(), "the blocked program reached {far}");
    other.expect("the other program is not blocked");
}

/// As the kernel needs one when the computer has a new address.
#[test]
fn fr28_a_guest_process_makes_sockets_while_its_threads_do_something_else() {
    use dsx_process::guests::Process;
    use std::os::windows::io::{FromRawSocket, RawSocket};
    if !hypervisor() {
        return;
    }
    let (guest, _second, _pool) = two_threads();
    // It has this process ready for sockets.
    let other = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    let to = other.local_addr().unwrap();
    for datagrams in [true, false, true] {
        let kind = dsx_syscall::channel::Socket {
            ipv6: false,
            datagrams,
            echoes: false,
        };
        let (tell, told) = std::sync::mpsc::channel();
        let done = move |made| tell.send(made).unwrap();
        guest.make_socket(kind, Box::new(done));
        let socket = told.recv().unwrap().unwrap();
        // SAFETY: the handle is this process's own, and closed with what has it.
        let socket = unsafe { std::net::UdpSocket::from_raw_socket(socket as RawSocket) };
        if datagrams {
            // Sending gives it an address.
            assert_eq!(socket.send_to(b"here", to).unwrap(), 4);
            assert_eq!(other.recv(&mut [0; 9]).unwrap(), 4);
        }
    }
    // The process runs on as ever.
    guest.channel.reply(Reply::Exit(3));
    assert_eq!(guest.wait().unwrap().code(), Some(3));
}

/// Connections to `to`, one after the other, each over a socket that a guest process makes while it
/// lets go of its own handle of the one before: what became of each within `wait`, and after how long.
fn forwarded(to: std::net::SocketAddr, wait: std::time::Duration, times: usize) -> Vec<String> {
    use dsx_kernel::apart::Later;
    use dsx_kernel::links::{Links, ENDED, MADE};
    use std::time::Instant;
    let (guest, _second, _pool) = two_threads();
    let guest = Arc::new(guest);
    let (raise, raised) = std::sync::mpsc::channel();
    let raise = std::sync::Mutex::new(raise);
    let links = Links::new(&[], move || {
        let _ = raise.lock().unwrap().send(());
    });
    let asked = guest.clone();
    let later: Later = Arc::new(move |ipv6, done| {
        let kind = dsx_syscall::channel::Socket {
            ipv6,
            datagrams: false,
            echoes: false,
        };
        asked.make_socket(kind, done);
    });
    (0..times)
        .map(|_| {
            let begun = Instant::now();
            let link = links.connect_later(to, &later).unwrap();
            // Its control answers this once it has let go of the socket.
            assert!(guest.settle());
            let state = loop {
                let state = links.state(link);
                let left = wait.saturating_sub(begun.elapsed());
                if state & (MADE | ENDED) != 0 || raised.recv_timeout(left).is_err() {
                    break state;
                }
                while links.news(&mut [0; 4]) > 0 {}
            };
            let became = match state {
                _ if state & MADE != 0 => "made".to_owned(),
                _ if state & ENDED != 0 => format!("error {}", links.error(link)),
                _ => "under way".to_owned(),
            };
            println!("{to}: {became} after {:?}", begun.elapsed());
            links.close(link);
            became
        })
        .collect()
}

/// The process closes its own handle of the socket when the kernel's side may have begun to connect
/// it already.
#[test]
fn l_fr21_a_connection_goes_on_when_the_process_lets_go_of_its_socket() {
    if !hypervisor() {
        return;
    }
    // Nobody has this address, so it goes on, or the host's network says that it leads nowhere.
    let nobody = "192.0.2.1:80".parse().unwrap();
    let became = forwarded(nobody, std::time::Duration::from_secs(1), 20);
    let expected = ["under way", "error 101", "error 113"];
    assert!(
        became.iter().all(|it| expected.contains(&it.as_str())),
        "{became:?}"
    );
}

/// The same to a computer that answers, which is no matter of this computer's alone.
#[test]
#[ignore = "reaches another computer: DSX_TEST_FAR, or 1.1.1.1:80"]
fn l_fr21_a_connection_over_a_socket_of_a_guest_process_reaches_another_computer() {
    assert!(hypervisor());
    let far = std::env::var("DSX_TEST_FAR").unwrap_or_else(|_| "1.1.1.1:80".to_owned());
    let became = forwarded(far.parse().unwrap(), std::time::Duration::from_secs(10), 20);
    assert!(became.iter().all(|it| it == "made"), "{became:?}");
}

#[test]
fn fr28_the_names_of_a_guest_process_are_answered_by_the_resolver_of_the_host_and_beside_it() {
    use dsx_names::wire::{self, Name, Rcode, Rdata, TYPE_A};
    use std::io::{Read, Write};
    if !hypervisor() {
        return;
    }
    let (guest, _second, _pool) = two_threads();
    // Both at once, and while neither of the guest's threads asks for anything.
    let pipes = [true, false].map(|datagrams| pipe_of(guest.answers().names(datagrams).unwrap()));
    for (number, pipe) in (1..).zip(pipes) {
        let mut pipe = pipe;
        // More than one, one after the other.
        for id in [number, number + 10] {
            let name = Name::from_dotted("localhost").unwrap();
            let query = wire::encode(&wire::query(id, &name, TYPE_A));
            let length = u16::try_from(query.len()).unwrap().to_be_bytes();
            pipe.write_all(&[&length, &query[..]].concat()).unwrap();
            let mut length = [0; 2];
            pipe.read_exact(&mut length).unwrap();
            let mut answer = vec![0; u16::from_be_bytes(length).into()];
            pipe.read_exact(&mut answer).unwrap();
            let answer = wire::parse(&answer).unwrap();
            assert_eq!((answer.id, answer.rcode), (id, Rcode::NoError));
            let here = Rdata::Raw(vec![127, 0, 0, 1]);
            assert!(answer.answers.iter().any(|one| one.data == here));
        }
    }
    let (pipe, _fetch) = guest.answers().proxy().unwrap();
    let head = b"no request at all";
    let length = (head.len() as u32).to_le_bytes();
    let mut pipe = pipe_of(pipe);
    pipe.write_all(&[&length[..], head].concat()).unwrap();
    pipe.read_exact(&mut [0; 12]).unwrap();
    // What reads what a program and other computers wrote is in another process, which has none of the
    // kernel's memory. This one has never asked for it.
    for library in ["dnsapi.dll", "winhttp.dll"] {
        assert!(!asked_itself(&guest, library), "{library}");
        assert!(
            !libraries_of(&guest).iter().any(|it| it == library),
            "{library}"
        );
    }
    // It goes with the process.
    assert_eq!(guest.answers().runs().len(), 1);
    guest.channel.reply(Reply::Exit(3));
    assert_eq!(guest.wait().unwrap().code(), Some(3));
}

/// A pipe that was given to this test to close it.
fn pipe_of(end: dsx_kernel::links::PipeEnd) -> std::fs::File {
    use std::os::windows::io::FromRawHandle;
    // SAFETY: a handle of this process's that nobody else here has.
    unsafe { std::fs::File::from_raw_handle(end.reads as _) }
}

/// The process says which pages of a file it holds, by its own name for the file, and holds none of
/// one it was only given.
#[test]
fn nfr1_a_guest_process_says_which_pages_of_files_it_holds_and_lets_go_of_them() {
    if !hypervisor() {
        return;
    }
    let path = std::env::temp_dir().join(format!("dsx-guest-held-{}", std::process::id()));
    std::fs::write(&path, vec![5; 32 * PAGE as usize]).unwrap();
    let on_disk = std::fs::File::open(&path).unwrap();
    let files = [0, 1].map(|_| FileMemory::of(&on_disk, false).unwrap());
    let (guest, _second, _pool) = two_threads();
    let held = || {
        let (pool, files): (Vec<_>, Vec<_>) =
            (guest.held().unwrap().into_iter()).partition(|one| one.file == POOL);
        // The queue of changes, which it reads, is in the kernel's memory.
        assert!(!pool.is_empty());
        files
    };
    assert_eq!(held(), []);
    let theirs = (files.each_ref()).map(|file| guest.give_file(file.handle(), false).unwrap());
    assert!(guest.changes.push(Change::MapFile {
        guest: 0x80_0000,
        pages: 16,
        file: theirs[0],
        at: 16 * PAGE,
        access: Access::READ,
    }));
    assert!(guest.settle());
    let now = held();
    assert_eq!(now.len(), 1, "{now:?}");
    assert_eq!((now[0].file, now[0].at), (theirs[0], 16 * PAGE));
    assert_ne!(now[0].pages, 0);
    // Told so, it holds none once it says that it is through, with its compartment as it was.
    guest.rest_files().unwrap();
    assert_eq!(held(), []);
    // The process runs on as ever.
    guest.channel.reply(Reply::Exit(3));
    assert_eq!(guest.wait().unwrap().code(), Some(3));
    drop((files, on_disk));
    let _ = std::fs::remove_file(path);
}

#[test]
fn fr48_a_guest_process_runs_a_second_thread_and_outlives_it() {
    if !hypervisor() {
        return;
    }
    let (guest, second, _pool) = two_threads();
    // The second thread ends. The process does not: the first thread runs on.
    second.reply(Reply::Return(0));
    assert_eq!(number_and_first(second.next()).0, EXIT);
    second.reply(Reply::End);
    guest.channel.reply(Reply::Return(0));
    assert_eq!(number_and_first(guest.channel.next()).0, EXIT_GROUP);
    guest.channel.reply(Reply::Exit(9));
    assert_eq!(guest.wait().unwrap().code(), Some(9));
}

#[test]
fn fr48_a_thread_starts_in_a_process_whose_other_threads_have_all_ended() {
    if !hypervisor() {
        return;
    }
    let (guest, second, _pool) = two_threads();
    // Both end. The kernel made a third before that, and starts it here only now.
    guest.channel.reply(Reply::End);
    second.reply(Reply::End);
    std::thread::sleep(std::time::Duration::from_millis(100));
    let third = guest.thread().unwrap();
    started(third.next());
    let mut frame = entry();
    frame[FRAME_RIP] = SECOND_AT;
    frame[FRAME_FS_BASE] = DATA_AT;
    third.reply(Reply::SetFrame(frame));
    assert_eq!(number_and_first(third.next()), (GETTID, MARK));
    third.reply(Reply::Exit(4));
    assert_eq!(guest.wait().unwrap().code(), Some(4));
}

/// The host's thread of one that ended is the process's next: on the same channel, and with a new
/// thread's registers.
#[test]
fn nfr4_a_thread_that_ended_is_the_processs_next_with_nothing_in_its_registers() {
    if !hypervisor() {
        return;
    }
    let (guest, second, _pool) = two_threads();
    assert!(guest.waiting().is_none());
    assert!(guest.waits_on(&second));
    second.reply(Reply::Again);
    // One waits, and no more than one.
    assert!(!guest.waits_on(&guest.channel));
    let (third, _) = guest.waiting().unwrap();
    assert!(Arc::ptr_eq(&third, &second));
    assert!(guest.waiting().is_none());
    third.reply(Reply::WantFrame);
    let Some(Request::Frame(frame)) = third.next() else {
        panic!("the thread's registers were expected");
    };
    // The one before had the mark in its first argument, and the base of its FS.
    let general = [0, 1, 2, 3, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15];
    assert_eq!(general.map(|register| frame[register]), [0; 15]);
    assert_eq!(frame[FRAME_FS_BASE], 0);
    let mut frame = entry();
    frame[FRAME_RIP] = SECOND_AT;
    frame[FRAME_FS_BASE] = DATA_AT;
    third.reply(Reply::SetFrame(frame));
    assert_eq!(number_and_first(third.next()), (GETTID, MARK));

    // It is sent away before another program runs, and a new one is made then.
    assert!(guest.waits_on(&third));
    third.reply(Reply::Again);
    guest.none_waits();
    assert!(guest.waiting().is_none());
    let fourth = guest.thread().unwrap();
    assert!(!Arc::ptr_eq(&fourth, &third));
    started(fourth.next());
    // One that is told so before it ran at all is the next as well.
    assert!(guest.waits_on(&fourth));
    fourth.reply(Reply::Again);
    assert!(guest.waiting().is_some());
    guest.channel.reply(Reply::Exit(4));
    assert_eq!(guest.wait().unwrap().code(), Some(4));
}

/// A program that makes threads has the next one there before it asks. Once its threads end it has those, and
/// none is made that nobody asked for.
#[test]
fn nfr4_the_next_thread_is_made_while_none_ended() {
    if !hypervisor() {
        return;
    }
    let (guest, second, _pool) = two_threads();
    let guest = Arc::new(guest);
    let runs = |channel: &dsx_syscall::Channel| {
        let mut frame = entry();
        frame[FRAME_RIP] = SECOND_AT;
        frame[FRAME_FS_BASE] = DATA_AT;
        channel.reply(Reply::SetFrame(frame));
        assert_eq!(number_and_first(channel.next()), (GETTID, MARK));
    };
    assert!(guest.waiting().is_none());
    let mut last = second;
    for _ in 0..3 {
        guest.clone().makes_next();
        // Who asks before it is there waits for that very one. One more is not made beside it.
        guest.clone().makes_next();
        let (next, _) = guest.waiting().expect("one was being made");
        assert!(guest.waiting().is_none());
        assert!(!Arc::ptr_eq(&next, &last));
        runs(&next);
        last = next;
    }
    // One ends, and is the next. Another is not made for it.
    assert!(guest.waits_on(&last));
    last.reply(Reply::Again);
    let (next, _) = guest.waiting().unwrap();
    assert!(Arc::ptr_eq(&next, &last));
    guest.clone().makes_next();
    assert!(guest.waiting().is_none());
    // None is left, nor on its way, as another program is to run.
    guest.clone().makes_next();
    guest.none_waits();
    assert!(guest.waiting().is_none());
    // Whoever made the last one lets go of the process right after it said so.
    let mut held = guest;
    let guest = loop {
        match Arc::try_unwrap(held) {
            Ok(guest) => break guest,
            Err(still) => held = still,
        }
        std::thread::yield_now();
    };
    guest.channel.reply(Reply::Exit(4));
    assert_eq!(guest.wait().unwrap().code(), Some(4));
}

#[test]
fn fr48_a_guest_process_runs_another_program_with_nothing_of_the_first_left() {
    if !hypervisor() {
        return;
    }
    // mov eax, 39; syscall
    let first = [0xB8, 0x27, 0x00, 0x00, 0x00, 0x0F, 0x05];
    // mov eax, 186; syscall; mov al, [DATA_AT]
    let second = [
        0xB8, 0xBA, 0x00, 0x00, 0x00, 0x0F, 0x05, 0x8A, 0x04, 0x25, 0x00, 0x00, 0x60, 0x00,
    ];
    let pool = Arc::new(Pool::create(16 * PAGE).unwrap());
    pool.commit(0, 8 * PAGE).unwrap();
    pool.write(2 * PAGE, &first).unwrap();
    pool.write(4 * PAGE, &second).unwrap();
    let guest = Guest::start(Path::new(HOST), &pool, 0, 2, [0; 9], &Asked::default()).unwrap();
    let channel = guest.channel.clone();
    started(channel.next());
    // Three pages side by side, each from elsewhere: they go together.
    for (page, at) in [(0, 2), (1, 5), (2, 3)] {
        let change = map(CODE_AT + page * PAGE, at * PAGE, Access::READ_EXECUTE);
        assert!(guest.changes.push(change));
    }
    assert!(guest
        .changes
        .push(map(DATA_AT, 3 * PAGE, Access::READ_WRITE)));
    channel.reply(Reply::SetFrame(entry()));
    assert_eq!(number_and_first(channel.next()).0, GETPID);

    // The call brings another program, whose changes come through a queue of its own. The
    // old queue's pages are something else by then.
    channel.reply(Reply::Renew {
        changes_at: 6 * PAGE,
        changes_pages: 2,
        piece: 0,
    });
    assert_eq!(channel.next(), Some(Request::Renewed));
    pool.write(0, &[0xFF; 64]).unwrap();
    let changes = dsx_memory::Changes::new(pool.clone(), 6 * PAGE, 2);
    channel.reply(Reply::End);
    let thread = guest.thread().unwrap();
    started(thread.next());
    assert!(changes.push(map(CODE_AT, 4 * PAGE, Access::READ_EXECUTE)));
    thread.reply(Reply::SetFrame(entry()));
    assert_eq!(number_and_first(thread.next()).0, GETTID);
    thread.reply(Reply::Return(0));
    // The first program's data is not there for the second.
    assert_eq!(
        thread.next(),
        Some(Request::Memory {
            address: DATA_AT,
            write: false,
            execute: false
        })
    );
    thread.reply(Reply::Exit(6));
    assert_eq!(guest.wait().unwrap().code(), Some(6));
}

/// The thread that takes the process on to another program is the new one's first. Its registers are a
/// new thread's, and a breakpoint of the old program stops it no more.
#[test]
fn fr48_the_thread_that_brings_another_program_has_nothing_of_the_first_left() {
    if !hypervisor() {
        return;
    }
    // mov rax, 0x1122334455667788; movq xmm0, rax; mov rbx, rax; mov eax, 39; syscall
    let code = [
        0x48, 0xB8, 0x88, 0x77, 0x66, 0x55, 0x44, 0x33, 0x22, 0x11, 0x66, 0x48, 0x0F, 0x6E, 0xC0,
        0x48, 0x89, 0xC3, 0xB8, 0x27, 0x00, 0x00, 0x00, 0x0F, 0x05,
    ];
    let pool = Arc::new(Pool::create(16 * PAGE).unwrap());
    pool.commit(0, 8 * PAGE).unwrap();
    pool.write(4 * PAGE, &code).unwrap();
    let guest = Guest::start(Path::new(HOST), &pool, 0, 2, [0; 9], &Asked::default()).unwrap();
    let channel = guest.channel.clone();
    let has = || {
        channel.reply(Reply::WantFrame);
        let Some(Request::Frame(frame)) = channel.next() else {
            panic!("the thread's registers were expected");
        };
        channel.reply(Reply::WantState);
        let Some(Request::Extended { len, .. }) = channel.next() else {
            panic!("the thread's extended state was expected");
        };
        let mut state = channel.state_left(len).unwrap();
        // Which parts hold values, in the area's header, is not compared: one that holds none has those
        // it starts with written out, and it may be said of them either way.
        state[512..520].fill(0);
        (frame, state)
    };
    started(channel.next());
    let new = has();
    let text = map(CODE_AT, 4 * PAGE, Access::READ_EXECUTE);
    assert!(guest.changes.push(text));
    channel.reply(Reply::SetFrame(entry()));
    assert_eq!(number_and_first(channel.next()).0, GETPID);
    assert!(has() != new);
    // A breakpoint at the code's first instruction: DR0 has it, and DR7 turns it on. The bit of DR7
    // that is always 1 is no breakpoint's, and a thread takes none that has it.
    channel.reply(Reply::SetDebug([CODE_AT, 0, 0, 0, 1]));
    assert_eq!(channel.next(), Some(Request::DebugSet { taken: true }));

    channel.reply(Reply::Renew {
        changes_at: 6 * PAGE,
        changes_pages: 2,
        piece: 0,
    });
    assert_eq!(channel.next(), Some(Request::Renewed));
    assert!(has() == new, "something of the first program is left");
    let changes = dsx_memory::Changes::new(pool.clone(), 6 * PAGE, 2);
    assert!(changes.push(text));
    channel.reply(Reply::SetFrame(entry()));
    assert_eq!(number_and_first(channel.next()).0, GETPID);
    channel.reply(Reply::Exit(6));
    assert_eq!(guest.wait().unwrap().code(), Some(6));
}

#[test]
fn fr48_a_guest_process_ends_when_one_thread_is_told_so_whatever_the_others_do() {
    if !hypervisor() {
        return;
    }
    let (guest, second, _pool) = two_threads();
    // The first thread still waits for its answer when the second ends the process.
    second.reply(Reply::Exit(3));
    assert_eq!(guest.channel.next(), None);
    assert_eq!(second.next(), None);
    assert_eq!(guest.wait().unwrap().code(), Some(3));
}

#[test]
fn fr48_the_kernel_side_stops_waiting_when_a_guest_process_ends() {
    if !hypervisor() {
        return;
    }
    let pool = Arc::new(Pool::create(4 * PAGE).unwrap());
    pool.commit(0, 2 * PAGE).unwrap();
    let guest = Guest::start(Path::new(HOST), &pool, 0, 2, [0; 9], &Asked::default()).unwrap();
    let channel = guest.channel.clone();
    started(channel.next());
    channel.reply(Reply::Exit(3));
    // The process is gone, so no request comes, and the wait for one ends.
    assert_eq!(channel.next(), None);
    assert_eq!(guest.wait().unwrap().code(), Some(3));
}

/// The process's control thread panics at a change that the kernel never made, and the kernel's side
/// waits for that thread's word. Only the end of the whole process can tell it that none comes.
#[test]
fn nfr5_whoever_waits_for_a_guest_process_that_panics_is_told_by_its_end() {
    if !hypervisor() {
        return;
    }
    let pool = Arc::new(Pool::create(16 * PAGE).unwrap());
    pool.commit(0, 2 * PAGE).unwrap();
    let guest =
        Arc::new(Guest::start(Path::new(HOST), &pool, 0, 2, [0; 9], &Asked::default()).unwrap());
    started(guest.channel.next());
    // The count of a change whose record is all zeros.
    pool.write(0, &1u64.to_le_bytes()).unwrap();
    let (tell, told) = std::sync::mpsc::channel();
    let asked = guest.clone();
    // Not joined: without the process's end it never comes back.
    std::thread::spawn(move || tell.send(asked.settle()));
    let settled = told.recv_timeout(std::time::Duration::from_secs(20));
    assert_eq!(
        settled,
        Ok(false),
        "the process lived on without the thread that answers the kernel"
    );
}

#[test]
fn fr48_a_guest_process_ends_when_the_kernel_side_lets_go_of_it() {
    if !hypervisor() {
        return;
    }
    // jmp to itself: a process that would run for ever.
    let (queue, text) = (0, 2 * PAGE);
    let pool = Arc::new(Pool::create(16 * PAGE).unwrap());
    pool.commit(0, 3 * PAGE).unwrap();
    pool.write(text, &[0xEB, 0xFE]).unwrap();
    let guest = Guest::start(Path::new(HOST), &pool, queue, 2, [0; 9], &Asked::default()).unwrap();
    let channel = guest.channel.clone();
    started(channel.next());
    assert!(guest.changes.push(map(CODE_AT, text, Access::READ_EXECUTE)));
    channel.reply(Reply::SetFrame(entry()));

    // Nothing tells the process to end. The kernel's side drops it, as it also does when the
    // kernel's process ends, and the wait for the thread's next request ends with it.
    drop(guest);
    let (send, ended) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = send.send(channel.next());
    });
    assert_eq!(
        ended.recv_timeout(std::time::Duration::from_secs(10)),
        Ok(None),
        "the guest process outlived the kernel's side"
    );
}

/// The host has a process's memory back only when the process is gone, which is after the kernel let
/// go of it. The kernel that waits for memory hears of it then, and knows until then that some is
/// on its way.
#[test]
fn nfr2_the_kernel_hears_when_a_process_it_let_go_of_has_ended() {
    if !hypervisor() {
        return;
    }
    let ends = Arc::new(Ends::default());
    let (send, told) = std::sync::mpsc::channel();
    let seen = Arc::downgrade(&ends);
    ends.tell(Box::new(move || {
        let _ = send.send(seen.upgrade().map(|ends| ends.leaving()));
    }));
    let start = || {
        let pool = Arc::new(Pool::create(4 * PAGE).unwrap());
        pool.commit(0, 2 * PAGE).unwrap();
        let guest = Guest::start(Path::new(HOST), &pool, 0, 2, [0; 9], &Asked::default()).unwrap();
        let guest = guest.counted(&ends);
        started(guest.channel.next());
        guest
    };
    let soon = std::time::Duration::from_secs(10);

    // The kernel lets go of one that runs.
    let guest = start();
    assert!(!ends.leaving(), "a process that runs is on no way out");
    drop(guest);
    assert_eq!(told.recv_timeout(soon), Ok(Some(false)));

    // One ends by itself, and is let go of when it is gone.
    let guest = start();
    guest.channel.reply(Reply::Exit(0));
    assert_eq!(told.recv_timeout(soon), Ok(Some(false)));
    drop(guest);
    assert!(
        !ends.leaving(),
        "a process that had ended is still waited for"
    );
    assert!(told.try_recv().is_err(), "one end was told twice");
}

#[test]
fn fr48_a_guest_process_that_rests_goes_on_when_the_kernel_changes_its_memory() {
    if !hypervisor() {
        return;
    }
    let (guest, second, _pool) = two_threads();
    // Both threads wait in the kernel for longer than a process keeps its compartment for, and
    // what is made again to apply a change is made on the thread of the control channel.
    std::thread::sleep(std::time::Duration::from_secs(35));
    assert!(guest.changes.push(Change::Unmap {
        guest: DATA_AT,
        pages: 1,
    }));
    assert!(
        guest.settle(),
        "the process ended instead: {:?}",
        guest.wait()
    );
    second.reply(Reply::Exit(3));
    assert_eq!(guest.wait().unwrap().code(), Some(3));
}

#[test]
fn fr48_a_program_that_cannot_be_started_is_an_error_not_a_wait() {
    let pool = Arc::new(Pool::create(4 * PAGE).unwrap());
    assert!(Guest::start(
        Path::new("no-such-program.exe"),
        &pool,
        0,
        2,
        [0; 9],
        &Asked::default()
    )
    .is_err());
}

#[test]
fn fr48_the_kernel_stops_a_thread_whose_code_asks_for_nothing_and_sends_it_elsewhere() {
    if !hypervisor() {
        return;
    }
    // jmp to itself. At SECOND_AT: mov eax, 60; syscall
    let (spins, leaves) = ([0xEB, 0xFE], [0xB8, 0x3C, 0x00, 0x00, 0x00, 0x0F, 0x05]);
    let (queue, text) = (0, 2 * PAGE);
    let pool = Arc::new(Pool::create(16 * PAGE).unwrap());
    pool.commit(0, 3 * PAGE).unwrap();
    pool.write(text, &spins).unwrap();
    pool.write(text + (SECOND_AT - CODE_AT), &leaves).unwrap();
    let guest = Guest::start(Path::new(HOST), &pool, queue, 2, [0; 9], &Asked::default()).unwrap();
    let channel = guest.channel.clone();

    let place = started(channel.next());
    assert!(guest.changes.push(map(CODE_AT, text, Access::READ_EXECUTE)));
    channel.reply(Reply::SetFrame(entry()));

    // The code runs and never asks for anything. The kernel stops it, reads where it stood,
    // and has it go on somewhere else: what handing a signal to a running thread takes.
    guest.stop(place);
    assert_eq!(channel.next(), Some(Request::Stopped));
    channel.reply(Reply::WantFrame);
    let Some(Request::Frame(mut frame)) = channel.next() else {
        panic!("the thread's frame was expected");
    };
    assert_eq!(frame[FRAME_RIP], CODE_AT);
    frame[FRAME_RIP] = SECOND_AT;
    channel.reply(Reply::SetFrame(frame));
    assert_eq!(number_and_first(channel.next()).0, EXIT);
    channel.reply(Reply::Exit(0));
    assert_eq!(guest.wait().unwrap().code(), Some(0));
}

#[test]
fn nfr4_a_call_that_needs_every_register_brings_them() {
    if !hypervisor() {
        return;
    }
    // mov ebx, 77; mov eax, 39; syscall; mov eax, 15; syscall; jmp to itself
    let code = [
        0xBB, 0x4D, 0x00, 0x00, 0x00, 0xB8, 0x27, 0x00, 0x00, 0x00, 0x0F, 0x05, 0xB8, 0x0F, 0x00,
        0x00, 0x00, 0x0F, 0x05, 0xEB, 0xFE,
    ];
    let (queue, text) = (0, 2 * PAGE);
    let pool = Arc::new(Pool::create(16 * PAGE).unwrap());
    pool.commit(0, 3 * PAGE).unwrap();
    pool.write(text, &code).unwrap();
    let guest = Guest::start(Path::new(HOST), &pool, queue, 2, [0; 9], &Asked::default()).unwrap();
    let channel = guest.channel.clone();

    started(channel.next());
    assert!(guest.changes.push(map(CODE_AT, text, Access::READ_EXECUTE)));
    channel.reply(Reply::SetFrame(entry()));
    // An ordinary call costs no more than it has to.
    assert_eq!(number_and_first(channel.next()).0, GETPID);
    assert_eq!(channel.frame_left(), None);
    channel.reply(Reply::Return(0));

    // The return from a signal's handler: what came with it is what the thread says when asked.
    assert_eq!(number_and_first(channel.next()).0, 15);
    let left = channel.frame_left().expect("the thread's registers");
    assert_eq!(left[FRAME_RIP], CODE_AT + 19);
    assert!(left.contains(&77));
    channel.reply(Reply::WantFrame);
    assert_eq!(channel.next(), Some(Request::Frame(left)));
    // They were for that request alone.
    assert_eq!(channel.frame_left(), None);
    channel.reply(Reply::Exit(0));
    assert_eq!(guest.wait().unwrap().code(), Some(0));
}

#[test]
fn fr48_the_kernel_reads_and_replaces_a_threads_vector_registers() {
    if !hypervisor() {
        return;
    }
    // mov rax, 0x1122334455667788; movq xmm0, rax; mov eax, 39; syscall;
    // movq rdi, xmm0; mov eax, 60; syscall
    let code = [
        0x48, 0xB8, 0x88, 0x77, 0x66, 0x55, 0x44, 0x33, 0x22, 0x11, 0x66, 0x48, 0x0F, 0x6E, 0xC0,
        0xB8, 0x27, 0x00, 0x00, 0x00, 0x0F, 0x05, 0x66, 0x48, 0x0F, 0x7E, 0xC7, 0xB8, 0x3C, 0x00,
        0x00, 0x00, 0x0F, 0x05,
    ];
    // XMM0 in the area's first part, as `fxsave` lays it out.
    const XMM0: usize = 160;
    let (queue, text) = (0, 2 * PAGE);
    let pool = Arc::new(Pool::create(16 * PAGE).unwrap());
    pool.commit(0, 3 * PAGE).unwrap();
    pool.write(text, &code).unwrap();
    let guest = Guest::start(Path::new(HOST), &pool, queue, 2, [0; 9], &Asked::default()).unwrap();
    let channel = guest.channel.clone();

    started(channel.next());
    assert!(guest.changes.push(map(CODE_AT, text, Access::READ_EXECUTE)));
    channel.reply(Reply::SetFrame(entry()));
    assert_eq!(number_and_first(channel.next()).0, GETPID);

    // The thread waits in the kernel with its value in XMM0. The kernel has the state left in the
    // channel, as for a signal's frame.
    let applied = guest.changes.applied();
    channel.reply(Reply::WantState);
    let Some(Request::Extended { len, features, .. }) = channel.next() else {
        panic!("the thread's extended state was expected");
    };
    // The legacy part and the header at least, with x87 and SSE among the parts.
    assert!((576..=STATE as u64).contains(&len), "{len} bytes");
    assert_eq!(features & 3, 3);
    let mut area = channel.state_left(len).unwrap();
    assert_eq!(area[XMM0..XMM0 + 8], 0x1122_3344_5566_7788u64.to_le_bytes());

    // An area that is none is not taken, and the thread is as it was.
    assert!(channel.leave_state(&area[..64]));
    channel.reply(Reply::SetState { len: 64 });
    assert_eq!(channel.next(), Some(Request::ExtendedSet { taken: false }));
    channel.reply(Reply::SetState { len: u64::MAX });
    assert_eq!(channel.next(), Some(Request::ExtendedSet { taken: false }));

    // The kernel gives the state back with another value, as a handler's return does.
    area[XMM0..XMM0 + 8].copy_from_slice(&MARK.to_le_bytes());
    assert!(channel.leave_state(&area));
    channel.reply(Reply::SetState { len });
    assert_eq!(channel.next(), Some(Request::ExtendedSet { taken: true }));
    // Nothing of it was a change to the process's memory.
    assert_eq!(guest.changes.applied(), applied);
    channel.reply(Reply::Return(0));
    assert_eq!(number_and_first(channel.next()), (EXIT, MARK));
    channel.reply(Reply::Exit(0));
    assert_eq!(guest.wait().unwrap().code(), Some(0));
}

#[test]
fn fr48_a_stop_asked_of_a_thread_that_waits_in_the_kernel_is_not_lost() {
    if !hypervisor() {
        return;
    }
    // mov eax, 39; syscall; jmp to itself
    let code = [0xB8, 0x27, 0x00, 0x00, 0x00, 0x0F, 0x05, 0xEB, 0xFE];
    let (queue, text) = (0, 2 * PAGE);
    let pool = Arc::new(Pool::create(16 * PAGE).unwrap());
    pool.commit(0, 3 * PAGE).unwrap();
    pool.write(text, &code).unwrap();
    let guest = Guest::start(Path::new(HOST), &pool, queue, 2, [0; 9], &Asked::default()).unwrap();
    let channel = guest.channel.clone();

    let place = started(channel.next());
    assert!(guest.changes.push(map(CODE_AT, text, Access::READ_EXECUTE)));
    channel.reply(Reply::SetFrame(entry()));
    assert_eq!(number_and_first(channel.next()).0, GETPID);

    // The thread waits for the call's answer when the stop is asked. The answer comes, and
    // then the thread says it stopped, behind the call and with its result.
    guest.stop(place);
    channel.reply(Reply::Return(5));
    assert_eq!(channel.next(), Some(Request::Stopped));
    channel.reply(Reply::WantFrame);
    let Some(Request::Frame(frame)) = channel.next() else {
        panic!("the thread's frame was expected");
    };
    assert_eq!((frame[0], frame[FRAME_RIP]), (5, CODE_AT + 7));

    // It runs on, and a second stop is a stop of its own.
    channel.reply(Reply::Resume);
    guest.stop(place);
    assert_eq!(channel.next(), Some(Request::Stopped));
    channel.reply(Reply::Exit(0));
    assert_eq!(guest.wait().unwrap().code(), Some(0));
}

/// The kernel's side hands the thread its answer and sleeps with the same call. An interrupt stops the
/// thread all the same, whether it comes while that call is made, or while the code runs.
#[test]
fn nfr4_an_interrupt_reaches_a_thread_that_was_handed_its_answer() {
    if !hypervisor() {
        return;
    }
    // jmp to itself
    let code = [0xEB, 0xFE];
    let pool = Arc::new(Pool::create(8 * PAGE).unwrap());
    pool.commit(0, 3 * PAGE).unwrap();
    pool.write(2 * PAGE, &code).unwrap();
    let guest = Guest::start(Path::new(HOST), &pool, 0, 2, [0; 9], &Asked::default()).unwrap();
    let channel = guest.channel.clone();
    let place = started(channel.next());
    assert!(guest
        .changes
        .push(map(CODE_AT, 2 * PAGE, Access::READ_EXECUTE)));
    let mut reply = Reply::SetFrame(entry());
    for round in 0..200u64 {
        // Each stop comes a little later than the one before.
        let stopped = std::thread::scope(|scope| {
            scope.spawn(|| {
                let from = std::time::Instant::now();
                while from.elapsed().as_micros() < u128::from(round) {
                    std::hint::spin_loop();
                }
                guest.stop(place);
            });
            let next = std::mem::replace(&mut reply, Reply::Resume);
            channel.reply_and_next(next)
        });
        assert_eq!(stopped, Some(Request::Stopped));
    }
    channel.reply(Reply::Exit(0));
    assert_eq!(guest.wait().unwrap().code(), Some(0));
}

/// A process that can empty itself, or without `empties` one that cannot.
fn for_children(pool: &Arc<Pool>, empties: bool) -> Guest {
    Waiting::start(
        None,
        Path::new(HOST),
        pool,
        &Asked::default(),
        [0; 9],
        &[],
        false,
    )
    .and_then(|waiting| waiting.empties(empties).begin(0, 2))
    .unwrap()
}

/// The program of a child ended, and the process empties itself for the next one: that one has the
/// registers of a new thread, no breakpoint of the old program, nothing at its addresses, and a channel
/// that says nothing of it.
#[test]
fn x_fr23_a_process_that_emptied_itself_runs_the_next_child_as_a_new_one() {
    if !hypervisor() {
        return;
    }
    // mov rax, MARK; movq xmm0, rax; mov rbx, rax; mov rdi, rax; mov eax, 39; syscall;
    // mov al, [DATA_AT]
    let mut code = vec![0x48, 0xB8];
    code.extend(MARK.to_le_bytes());
    code.extend([
        0x66, 0x48, 0x0F, 0x6E, 0xC0, 0x48, 0x89, 0xC3, 0x48, 0x89, 0xC7, 0xB8, 0x27, 0, 0, 0,
        0x0F, 0x05, 0x8A, 0x04, 0x25, 0, 0, 0x60, 0,
    ]);
    let pool = Arc::new(Pool::create(16 * PAGE).unwrap());
    pool.commit(0, 8 * PAGE).unwrap();
    pool.write(4 * PAGE, &code).unwrap();
    let guest = for_children(&pool, true);
    let channel = guest.channel.clone();
    let has = || {
        channel.reply(Reply::WantFrame);
        let Some(Request::Frame(frame)) = channel.next() else {
            panic!("the thread's registers were expected");
        };
        channel.reply(Reply::WantState);
        let Some(Request::Extended { len, .. }) = channel.next() else {
            panic!("the thread's extended state was expected");
        };
        let mut state = channel.state_left(len).unwrap();
        // As in the test above: which parts hold values is not compared.
        state[512..520].fill(0);
        (frame, state)
    };
    started(channel.next());
    let new = has();
    let text = map(CODE_AT, 4 * PAGE, Access::READ_EXECUTE);
    let data = map(DATA_AT, 3 * PAGE, Access::READ_WRITE);
    assert!(guest.changes.push(text) && guest.changes.push(data));
    channel.reply(Reply::SetFrame(entry()));
    assert_eq!(number_and_first(channel.next()), (GETPID, MARK));
    channel.reply(Reply::SetDebug([CODE_AT, 0, 0, 0, 1]));
    assert_eq!(channel.next(), Some(Request::DebugSet { taken: true }));

    channel.reply(Reply::Empty);
    // The piece with the queue, the only one it had, was the program's.
    assert_eq!(channel.next(), Some(Request::Emptied { went: 1 }));
    assert_eq!(channel.pieces_left(1), Some(vec![0]));
    guest.emptied(Some(&[0]));
    assert_eq!(guest.given(), []);
    // The old queue is something else by now, and the process reads it no more.
    pool.write(0, &[0xFF; 64]).unwrap();
    let (handle, made) = pool.piece(0).unwrap();
    let piece = guest.give_piece(0, handle, made).unwrap();
    channel.reply(Reply::Renew {
        changes_at: 6 * PAGE,
        changes_pages: 2,
        piece,
    });
    assert_eq!(channel.next(), Some(Request::Renewed));
    assert!(has() == new, "something of the last program is left");
    let changes = dsx_memory::Changes::new(pool.clone(), 6 * PAGE, 2);
    // The page is not there before it is the new program's, and no breakpoint stops it there.
    channel.reply(Reply::SetFrame(entry()));
    let Some(Request::Memory { address, .. }) = channel.next() else {
        panic!("the last program's code is still there");
    };
    assert_eq!(address, CODE_AT);
    assert!(changes.push(text));
    channel.reply(Reply::Resume);
    assert_eq!(number_and_first(channel.next()), (GETPID, MARK));
    channel.reply(Reply::Return(0));
    assert!(matches!(
        channel.next(),
        Some(Request::Memory {
            address: DATA_AT,
            ..
        })
    ));
    channel.reply(Reply::Exit(6));
    assert_eq!(guest.wait().unwrap().code(), Some(6));
}

/// One that kept what it let go of as it was may not have a next program: it ends itself.
#[test]
fn x_fr23_a_process_that_was_not_to_empty_itself_ends_when_it_is_asked_to() {
    if !hypervisor() {
        return;
    }
    let pool = Arc::new(Pool::create(16 * PAGE).unwrap());
    pool.commit(0, 8 * PAGE).unwrap();
    let guest = for_children(&pool, false);
    started(guest.channel.next());
    guest.channel.reply(Reply::Empty);
    assert_eq!(guest.channel.next(), None);
    assert_ne!(guest.wait().unwrap().code(), Some(0));
}
