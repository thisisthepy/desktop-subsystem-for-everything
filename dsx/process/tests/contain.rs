//! A guest's processes inside the host's container: they make compartments and run code
//! there, and the host refuses them the user's files and settings.
//!
//! This needs the computer's hypervisor. Where it is off, the test says so and passes without
//! running.
#![cfg(all(windows, target_arch = "x86_64"))]

use dsx_memory::{Access, Change, Pool, PAGE};
use dsx_process::contain::Container;
use dsx_process::guests::Process;
use dsx_process::kernel::{Asked, Guest};
use dsx_syscall::x86_64::{FRAME_RFLAGS, FRAME_RIP};
use dsx_syscall::{Compartment, Frame, Reply, Request};
use std::fs::File;
use std::io::{BufRead, BufReader, ErrorKind, Read, Write};
use std::net::ToSocketAddrs;
use std::os::windows::io::OwnedHandle;
use std::path::Path;
use std::sync::Arc;
use windows_sys::Win32::Foundation::ERROR_ACCESS_DENIED;
use windows_sys::Win32::System::Registry::{
    RegCloseKey, RegOpenKeyExW, HKEY_CURRENT_USER, KEY_SET_VALUE,
};

const HOST: &str = env!("CARGO_BIN_EXE_dsx-process-host");
const TEST: &str = "fr52_a_guest_process_in_the_container_runs_code_and_is_refused_the_users_files";
/// Set for the run of this test that is inside the container.
const INSIDE: &str = "DSX_TEST_INSIDE_THE_CONTAINER";
/// The folder that the run inside may write in.
const SHARED: &str = "DSX_TEST_SHARED_FOLDER";
/// Set where this computer finds the name [`SERVERS`], which a server knows and Windows does not.
const NAMED: &str = "DSX_TEST_FINDS_NAMES";
const SERVERS: &str = "example.com";
const CODE_AT: u64 = 0x40_0000;
const GETPID: u64 = 39;

#[test]
fn fr52_a_guest_process_in_the_container_runs_code_and_is_refused_the_users_files() {
    if std::env::var_os(INSIDE).is_some() {
        return inside();
    }
    if !Compartment::available() {
        eprintln!("skipped: this computer's hypervisor is off");
        return;
    }
    // What is refused inside is the user's own to do outside, or the refusals say nothing.
    assert_eq!(write_to_the_users_registry(), 0);
    let name = format!("dsx.test.contain.{}", std::process::id());
    // The test program and the guest process's program are both below this folder.
    let programs = Path::new(HOST).parent().unwrap();
    let container = Container::open(&name).unwrap();
    let shared = std::env::temp_dir().join(&name);
    std::fs::create_dir_all(&shared).unwrap();
    // The user may change this folder and what is below it, and has no right beyond that, as on
    // a disk other than the host's own.
    let user = std::env::var("USERNAME").unwrap();
    let limited = std::process::Command::new("icacls")
        .arg(&shared)
        .args(["/inheritance:r", "/grant", &format!("{user}:(OI)(CI)M")])
        .output()
        .unwrap();
    assert!(limited.status.success(), "{limited:?}");
    std::fs::create_dir_all(shared.join("inner")).unwrap();
    std::fs::write(shared.join("inner/old"), "old").unwrap();
    let admitted = container
        .admit(programs)
        .and_then(|()| container.admit_writing(&shared));
    // The only test of this program, so nothing else reads the environment meanwhile.
    std::env::set_var(INSIDE, "1");
    std::env::set_var(SHARED, &shared);
    match (SERVERS, 443).to_socket_addrs() {
        Ok(_) => std::env::set_var(NAMED, "1"),
        Err(why) => eprintln!("{SERVERS} is not asked for inside: {why}"),
    }
    let (input, answers) = std::io::pipe().unwrap();
    let (says, output) = std::io::pipe().unwrap();
    let [input, output] = [OwnedHandle::from(input), output.into()].map(File::from);
    let started = admitted.and_then(|()| {
        let own = std::env::current_exe().unwrap();
        container.start_into(&own, &["--exact", TEST], &input, &output)
    });
    // What it says ends with it.
    drop((input, output));
    let mut answers = Some(answers);
    let mut counted = None;
    for line in BufReader::new(says).lines().map_while(Result::ok) {
        eprintln!("inside: {line}");
        if let Some(processes) = line.strip_prefix(PROCESSES) {
            let of = |pid: &str| capabilities(pid.parse().unwrap());
            counted = Some(processes.split(' ').map(of).collect::<Vec<u32>>());
            // It goes on once its input ends.
            answers = None;
        }
    }
    drop(answers);
    let ended = started.and_then(|run| run.wait());
    let dismissed = container
        .dismiss(programs)
        .and_then(|()| container.dismiss(&shared));
    let written = std::fs::read(shared.join("moved"));
    let gone = !shared.join("inner").exists();
    std::fs::remove_dir_all(&shared).unwrap();
    let removed = Container::remove(&name);
    assert_eq!(ended.unwrap(), 0, "the run inside the container failed");
    dismissed.unwrap();
    removed.unwrap();
    // The guest process has the leave for its compartment and its connections, and the one that
    // started it has more.
    let counted = counted.expect("the run inside said its processes");
    let [kernel, guest, asks] = counted[..] else {
        panic!("three processes are said, not {counted:?}");
    };
    assert_eq!(guest, 4);
    // The connections alone.
    assert_eq!(asks, 3);
    assert!(kernel > guest, "{kernel}");
    assert_eq!(written.unwrap(), b"new", "what was written inside");
    assert!(gone, "what was removed inside");
}

