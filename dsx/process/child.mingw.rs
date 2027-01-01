//! A host process that the kernel's process starts for a guest process on Windows.
//!
//! The standard library's `Command` holds one lock around each start: the handles it makes for a
//! new process can be inherited by any that starts meanwhile, so it lets none. Guest processes
//! that begin at once would wait for each other there. Here a start names the handles its process
//! inherits, and Windows hands on no other, however many can be inherited and whoever starts
//! something at the same time. Windows then need not go through all of this process's handles
//! either, and a kernel's process has many.

use std::ffi::OsStr;
use std::fs::File;
use std::io::{Error, ErrorKind, Result};
use std::marker::PhantomData;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::{
    AsHandle, AsRawHandle, BorrowedHandle, FromRawHandle, OwnedHandle, RawHandle,
};
use std::os::windows::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::ExitStatus;
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicBool, Ordering};

use crate::above::host::{Above, Handed};
use crate::contain::host::guests::{let_ask, token_for, Whose};
use crate::limits;
use crate::tie::host::Tie;
use windows_sys::Win32::Foundation::{ERROR_ACCESS_DENIED, HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT};
use windows_sys::Win32::System::Console::{GetStdHandle, STD_ERROR_HANDLE, STD_OUTPUT_HANDLE};
use windows_sys::Win32::System::Pipes::CreatePipe;
use windows_sys::Win32::System::Threading::{
    CreateProcessAsUserW, CreateProcessW, DeleteProcThreadAttributeList, GetExitCodeProcess,
    InitializeProcThreadAttributeList, ResumeThread, UpdateProcThreadAttribute,
    WaitForSingleObject, CREATE_UNICODE_ENVIRONMENT, DETACHED_PROCESS,
    EXTENDED_STARTUPINFO_PRESENT, INFINITE, LPPROC_THREAD_ATTRIBUTE_LIST, PROCESS_INFORMATION,
    PROC_THREAD_ATTRIBUTE_HANDLE_LIST, PROC_THREAD_ATTRIBUTE_JOB_LIST,
    PROC_THREAD_ATTRIBUTE_PARENT_PROCESS, STARTF_USESTDHANDLES, STARTUPINFOEXW,
    THREAD_SUSPEND_RESUME,
};

#[link(name = "ntdll")]
extern "system" {
    /// The thread of `process` after `thread`, or the first one after none, with these rights.
    fn NtGetNextThread(
        process: HANDLE,
        thread: HANDLE,
        rights: u32,
        attributes: u32,
        flags: u32,
        next: *mut HANDLE,
    ) -> i32;
}

/// A process this one started, as [`std::process::Child`] is one.
pub struct Child {
    process: OwnedHandle,
    id: u32,
}

impl Child {
    /// The process of `process`, a handle with every right, that the host knows by `id`.
    pub(crate) fn made(process: dsx_base::user::OwnedHandle, id: u32) -> Self {
        let process = std::mem::ManuallyDrop::new(process);
        // SAFETY: the handle is this value's now, and the other never closes it.
        let process = unsafe { OwnedHandle::from_raw_handle(process.0.cast()) };
        Self { process, id }
    }

    /// Starts `program` with `arguments`, for a window of its own, without the busy pointer. It
    /// inherits no handle and has no console.
    pub fn in_background(program: &Path, arguments: &[&str]) -> Result<Self> {
        let (program, mut line) = command(program, arguments);
        let start = dsx_base::background_process::startup_info();
        let mut made = PROCESS_INFORMATION::default();
        // SAFETY: both texts end with a zero, and the line may be written to.
        let started = unsafe {
            CreateProcessW(
                program.as_ptr(),
                line.as_mut_ptr(),
                null(),
                null(),
                0,
                DETACHED_PROCESS,
                null(),
                null(),
                &start,
                &mut made,
            )
        };
        if started == 0 {
            return Err(Error::last_os_error());
        }
        // SAFETY: the call made both handles for this function.
        Ok(unsafe { Self::taken(&made) })
    }

    /// The process that a start wrote in `made`.
    ///
    /// # Safety
    ///
    /// Both handles in `made` are open and nobody else's.
    pub(crate) unsafe fn taken(made: &PROCESS_INFORMATION) -> Self {
        // SAFETY: the caller's word. Nothing asks for the thread's.
        let process = unsafe {
            drop(OwnedHandle::from_raw_handle(made.hThread.cast()));
            OwnedHandle::from_raw_handle(made.hProcess.cast())
        };
        let id = made.dwProcessId;
        Self { process, id }
    }

