//! Somebody outside ends a guest process whose thread is in the middle of the kernel's work: the kernel's
//! process hears of it first and goes on with that work, with all that is there in a subsystem: its container,
//! the program that Windows starts, and what setup sets.
//!
//! What setup sets is for the whole computer, so this runs only on a runner of CI, as an administrator, and
//! takes it back.
#![cfg(all(windows, target_arch = "x86_64"))]

mod spins;
mod stands;

use dsx_kernel::spaces::{Left, Spaces};
use dsx_process::contain::{Contained, Container};
use dsx_process::told_ends::{follow, keep, Ends, Kept};
use dsx_setup::endings;
use dsx_syscall::Compartment;
use spins::Spins;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::Path;
use std::process::Command;
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
};
use windows_sys::Win32::System::Threading::{
    OpenProcess, TerminateProcess, WaitForSingleObject, INFINITE, PROCESS_SYNCHRONIZE,
    PROCESS_TERMINATE,
};

const TEST: &str = "x_fr35_an_end_from_outside_is_heard_of_before_it_comes";
const HOST: &str = env!("CARGO_BIN_EXE_dsx-process-host");
const NOTICE: &str = env!("CARGO_BIN_EXE_dsx-process-notice");
/// Set for the run of this test that is in the container: who tells it of ends.
const INSIDE: &str = "DSX_TEST_TOLD_OF_ENDS_BY";
const ROUNDS: usize = 20;
/// Longer than any step takes on a slow runner: the test says where all stand then, and fails.
const STUCK: Duration = Duration::from_secs(60);

#[test]
fn x_fr35_an_end_from_outside_is_heard_of_before_it_comes() {
    if let Ok(by) = std::env::var(INSIDE) {
        return inside(&by);
    }
    if std::env::var_os("GITHUB_ACTIONS").is_none() {
        eprintln!("skipped: this changes the computer's settings, which only a runner's may be");
        return;
    }
    if !Compartment::available() {
        eprintln!("skipped: this computer's hypervisor is off");
        return;
    }
    let file = Path::new(HOST).file_name().unwrap().to_str().unwrap();
    let notice = Path::new(NOTICE);
    let name = format!("dsx.test.ends.{}", std::process::id());
    let program = std::env::current_exe().unwrap();
    // The test's program, and the host process's.
    let folders = [program.parent().unwrap(), Path::new(HOST).parent().unwrap()];
    let container = Container::open(&name).unwrap();
    // With another name, as a subsystem has more than one.
    let kept = keep(Path::new(HOST), &["another (DSX).exe"], notice, true);
    let other = endings::unheard("another (DSX).exe", notice);
    let again = keep(Path::new(HOST), &[], notice, true);
    let gone = endings::unheard("another (DSX).exe", notice);
    let unheard = endings::unheard(file, notice);
    std::env::set_var(INSIDE, Ends::for_kernel());
    let run = || {
        for folder in folders {
            container.admit(folder)?;
        }
        container.guests_run(Path::new(HOST))?;
        let _ends = Ends::start(&container)?;
        let kernel = container.start(&program, &["--exact", TEST, "--nocapture"])?;
        // Each with its handle: Windows gives the number to no other process while one is open.
        let mut ended: Vec<(u32, OwnedHandle)> = Vec::new();
        for round in 0..ROUNDS {
            let Some(process) = next(file, &ended) else {
                stands(&kernel, &format!("round {round}: no process began"));
                break;
            };
            let handle = opened(process);
            // It says nothing to anybody outside: its code goes round by then.
            std::thread::sleep(Duration::from_secs(1));
            let step = format!("round {round}: the end of {process}");
            let took = in_time(&kernel, &step, || ends(&handle, process, round));
            ended.push((process, handle));
            let Some(took) = took else {
                break;
            };
            println!("round {round}: {process} was gone after {took:?}");
        }
        let code = in_time(&kernel, "the kernel's end", || kernel.wait()).transpose()?;
        Ok((code, ended.len()))
    };
    let ran: std::io::Result<_> = run();
    // Taken back however it went.
    let cleared = keep(Path::new(HOST), &[], notice, false);
    let after = endings::unheard(file, notice);
    for folder in folders {
        let _ = container.dismiss(folder);
    }
    let _ = Container::remove(&name);
    assert_eq!(unheard, None);
    assert_eq!((kept, other), (Ok(Kept::Told), None));
    assert_eq!(again, Ok(Kept::Told));
    assert!(gone.is_some(), "a name that is no more is still there");
    // The code says which end was not heard of first (`dsx_process::exit_code::CUT`).
    assert_eq!(ran.unwrap(), (Some(0), ROUNDS));
    assert_eq!(cleared, Ok(Kept::NotTrusted));
    assert!(after.is_some(), "what was set is still there");
}