/// Opens the user's software settings to write and says how that went.
fn write_to_the_users_registry() -> u32 {
    let name: Vec<u16> = "Software\0".encode_utf16().collect();
    let mut key = std::ptr::null_mut();
    // SAFETY: the name ends with a zero, and the key is written to a place of this function's.
    let opened =
        unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, name.as_ptr(), 0, KEY_SET_VALUE, &mut key) };
    if opened == 0 {
        // SAFETY: the key was opened above.
        unsafe { RegCloseKey(key) };
    }
    opened
}

/// What the run inside says before the numbers of its own process and of its guest process.
const PROCESSES: &str = "processes: ";

/// How many capabilities process `pid`, which this one may open, has.
fn capabilities(pid: u32) -> u32 {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::Security::{GetTokenInformation, TokenCapabilities, TOKEN_QUERY};
    use windows_sys::Win32::System::Threading::{
        OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION,
    };
    // Words, as the answer begins with a number and has pointers behind it.
    let mut told = [0u64; 256];
    let (mut token, mut length) = (std::ptr::null_mut(), 0);
    // SAFETY: handles that are closed once, and room of the size given.
    unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        assert!(!process.is_null(), "{}", std::io::Error::last_os_error());
        let done = OpenProcessToken(process, TOKEN_QUERY, &mut token) != 0
            && GetTokenInformation(
                token,
                TokenCapabilities,
                told.as_mut_ptr().cast(),
                size_of_val(&told) as u32,
                &mut length,
            ) != 0;
        assert!(done, "{}", std::io::Error::last_os_error());
        CloseHandle(token);
        CloseHandle(process);
    }
    told[0] as u32
}