    /// The host's number of the process.
    pub fn id(&self) -> u32 {
        self.id
    }

    /// Ends the process. One that has ended already is no error. Nobody is told before it ends: one that
    /// may be at the kernel's work is asked to leave ([`crate::guests::Process::leave`]).
    pub fn kill(&mut self) -> Result<()> {
        // SAFETY: the handle is this value's own, with every right.
        let Err(error) = (unsafe { crate::ended::host::end_other(self.raw(), 1) }) else {
            return Ok(());
        };
        // What Windows says of a process that has ended.
        if error.raw_os_error() == Some(ERROR_ACCESS_DENIED as i32) && self.try_wait().is_ok() {
            return Ok(());
        }
        Err(error)
    }

    /// Has all threads of the process run that somebody suspended, however often: any program of the
    /// user's may do that, and one that does not run cannot do what it is asked.
    pub(crate) fn runs_on(&self) {
        let mut last: Option<OwnedHandle> = None;
        loop {
            let from = last.as_ref().map_or(null_mut(), |it| it.as_raw_handle());
            let mut next = null_mut();
            // SAFETY: both handles are open, and the call writes one handle, which is this function's.
            let status = unsafe {
                NtGetNextThread(
                    self.raw(),
                    from as HANDLE,
                    THREAD_SUSPEND_RESUME,
                    0,
                    0,
                    &mut next,
                )
            };
            if status < 0 {
                return;
            }
            // SAFETY: the call made the handle.
            let thread = unsafe { OwnedHandle::from_raw_handle(next as RawHandle) };
            // It says how often the thread was suspended before, and all bits of one that has ended.
            // SAFETY: the handle is open.
            while (2..u32::MAX).contains(&unsafe { ResumeThread(thread.as_raw_handle() as HANDLE) })
            {
            }
            last = Some(thread);
        }
    }

    /// Waits for the process to end and returns how it ended.
    pub fn wait(&mut self) -> Result<ExitStatus> {
        self.waited(INFINITE)?
            .ok_or_else(|| ErrorKind::TimedOut.into())
    }

    /// How the process ended, if it has.
    pub fn try_wait(&mut self) -> Result<Option<ExitStatus>> {
        self.waited(0)
    }

    fn waited(&self, milliseconds: u32) -> Result<Option<ExitStatus>> {
        // SAFETY: the handle is this value's own.
        match unsafe { WaitForSingleObject(self.raw(), milliseconds) } {
            WAIT_OBJECT_0 => {}
            WAIT_TIMEOUT => return Ok(None),
            _ => return Err(Error::last_os_error()),
        }
        let mut status = 0;
        // SAFETY: as above, and the status is this frame's.
        if unsafe { GetExitCodeProcess(self.raw(), &mut status) } == 0 {
            return Err(Error::last_os_error());
        }
        Ok(Some(ExitStatus::from_raw(status)))
    }

    fn raw(&self) -> HANDLE {
        self.process.as_raw_handle().cast()
    }
}

/// One the standard library started. Its input and outputs, unless they were taken, are closed.
impl From<std::process::Child> for Child {
    fn from(child: std::process::Child) -> Self {
        Self {
            id: child.id(),
            process: child.into(),
        }
    }
}

impl AsHandle for Child {
    fn as_handle(&self) -> BorrowedHandle<'_> {
        self.process.as_handle()
    }
}

impl AsRawHandle for Child {
    fn as_raw_handle(&self) -> RawHandle {
        self.process.as_raw_handle()
    }
}

/// Starts `program`, and returns the process and the end of a pipe that is its input. Its output
/// and its errors go where this process's go, and it has this process's folder and variables, and
/// the one that `also` names with its value. It is tied with `tie` from its very start, and a child
/// of `above` rather than this process's where there is one.
///
/// In a container it has the token this process was given for guest processes, which has less than
/// this one's, and does not start without.
///
/// It has no console. With one, each guest process connects to the console host of the kernel's
/// process in its start, before any of its own code runs, and that one host serves the
/// connections of every guest process in turn. The handles it inherits need no console.
pub(crate) fn start(
    program: &Path,
    also: Option<(&str, &str)>,
    above: Option<&Above>,
    tie: &Tie,
) -> Result<(Child, File)> {
    start_as(program, &[], also, above, tie, Whose::Guests)
}

