//! Ending every signed-in user's DSL before its files are replaced or removed.
//!
//! Each user's service is asked with DSL's own command, as that user, so every distribution shuts
//! down as `dsl stop --all` shuts it down, with its data on its disk. What takes longer than a shutdown
//! may is ended only when the user of the setup says so, or when nobody is there to ask.

use std::ffi::c_void;
use std::os::windows::ffi::OsStrExt;
use std::path::Path;
use std::ptr::{null, null_mut};
use std::time::{Duration, Instant};

use dsx_base::background_process::command_line;
use dsx_base::user::OwnedHandle;
use dsx_setup::running::{running_from, Program, GONE};
use windows_sys::Win32::Foundation::{LocalFree, HANDLE};
use windows_sys::Win32::Security::{
    DuplicateTokenEx, SecurityImpersonation, TokenPrimary, TOKEN_ALL_ACCESS, TOKEN_DUPLICATE,
    TOKEN_QUERY,
};
use windows_sys::Win32::System::Environment::{CreateEnvironmentBlock, DestroyEnvironmentBlock};
use windows_sys::Win32::System::Threading::{
    CreateProcessAsUserW, OpenProcessToken, CREATE_NO_WINDOW, CREATE_UNICODE_ENVIRONMENT,
    PROCESS_INFORMATION, STARTUPINFOW,
};
use windows_sys::Win32::UI::Shell::CommandLineToArgvW;

pub use dsx_setup::installer::Over;
pub use dsx_setup::running::is_from;

/// How long a shutdown may take: what DSL's service has on a host whose service manager asks for
/// a limit. A distribution ends its own slow services after 90 seconds.
pub const SHUTDOWN: Duration = Duration::from_secs(100);

/// The programs that end only once the distributions have.
const GUEST: [&str; 2] = ["dsl-hostd.exe", "dsl-kernel.exe"];

/// What the setup screens know the question by; they ask it in the user's language.
pub const QUESTION: &str =
    "DSL is still shutting its distributions down. End them now? What a program in them has not \
     saved is lost. No waits longer, and Cancel leaves DSL as it is.";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Answer {
    End,
    Wait,
    Cancel,
}

/// Who may be asked, and told what was done.
pub trait Asks {
    fn ask(&self, question: &str) -> Answer;
    fn log(&self, line: &str);
}

/// Ends every program that runs from `folder`, the distributions first and properly.
pub fn stop(folder: &Path, asks: &dyn Asks) -> Result<(), Over> {
    stop_within(folder, asks, SHUTDOWN)
}

/// As [`stop`], with another limit for the shutdown.
pub fn stop_within(folder: &Path, asks: &dyn Asks, limit: Duration) -> Result<(), Over> {
    // The programs of the guest that were asked to end.
    let mut asked: Vec<u32> = Vec::new();
    loop {
        let running = running_from(folder)?;
        let (guests, others): (Vec<_>, Vec<_>) =
            running.into_iter().partition(|program| program.is(&GUEST));
        if guests.is_empty() {
            for program in &others {
                // A shell or a window of a guest that is gone ends by itself; one without a guest
                // has nobody to end it.
                if !program.ended_within(GONE) && !program.end() {
                    asks.log(&format!("{} could not be ended", program.image.display()));
                }
            }
            // One that was about to start the service is gone too, and the next cannot.
            if others.is_empty() || running_from(folder)?.is_empty() {
                return Ok(());
            }
            if others
                .iter()
                .any(|program| !program.ended_within(Duration::ZERO))
            {
                // Windows Installer says what still holds a file, and recommends a restart.
                return Ok(());
            }
            continue;
        }
        for service in guests.iter().filter(|program| program.is(&GUEST[..1])) {
            if asked.contains(&service.id) {
                continue;
            }
            asked.push(service.id);
            if let Err(why) = ask_to_stop(service, folder) {
                asks.log(&format!("asking a user's DSL to stop: {why}"));
            }
        }
        let until = Instant::now() + limit;
        let late: Vec<_> = guests
            .iter()
            .filter(|program| {
                !program.ended_within(until.saturating_duration_since(Instant::now()))
            })
            .collect();
        if late.is_empty() {
            continue;
        }
        match asks.ask(QUESTION) {
            Answer::Wait => {}
            Answer::Cancel => return Err(Over::Cancelled),
            Answer::End => {
                for program in late {
                    asks.log(&format!(
                        "{} (process {}) did not end within {} s and is ended",
                        program.image.display(),
                        program.id,
                        limit.as_secs()
                    ));
                    if !program.end() {
                        return Err(Over::Failed(format!(
                            "{} cannot be ended",
                            program.image.display()
                        )));
                    }
                }
            }
        }
    }
}