/// What the test checks from inside the container.
fn inside() {
    let home = std::env::var_os("USERPROFILE").expect("the user's folder is named");
    let refused = std::fs::read_dir(&home).map(|_| ()).unwrap_err();
    assert_eq!(refused.kind(), ErrorKind::PermissionDenied);
    // Nor does it write there, or where its own programs are, which it only reads.
    for folder in [Path::new(&home), Path::new(HOST).parent().unwrap()] {
        let refused = std::fs::write(folder.join("dsx.test.contain"), "x").unwrap_err();
        assert_eq!(refused.kind(), ErrorKind::PermissionDenied, "{folder:?}");
    }
    // In the folder it was let write in, it makes, writes, moves and removes files.
    let shared = std::path::PathBuf::from(std::env::var_os(SHARED).unwrap());
    std::fs::write(shared.join("inner/made"), "made").unwrap();
    std::fs::write(shared.join("inner/old"), "new").unwrap();
    std::fs::rename(shared.join("inner/old"), shared.join("moved")).unwrap();
    std::fs::remove_file(shared.join("inner/made")).unwrap();
    assert!(std::fs::rename(&shared, shared.with_extension("gone")).is_err());
    std::fs::remove_dir(shared.join("inner")).unwrap();
    assert_eq!(write_to_the_users_registry(), ERROR_ACCESS_DENIED);
    assert!(
        Compartment::available(),
        "the hypervisor cannot be reached from inside the container"
    );

    // mov eax, 39; syscall
    let code = [0xB8, 0x27, 0x00, 0x00, 0x00, 0x0F, 0x05];
    let text = 2 * PAGE;
    let pool = Arc::new(Pool::create(16 * PAGE).unwrap());
    pool.commit(0, 3 * PAGE).unwrap();
    pool.write(text, &code).unwrap();
    let guest = Guest::start(Path::new(HOST), &pool, 0, 2, [0; 9], &Asked::default()).unwrap();
    // Who asks for names for it has a token of its own.
    let asked = finds_names(&guest);
    let [asks] = guest.answers().runs()[..] else {
        panic!("one program asks for names");
    };
    // The run outside looks at all three, and ends this one's input then.
    let (own, its) = (std::process::id(), guest.host_id());
    let mut said = std::io::stdout();
    writeln!(said, "\n{PROCESSES}{own} {its} {asks}").unwrap();
    said.flush().unwrap();
    std::io::stdin().read_to_end(&mut Vec::new()).unwrap();
    drop(asked);
    let channel = guest.channel.clone();
    assert!(matches!(channel.next(), Some(Request::Start { .. })));
    assert!(guest.changes.push(Change::Map {
        guest: CODE_AT,
        pages: 1,
        at: text,
        access: Access::READ_EXECUTE,
    }));
    let mut frame: Frame = [0; dsx_syscall::channel::FRAME];
    frame[FRAME_RIP] = CODE_AT;
    frame[FRAME_RFLAGS] = 0x2;
    channel.reply(Reply::SetFrame(frame));
    match channel.next() {
        Some(Request::Syscall(call)) => assert_eq!(call.number, GETPID),
        other => panic!("the code's system call was expected, not {other:?}"),
    }
}

/// Another run of the process's program asks the host's resolver, with what little its token has: Windows
/// itself answers for `localhost`, and asks a server for the other name, if this computer finds it now.
/// It runs as long as what this returns is there.
fn finds_names(guest: &Guest) -> File {
    if std::env::var_os(NAMED).is_some() {
        finds(guest, SERVERS);
    }
    finds(guest, "localhost")
}

fn finds(guest: &Guest, name: &str) -> File {
    use dsx_names::wire::{self, Name, Rcode, Rdata, TYPE_A};
    use std::os::windows::io::FromRawHandle;
    let pipe = guest.answers().names(true).unwrap();
    // SAFETY: a handle of this process's that nobody else here has.
    let mut pipe = unsafe { File::from_raw_handle(pipe.reads as _) };
    let name = Name::from_dotted(name).unwrap();
    let query = wire::encode(&wire::query(7, &name, TYPE_A));
    let length = u16::try_from(query.len()).unwrap().to_be_bytes();
    pipe.write_all(&[&length, &query[..]].concat()).unwrap();
    let mut length = [0; 2];
    pipe.read_exact(&mut length).unwrap();
    let mut answer = vec![0; u16::from_be_bytes(length).into()];
    pipe.read_exact(&mut answer).unwrap();
    let answer = wire::parse(&answer).unwrap();
    assert_eq!(answer.rcode, Rcode::NoError, "{answer:?}");
    let address = |one: &Rdata| matches!(one, Rdata::Raw(it) if it.len() == 4);
    assert!(answer.answers.iter().any(|one| address(&one.data)));
    pipe
}

/// Kernels that start and end at the same time change who may use the folder of their programs
/// at the same time, and none of them undoes what another did.
#[test]
fn fr52_containers_are_let_into_one_folder_at_the_same_time() {
    const CONTAINERS: usize = 8;
    let folder = std::env::temp_dir().join(format!("dsx-rights-{}", std::process::id()));
    std::fs::create_dir(&folder).unwrap();
    let rights = || {
        let told = std::process::Command::new("icacls").arg(&folder).output();
        told.unwrap().stdout.iter().filter(|&&b| b == b'\n').count()
    };
    let before = rights();
    // One entry, for the folder and what is below it: file rights on an inheritable entry are
    // kept as given, where generic rights were split into two.
    const EACH: usize = 1;
    let names: Vec<String> = (0..CONTAINERS)
        .map(|number| format!("dsx.test.rights{number}"))
        .collect();
    let containers: Vec<Container> = names
        .iter()
        .map(|name| Container::open(name).unwrap())
        .collect();
    let mut seen = Vec::new();
    for _ in 0..20 {
        for let_in in [true, false] {
            std::thread::scope(|threads| {
                for container in &containers {
                    threads.spawn(|| match let_in {
                        true => container.admit(&folder).unwrap(),
                        false => container.dismiss(&folder).unwrap(),
                    });
                }
            });
            seen.push((rights() - before) / EACH);
        }
    }
    for name in &names {
        Container::remove(name).unwrap();
    }
    std::fs::remove_dir(&folder).unwrap();
    assert_eq!(seen, [CONTAINERS, 0].repeat(20));
}