/// As [`start`], with `arguments`, each a word that needs no quotes, and with the token for `whose`.
pub(crate) fn start_as(
    program: &Path,
    arguments: &[&str],
    also: Option<(&str, &str)>,
    above: Option<&Above>,
    tie: &Tie,
    whose: Whose,
) -> Result<(Child, File)> {
    let token = token_for(whose)?;
    let (mut child, input) = start_with(program, arguments, also, above, tie, token)?;
    if token.is_some() {
        // Windows' own libraries in it ask that.
        if let Err(why) = let_ask(child.raw()) {
            let why = Error::new(
                why.kind(),
                format!("it may not ask what its own token has: {why}"),
            );
            // Windows' DNS client finds nothing then, and a guest process needs it for nothing it
            // cannot go without.
            if whose == Whose::Answers {
                let _ = child.kill();
                return Err(why);
            }
            static SAID: AtomicBool = AtomicBool::new(false);
            if !SAID.swap(true, Ordering::Relaxed) {
                eprintln!("a guest process is not as it should be: {why}");
            }
        }
    }
    Ok((child, input))
}

/// As [`start_as`], with `token`, or with this process's own where there is none.
fn start_with(
    program: &Path,
    arguments: &[&str],
    also: Option<(&str, &str)>,
    above: Option<&Above>,
    tie: &Tie,
    token: Option<HANDLE>,
) -> Result<(Child, File)> {
    let variables = also.map(|also| with_variables(&[also]));
    let path = found(program)?;
    let mut line = vec![u16::from(b'"')];
    line.extend(program.as_os_str().encode_wide());
    line.push(u16::from(b'"'));
    for argument in arguments {
        line.push(u16::from(b' '));
        line.extend(argument.encode_utf16());
    }
    line.push(0);
    let (theirs, input) = pipe()?;
    // SAFETY: the calls only answer which handles those are.
    let (output, errors) = unsafe {
        (
            GetStdHandle(STD_OUTPUT_HANDLE),
            GetStdHandle(STD_ERROR_HANDLE),
        )
    };
    let streams = [
        Handed::of(theirs.as_raw_handle().cast(), above)?,
        Handed::of(output, above)?,
        Handed::of(errors, above)?,
    ];
    let given: [HANDLE; 3] =
        (streams.each_ref()).map(|stream| stream.as_ref().map_or(null_mut(), Handed::at));
    // Only handles that exist may be in the list.
    let handed: Vec<HANDLE> = (given.iter().copied())
        .filter(|handle| !handle.is_null())
        .collect();
    let (tie, parent) = ([tie.handle()], above.map(|above| [above.handle()]));
    let mut about = vec![(PROC_THREAD_ATTRIBUTE_JOB_LIST, &tie[..])];
    about.extend((!handed.is_empty()).then_some((PROC_THREAD_ATTRIBUTE_HANDLE_LIST, &handed[..])));
    about.extend((parent.as_ref()).map(|it| (PROC_THREAD_ATTRIBUTE_PARENT_PROCESS, &it[..])));
    let list = Attributes::of_guest(&about)?;
    let mut start = STARTUPINFOEXW::default();
    start.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
    start.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
    [
        start.StartupInfo.hStdInput,
        start.StartupInfo.hStdOutput,
        start.StartupInfo.hStdError,
    ] = given;
    start.lpAttributeList = list.at();
    let variables = (variables.as_ref()).map_or(null(), |variables| variables.as_ptr().cast());
    let mut made = PROCESS_INFORMATION::default();
    let flags = DETACHED_PROCESS | CREATE_UNICODE_ENVIRONMENT | EXTENDED_STARTUPINFO_PRESENT;
    let (path, line, start) = (path.as_ptr(), line.as_mut_ptr(), &start.StartupInfo);
    // SAFETY: the path and the line end with a zero, and the line may be written to. The
    // variables are UTF-16, as the flag says, and end with an empty one. The start
    // information is the extended one the flag announces, and what it names outlives the
    // call. The token is one this process was given and never closes.
    let started = unsafe {
        match token {
            None => CreateProcessW(
                path,
                line,
                null(),
                null(),
                1,
                flags,
                variables,
                null(),
                start,
                &mut made,
            ),
            Some(token) => CreateProcessAsUserW(
                token,
                path,
                line,
                null(),
                null(),
                1,
                flags,
                variables,
                null(),
                start,
                &mut made,
            ),
        }
    };
    if started == 0 {
        let why = Error::last_os_error();
        // The token is no matter of a program that is not there, which is said as it is.
        return Err(match token {
            Some(_) if why.kind() != ErrorKind::NotFound => Error::new(
                why.kind(),
                format!("Windows does not start it with the token made for it: {why}"),
            ),
            _ => why,
        });
    }
    // SAFETY: the call made both handles for this function.
    Ok((unsafe { Child::taken(&made) }, input))
}