/// Runs `dsl stop --all` for `service`, as its user and in its session. The command that is
/// installed beside it speaks its language, whatever version it is of.
fn ask_to_stop(service: &Program, folder: &Path) -> Result<(), String> {
    let line = command_line_of(service.process.0)?;
    let arguments = stop_all(&arguments_of(&line));
    let command = folder.join("dsl.exe");
    let failed = |what: &str| format!("{what}: {}", std::io::Error::last_os_error());
    let (mut own, mut user) = (null_mut(), null_mut());
    // SAFETY: an open process, and out pointers whose handles are owned below.
    unsafe {
        if OpenProcessToken(service.process.0, TOKEN_QUERY | TOKEN_DUPLICATE, &mut own) == 0 {
            return Err(failed("its user"));
        }
        let own = OwnedHandle(own);
        if DuplicateTokenEx(
            own.0,
            TOKEN_ALL_ACCESS,
            null(),
            SecurityImpersonation,
            TokenPrimary,
            &mut user,
        ) == 0
        {
            return Err(failed("its user's rights"));
        }
    }
    let user = OwnedHandle(user);
    let mut variables: *mut c_void = null_mut();
    let mut line = wide(&command_line(&command.to_string_lossy(), &arguments));
    let program = wide_path(&command);
    let start = STARTUPINFOW {
        cb: size_of::<STARTUPINFOW>() as u32,
        ..Default::default()
    };
    let mut made = PROCESS_INFORMATION::default();
    // SAFETY: an open token, NUL-terminated text of which the line may be written to, and the
    // user's own variables, which are freed once.
    let started = unsafe {
        if CreateEnvironmentBlock(&mut variables, user.0, 0) == 0 {
            return Err(failed("its user's variables"));
        }
        let started = CreateProcessAsUserW(
            user.0,
            program.as_ptr(),
            line.as_mut_ptr(),
            null(),
            null(),
            0,
            CREATE_NO_WINDOW | CREATE_UNICODE_ENVIRONMENT,
            variables,
            null(),
            &start,
            &mut made,
        );
        let why = failed(&command.to_string_lossy());
        DestroyEnvironmentBlock(variables);
        if started == 0 {
            return Err(why);
        }
        (OwnedHandle(made.hProcess), OwnedHandle(made.hThread))
    };
    // It ends once the service has: the service itself is what is waited for.
    drop(started);
    Ok(())
}
/// The arguments of the `dsl` that shuts down all of the service with these ones. A service that is
/// told which distribution to start with is of a DSL whose `dsl stop` ends one; before that it
/// ended all of them, and knew no `--all`.
pub fn stop_all(service: &[String]) -> Vec<String> {
    let state = state_named(service).map(|state| ["--state".to_owned(), state]);
    let mut arguments: Vec<String> = state.into_iter().flatten().collect();
    arguments.push("stop".to_owned());
    if service.iter().any(|word| word == "--start") {
        arguments.push("--all".to_owned());
    }
    arguments
}

/// The folder a service's command line names for its state.
pub fn state_named(arguments: &[String]) -> Option<String> {
    let at = arguments.iter().position(|word| word == "--state")?;
    arguments.get(at + 1).cloned()
}

// Windows documents the call and what it answers here, and the crate of its other calls has it
// only among a driver's.
#[link(name = "ntdll", kind = "raw-dylib")]
extern "system" {
    fn NtQueryInformationProcess(
        process: HANDLE,
        what: i32,
        answer: *mut c_void,
        room: u32,
        length: *mut u32,
    ) -> i32;
}

/// A text of the kernel's, which its characters follow.
#[repr(C)]
struct UnicodeString {
    bytes: u16,
    room: u16,
    text: *const u16,
}

/// The command line `process` was started with.
fn command_line_of(process: HANDLE) -> Result<String, String> {
    const COMMAND_LINE: i32 = 60;
    // Room for the longest line a process can have, aligned for the structure.
    let mut answer = vec![0u64; (size_of::<UnicodeString>() + (32 << 11)).div_ceil(8)];
    let mut length = 0;
    // SAFETY: a live process, and room of the size given.
    let status = unsafe {
        NtQueryInformationProcess(
            process,
            COMMAND_LINE,
            answer.as_mut_ptr().cast(),
            size_of_val(answer.as_slice()) as u32,
            &mut length,
        )
    };
    if status < 0 {
        return Err(format!("its command line is not told (0x{status:08x})"));
    }
    // SAFETY: the answer begins with the structure, whose text is in the same room.
    let text = unsafe {
        let told = &*answer.as_ptr().cast::<UnicodeString>();
        if told.text.is_null() {
            return Ok(String::new());
        }
        std::slice::from_raw_parts(told.text, usize::from(told.bytes) / 2)
    };
    Ok(String::from_utf16_lossy(text))
}

/// `line` split as Windows splits it for a program.
pub fn arguments_of(line: &str) -> Vec<String> {
    let mut count = 0;
    // SAFETY: NUL-terminated text; the list is freed below.
    let list = unsafe { CommandLineToArgvW(wide(line).as_ptr(), &mut count) };
    if list.is_null() {
        return Vec::new();
    }
    // SAFETY: `count` NUL-terminated texts, all in the one block that is freed once.
    unsafe {
        let words = std::slice::from_raw_parts(list, count as usize)
            .iter()
            .map(|&word| {
                let length = (0..).take_while(|&at| *word.add(at) != 0).count();
                String::from_utf16_lossy(std::slice::from_raw_parts(word, length))
            })
            .collect();
        LocalFree(list.cast());
        words
    }
}

fn wide(text: &str) -> Vec<u16> {
    crate::registry::wide(text)
}

fn wide_path(path: &Path) -> Vec<u16> {
    path.as_os_str().encode_wide().chain([0]).collect()
}