/// When the folder's access list was last written, as the host keeps it.
fn changed(folder: &Path) -> i64 {
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        FileBasicInfo, GetFileInformationByHandleEx, FILE_BASIC_INFO, FILE_FLAG_BACKUP_SEMANTICS,
    };
    let opened = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(folder)
        .unwrap();
    // SAFETY: plain data, which the call fills.
    let mut info: FILE_BASIC_INFO = unsafe { std::mem::zeroed() };
    // SAFETY: an open handle, and room of the size given.
    let read = unsafe {
        GetFileInformationByHandleEx(
            opened.as_raw_handle(),
            FileBasicInfo,
            (&mut info as *mut FILE_BASIC_INFO).cast(),
            std::mem::size_of::<FILE_BASIC_INFO>() as u32,
        )
    };
    assert_ne!(read, 0, "{}", std::io::Error::last_os_error());
    info.ChangeTime
}

/// A user's shared folder is let in each time Android starts. Writing its access list again
/// passes it down to every file below, so a folder that already lets the container in is not
/// written again.
#[test]
fn fr29_a_folder_that_lets_the_container_in_already_is_not_written_again() {
    let folder = std::env::temp_dir().join(format!("dsx-again-{}", std::process::id()));
    std::fs::create_dir(&folder).unwrap();
    let name = "dsx.test.again";
    let container = Container::open(name).unwrap();
    // A tick of the host's clock apart, so a write shows in the folder's times.
    let tick = || std::thread::sleep(std::time::Duration::from_millis(50));
    container.admit_writing(&folder).unwrap();
    tick();
    let admitted = changed(&folder);
    container.admit_writing(&folder).unwrap();
    tick();
    let again = changed(&folder);
    container.dismiss(&folder).unwrap();
    let dismissed = changed(&folder);
    Container::remove(name).unwrap();
    std::fs::remove_dir(&folder).unwrap();
    assert_eq!(again, admitted, "the same access list was written again");
    // The folder's times do show a write of its list.
    assert_ne!(dismissed, again);
}

/// Whether the access list of `folder` itself names `sid`.
fn names(folder: &Path, sid: &str) -> bool {
    let said = std::process::Command::new("icacls")
        .arg(folder)
        .output()
        .unwrap();
    assert!(said.status.success(), "{said:?}");
    String::from_utf8_lossy(&said.stdout).contains(sid)
}

#[test]
fn x_fr2_a_container_is_let_into_the_folder_a_link_leads_to_and_out_of_it() {
    let name = format!("dsx.test.contain.link.{}", std::process::id());
    let container = Container::open(&name).unwrap();
    let sid = Container::kernel_of(&Container::identity(&name).unwrap()).unwrap();
    let place = std::env::temp_dir().join(&name);
    let (folder, link) = (place.join("folder"), place.join("link"));
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join("file"), "a file").unwrap();
    let linked = std::process::Command::new("cmd")
        .args(["/c", "mklink", "/J"])
        .args([&link, &folder])
        .output()
        .unwrap();
    assert!(linked.status.success(), "{linked:?}");
    let named = || [&folder, &folder.join("file")].map(|path| names(path, &sid));
    assert_eq!(named(), [false; 2]);
    container.admit_writing(&link).unwrap();
    assert_eq!(named(), [true; 2]);
    container.dismiss(&link).unwrap();
    assert_eq!(named(), [false; 2]);
    // Let in by its own name, the folder is closed by the link's too.
    container.admit_writing(&folder).unwrap();
    assert_eq!(named(), [true; 2]);
    container.dismiss(&link).unwrap();
    assert_eq!(named(), [false; 2]);
    std::fs::remove_dir(&link).unwrap();
    std::fs::remove_dir_all(&place).unwrap();
    Container::remove(&name).unwrap();
}