/// Does `step`, which waits for the guest or its kernel. When it takes [`STUCK`] this says where all stand and
/// ends the kernel's process and the guest's, with which the step is over: `None` then.
fn in_time<T: Send>(kernel: &Contained, step: &str, does: impl FnOnce() -> T + Send) -> Option<T> {
    std::thread::scope(|scope| {
        let (tell, told) = mpsc::channel();
        scope.spawn(move || tell.send(does()));
        let done = told.recv_timeout(STUCK).ok();
        if done.is_none() {
            stands(kernel, step);
        }
        done
    })
}

/// Says what every process of this test is at, and ends the kernel's and the guest's.
fn stands(kernel: &Contained, step: &str) {
    eprintln!(
        "stands: {step} does not come; the kernel's process is {}",
        kernel.id()
    );
    let own = std::env::current_exe().unwrap();
    let name = |path| Path::file_name(path).and_then(|it| it.to_str()).unwrap();
    stands::say(&[
        name(&own),
        name(Path::new(HOST)),
        name(Path::new(NOTICE)),
        "taskkill.exe",
        "WerFault.exe",
    ]);
    if let Err(error) = kernel.end() {
        eprintln!("stands: the kernel's process cannot be ended: {error}");
    }
}

/// A process that this test's kernel started.
fn opened(process: u32) -> OwnedHandle {
    // SAFETY: a plain call, whose handle is owned.
    unsafe {
        let handle = OpenProcess(PROCESS_TERMINATE | PROCESS_SYNCHRONIZE, 0, process);
        assert!(!handle.is_null());
        OwnedHandle::from_raw_handle(handle as _)
    }
}

/// Ends `process` as another program of the user's does, or an administrator with Windows' own, and returns
/// how long that took until it was gone.
fn ends(handle: &OwnedHandle, process: u32, round: usize) -> Duration {
    let began = Instant::now();
    if round % 2 == 0 {
        // SAFETY: the handle is open. It has ended by itself when this comes to end it.
        unsafe { TerminateProcess(handle.as_raw_handle() as _, 1) };
    } else {
        let number = process.to_string();
        let _ = Command::new("taskkill")
            .args(["/f", "/pid", &number])
            .output();
    }
    // SAFETY: as above.
    unsafe { WaitForSingleObject(handle.as_raw_handle() as _, INFINITE) };
    began.elapsed()
}

/// The number of a process of the file name `file` that is none of `before`, once there is one.
fn next(file: &str, before: &[(u32, OwnedHandle)]) -> Option<u32> {
    let began = Instant::now();
    while began.elapsed() < STUCK {
        // SAFETY: the snapshot is owned, and the entry is as long as it says.
        unsafe {
            let all = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
            let all = OwnedHandle::from_raw_handle(all as _);
            let mut one: PROCESSENTRY32W = std::mem::zeroed();
            one.dwSize = size_of::<PROCESSENTRY32W>() as u32;
            let mut more = Process32FirstW(all.as_raw_handle() as _, &mut one);
            while more != 0 {
                let end = one.szExeFile.iter().position(|&it| it == 0).unwrap_or(0);
                let name = String::from_utf16_lossy(&one.szExeFile[..end]);
                let known = before.iter().any(|(it, _)| *it == one.th32ProcessID);
                if name.eq_ignore_ascii_case(file) && !known {
                    return Some(one.th32ProcessID);
                }
                more = Process32NextW(all.as_raw_handle() as _, &mut one);
            }
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    None
}

/// The kernel's place, in the container.
fn inside(by: &str) {
    // Each round has a guest of its own, and who tells of ends is one.
    let now: Arc<Mutex<Option<&'static Spins>>> = Arc::default();
    let asked = now.clone();
    follow(by, move |process| {
        let spins = *asked.lock().unwrap();
        let known = spins.is_some_and(|it| it.guests.leave_process(process));
        eprintln!("process {process} is to end, and the kernel has it: {known}");
        known
    })
    .unwrap();
    for round in 0..ROUNDS {
        let spins: &'static Spins =
            Box::leak(Box::new(Spins::start(false).expect("it ran outside")));
        *now.lock().unwrap() = Some(spins);
        let left = spins.runs(|process| eprintln!("round {round}: the code of {process} runs"));
        eprintln!("round {round}: the thread left for {left:?}");
        assert_eq!(left, Left::Inside, "round {round}");
        spins.guests.close(spins.space, false);
    }
}