/// `program`, and the line that runs it with `arguments`, each with a zero at the end.
pub(crate) fn command(program: &Path, arguments: &[&str]) -> (Vec<u16>, Vec<u16>) {
    let wide = |text: &OsStr| text.encode_wide().chain([0]).collect();
    let words: Vec<String> = arguments.iter().map(|word| word.to_string()).collect();
    let line = dsx_base::background_process::command_line(&program.to_string_lossy(), &words);
    (wide(program.as_os_str()), wide(line.as_ref()))
}

/// This process's variables, with each name in `given` as its value, as Windows takes them for a new process: each
/// ends with a zero, in the order of their names in capitals, and an empty one is the last.
pub(crate) fn with_variables(given: &[(&str, &str)]) -> Vec<u16> {
    let capitals = |name: &OsStr| name.to_string_lossy().to_uppercase();
    let ours = |had: &OsStr| given.iter().any(|(name, _)| had.eq_ignore_ascii_case(name));
    let mut all: Vec<_> = (std::env::vars_os())
        .filter(|(had, _)| !ours(had))
        .chain(
            given
                .iter()
                .map(|&(name, value)| (name.into(), value.into())),
        )
        .collect();
    all.sort_by_cached_key(|(name, _)| capitals(name));
    let mut block = Vec::new();
    for (name, value) in &all {
        block.extend(name.encode_wide());
        block.push(u16::from(b'='));
        block.extend(value.encode_wide());
        block.push(0);
    }
    block.push(0);
    block
}

/// The file of `program`, as Windows takes it, with a zero at the end. The suffix of a program may
/// be left out. A name with no folder is that of a program beside this one, and never one in the
/// folder this process happens to be in.
fn found(program: &Path) -> Result<Vec<u16>> {
    let invalid = |why| Error::new(ErrorKind::InvalidInput, why);
    let Some(name) = program.file_name() else {
        return Err(invalid("program path has no file name"));
    };
    if program.as_os_str().encode_wide().any(|unit| unit == 0) {
        return Err(invalid("program path holds a zero"));
    }
    let mut path = program.to_path_buf();
    let bare = path.as_os_str() == name;
    if bare {
        path = std::env::current_exe()?.with_file_name(name);
    }
    let suffixed = (path.extension()).is_some_and(|it| it.eq_ignore_ascii_case("exe"));
    if !suffixed {
        let mut with = path.clone().into_os_string();
        with.push(".exe");
        if Path::new(&with).exists() {
            path = PathBuf::from(with);
        }
    }
    if bare && !path.exists() {
        return Err(Error::new(ErrorKind::NotFound, "program not found"));
    }
    long(&path)
}

/// `path` with a zero at the end, in the form without a limit when it is a long one.
fn long(path: &Path) -> Result<Vec<u16>> {
    /// A folder's path may be this long, with room for a file's short name in it.
    const SHORT: usize = 248;
    let units = |text: &OsStr| text.encode_wide().collect::<Vec<u16>>();
    let mut wide = units(path.as_os_str());
    let plain = !path.as_os_str().as_encoded_bytes().starts_with(br"\\?\");
    if wide.len() >= SHORT && plain {
        let whole = units(std::path::absolute(path)?.as_os_str());
        let share = units(OsStr::new(r"\\"));
        wide = match whole.strip_prefix(share.as_slice()) {
            Some(rest) => [&units(OsStr::new(r"\\?\UNC\")), rest].concat(),
            None => [units(OsStr::new(r"\\?\")), whole].concat(),
        };
    }
    wide.push(0);
    Ok(wide)
}

/// The two ends of a pipe, to read and to write. No process inherits either.
pub(crate) fn pipe() -> Result<(OwnedHandle, File)> {
    let (mut read, mut write): (HANDLE, HANDLE) = (null_mut(), null_mut());
    // SAFETY: both results are this frame's. With no attributes nobody inherits them.
    if unsafe { CreatePipe(&mut read, &mut write, null(), 0) } == 0 {
        return Err(Error::last_os_error());
    }
    // SAFETY: the call made both for this function.
    Ok(unsafe {
        (
            OwnedHandle::from_raw_handle(read.cast()),
            File::from_raw_handle(write.cast()),
        )
    })
}

/// What a start is told beside its start information, each by handles, of words, so that it is
/// aligned.
pub(crate) struct Attributes<'a> {
    list: Vec<usize>,
    _handles: PhantomData<&'a [HANDLE]>,
}

impl<'a> Attributes<'a> {
    pub(crate) fn new(about: &[(u32, &'a [HANDLE])]) -> Result<Self> {
        Self::with_room(about, 0)
    }

    /// Those of a guest process, which is refused what it has no use for ([`limits`]).
    fn of_guest(about: &[(u32, &'a [HANDLE])]) -> Result<Self> {
        Self::limited(about, &limits::OF_A_GUEST)
    }

    /// Those of the kernel's process, which is refused what it has no use for.
    pub(crate) fn of_kernel(about: &[(u32, &'a [HANDLE])]) -> Result<Self> {
        Self::limited(about, &limits::OF_THE_KERNEL)
    }

    fn limited(about: &[(u32, &'a [HANDLE])], limits: &[limits::Limit]) -> Result<Self> {
        let made = Self::with_room(about, limits.len() as u32)?;
        // SAFETY: the list was made with room for these.
        unsafe { limits::add(made.at(), limits) }?;
        Ok(made)
    }

    /// With room for `more` entries.
    fn with_room(about: &[(u32, &'a [HANDLE])], more: u32) -> Result<Self> {
        let mut size = 0;
        let entries = about.len() as u32 + more;
        // SAFETY: with no list the call only says how large one for that many entries is.
        unsafe { InitializeProcThreadAttributeList(null_mut(), entries, 0, &mut size) };
        let mut list = vec![0usize; size.div_ceil(size_of::<usize>())];
        let at = list.as_mut_ptr().cast();
        // SAFETY: the list is at least `size` bytes.
        if unsafe { InitializeProcThreadAttributeList(at, entries, 0, &mut size) } == 0 {
            return Err(Error::last_os_error());
        }
        // From here on it is ended when it goes. Its words stay where they are.
        let made = Self {
            list,
            _handles: PhantomData,
        };
        for (which, handles) in about {
            // SAFETY: the list was begun above, and the handles outlive it.
            let named = unsafe {
                UpdateProcThreadAttribute(
                    made.at(),
                    0,
                    *which as usize,
                    handles.as_ptr().cast(),
                    size_of_val(*handles),
                    null_mut(),
                    null(),
                )
            };
            if named == 0 {
                return Err(Error::last_os_error());
            }
        }
        Ok(made)
    }

    pub(crate) fn at(&self) -> LPPROC_THREAD_ATTRIBUTE_LIST {
        self.list.as_ptr().cast_mut().cast()
    }
}

impl Drop for Attributes<'_> {
    fn drop(&mut self) {
        // SAFETY: the list was begun, and nothing uses it after this.
        unsafe { DeleteProcThreadAttributeList(self.at()) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use windows_sys::Win32::Foundation::{
        CompareObjectHandles, DuplicateHandle, DUPLICATE_SAME_ACCESS,
    };
    use windows_sys::Win32::System::Threading::{
        GetCurrentProcess, GetProcessMitigationPolicy, ProcessChildProcessPolicy,
        ProcessDynamicCodePolicy, ProcessExtensionPointDisablePolicy, ProcessImageLoadPolicy,
        ProcessStrictHandleCheckPolicy, ProcessSystemCallDisablePolicy, PROCESS_MITIGATION_POLICY,
    };

    /// A program of the system's that reads its input to the end, and says nothing of an empty one.
    fn reader() -> PathBuf {
        Path::new(&std::env::var_os("SystemRoot").unwrap()).join(r"System32\sort.exe")
    }

    /// One of this process's own, tied until this process ends.
    fn alone(program: &Path, also: Option<(&str, &str)>) -> Result<(Child, File)> {
        let tie = std::mem::ManuallyDrop::new(Tie::new()?);
        start(program, also, None, &tie)
    }

    #[test]
    fn nfr4_a_process_reads_its_input_and_says_how_it_ended() {
        let (mut child, input) = alone(&reader(), None).unwrap();
        assert!(child.try_wait().unwrap().is_none(), "its input goes on");
        drop(input);
        assert_eq!(child.wait().unwrap().code(), Some(0));
        assert_eq!(child.try_wait().unwrap().unwrap().code(), Some(0));
        child.kill().unwrap();
    }

    #[test]
    fn nfr5_a_process_has_the_variable_it_is_given_beside_those_of_this_one() {
        let shell = std::env::var_os("ComSpec").unwrap();
        let given = Some(("DSX_CHILD_TEST", "40"));
        let (mut child, mut input) = alone(Path::new(&shell), given).unwrap();
        input
            .write_all(b"if defined SystemRoot exit %DSX_CHILD_TEST%\r\nexit 1\r\n")
            .unwrap();
        drop(input);
        assert_eq!(child.wait().unwrap().code(), Some(40));
        assert!(std::env::var_os("DSX_CHILD_TEST").is_none());
    }

    #[test]
    fn x_fr2_a_process_starts_no_program() {
        let shell = std::env::var_os("ComSpec").unwrap();
        let (mut child, mut input) = alone(Path::new(&shell), None).unwrap();
        // A command of the shell's own runs, and a program does not.
        input
            .write_all(b"ver >nul || exit 1\r\nsort.exe <nul >nul 2>nul && exit 2\r\nexit 40\r\n")
            .unwrap();
        drop(input);
        assert_eq!(child.wait().unwrap().code(), Some(40));
    }

    #[test]
    fn x_fr2_a_process_does_not_start_where_its_token_cannot_be_used() {
        let tie = Tie::new().unwrap();
        // An open handle, and of no token.
        let (other, _write) = pipe().unwrap();
        let token = Some(other.as_raw_handle().cast());
        let refused = start_with(&reader(), &[], None, None, &tie, token);
        let why = refused.err().expect("it has this process's token");
        assert!(why.to_string().contains("token"), "{why}");
        // Nothing runs that is tied to it: what it would have been was not made.
        let (mut child, input) = start_with(&reader(), &[], None, None, &tie, None).unwrap();
        drop(input);
        assert!(child.wait().unwrap().success());
    }

    #[test]
    fn fr28_a_process_is_started_with_the_words_it_is_given() {
        let shell = std::env::var_os("ComSpec").unwrap();
        let tie = Tie::new().unwrap();
        let words = ["/d", "/c", "exit", "41"];
        let (mut child, _input) =
            start_with(Path::new(&shell), &words, None, None, &tie, None).unwrap();
        assert_eq!(child.wait().unwrap().code(), Some(41));
    }

    /// The word that says what `child` keeps to of `policy`.
    fn policy(child: &Child, policy: PROCESS_MITIGATION_POLICY) -> u32 {
        let mut word = 0u32;
        // SAFETY: each policy asked for is one word of flags, and the process is open.
        let told =
            unsafe { GetProcessMitigationPolicy(child.raw(), policy, (&raw mut word).cast(), 4) };
        assert_ne!(told, 0, "{policy}: {}", Error::last_os_error());
        word
    }

    #[test]
    fn x_fr2_a_process_is_refused_from_its_start_what_it_has_no_use_for() {
        let (mut child, input) = alone(&reader(), None).unwrap();
        for (name, which, flags) in [
            ("programs of its own", ProcessChildProcessPolicy, 1),
            // Raised at once, and for good.
            ("wrong handles", ProcessStrictHandleCheckPolicy, 3),
            ("win32k", ProcessSystemCallDisablePolicy, 1),
            ("extension points", ProcessExtensionPointDisablePolicy, 1),
            ("code made while it runs", ProcessDynamicCodePolicy, 1),
            ("libraries from elsewhere", ProcessImageLoadPolicy, 3),
        ] {
            let set = policy(&child, which);
            assert_eq!(set & flags, flags, "{name}: {set:#x}");
        }
        drop(input);
        assert!(child.wait().unwrap().success());
    }

    #[test]
    fn nfr4_processes_that_start_at_once_inherit_none_of_each_others_handles() {
        let _starts = (crate::crash::tests::STARTS.lock()).unwrap_or_else(|held| held.into_inner());
        let (kept, _write) = pipe().unwrap();
        let other = Handed::of(kept.as_raw_handle().cast(), None)
            .unwrap()
            .unwrap();
        let mut started: Vec<_> = std::thread::scope(|scope| {
            let starts: Vec<_> = (0..8)
                .map(|_| scope.spawn(|| alone(&reader(), None).unwrap()))
                .collect();
            (starts.into_iter())
                .map(|start| start.join().unwrap())
                .collect()
        });
        for (child, _) in &started {
            assert!(!has(child, other.at()));
        }
        // Once a process has ended, nobody has the end of its pipe that is read.
        while let Some((mut child, mut input)) = started.pop() {
            child.kill().unwrap();
            assert_eq!(child.wait().unwrap().code(), Some(1));
            assert!(input.write_all(b"x").is_err(), "another process has it");
        }
    }

    /// Whether `child` has what this process's `own` handle names, at the same value: an inherited
    /// handle has the value it had.
    fn has(child: &Child, own: HANDLE) -> bool {
        let mut copy = null_mut();
        // SAFETY: the copy is made into this process, compared and closed.
        unsafe {
            let this = GetCurrentProcess();
            let from = child.raw();
            if DuplicateHandle(from, own, this, &mut copy, 0, 0, DUPLICATE_SAME_ACCESS) == 0 {
                return false;
            }
            let copy = OwnedHandle::from_raw_handle(copy.cast());
            CompareObjectHandles(copy.as_raw_handle().cast(), own) != 0
        }
    }

    #[test]
    fn fr37_a_process_is_a_child_of_the_one_it_is_put_under_and_not_tied_to_it() {
        // Without the limits of a guest process, as the one above an app's processes: Windows starts
        // nothing under a process that may start no program.
        let starts = (crate::crash::tests::STARTS.lock()).unwrap_or_else(|held| held.into_inner());
        let mut parent = std::process::Command::new(reader())
            .stdin(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        drop(starts);
        let above = Above::open(parent.id()).unwrap();
        assert!(above.runs());
        let under = |tie: &Tie| start(&reader(), None, Some(&above), tie);
        let (tie, other) = (Tie::new().unwrap(), Tie::new().unwrap());
        let (mut child, input) = under(&tie).unwrap();
        let (mut second, _held) = under(&other).unwrap();
        for child in [&child, &second] {
            assert!(above.is_above(child.id()).unwrap());
        }
        assert!(!above.is_above(parent.id()).unwrap());
        // One with this process's own rights begins there too, though it is made for a console.
        let shell = reader().with_file_name("cmd.exe");
        let mut own = above.start(&shell, &["/c", "exit", "7"]).unwrap();
        assert_eq!(own.wait().unwrap().code(), Some(7));
        // It is tied to whoever started it, from its start.
        drop(other);
        second.wait().unwrap();
        // The end of the one above ends nothing below, and nothing can be started under it.
        parent.kill().unwrap();
        parent.wait().unwrap();
        assert!(!above.runs());
        assert!(under(&tie).is_err());
        assert!(child.try_wait().unwrap().is_none());
        // Its input came to it through the one above, and nobody else has an end of it.
        drop(input);
        assert_eq!(child.wait().unwrap().code(), Some(0));
    }

    #[test]
    fn nfr4_a_program_that_is_not_there_is_said_to_be_missing() {
        let missing = |path: &str| alone(Path::new(path), None).err().unwrap();
        assert_eq!(missing("no-such-program").kind(), ErrorKind::NotFound);
        let beside = reader().with_file_name("no-such-program.exe");
        assert_eq!(
            missing(beside.to_str().unwrap()).raw_os_error(),
            Some(2),
            "Windows's own word for it"
        );
        assert_eq!(missing("").kind(), ErrorKind::InvalidInput);
    }

    #[test]
    fn nfr4_a_program_is_found_by_a_long_path_and_without_its_suffix() {
        let text = |path: &Path| {
            let wide = long(path).unwrap();
            String::from_utf16(&wide[..wide.len() - 1]).unwrap()
        };
        let deep = "d".repeat(250);
        assert_eq!(text(Path::new(r"C:\a\b.exe")), r"C:\a\b.exe");
        assert_eq!(
            text(Path::new(&format!(r"C:\{deep}\b.exe"))),
            format!(r"\\?\C:\{deep}\b.exe")
        );
        assert_eq!(
            text(Path::new(&format!(r"\\server\share\{deep}\b.exe"))),
            format!(r"\\?\UNC\server\share\{deep}\b.exe")
        );
        let (mut child, input) = alone(&reader().with_extension(""), None).unwrap();
        drop(input);
        assert!(child.wait().unwrap().success());
    }
}
