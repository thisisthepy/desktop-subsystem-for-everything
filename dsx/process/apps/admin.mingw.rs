//! The small service as one of Windows'. It is registered to be started by hand, a program of the user's
//! starts it with its first request ([`ask`]), and it ends by itself.
//!
//! - It listens at a named pipe that takes programs of the users who are signed in at this computer. None in
//!   a container and none of a lower integrity level reaches it, so what runs of a guest cannot ask for
//!   anything, whatever becomes of it.
//! - Windows says who is connected ([`crate::admin::Who`]), and that user's programs are all that is
//!   changed ([`Programs`]).
//! - It starts no program for whoever asks, and what it makes are further names of programs that the setup
//!   put there. The setup registers it without the privileges it has no use for.

use std::collections::BTreeSet;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use dsx_admin_protocol::types::ShowApp;
use dsx_transport::{Closer, Connection, Listener, Stop, TransportError};
use windows_sys::Win32::Foundation::NO_ERROR;
use windows_sys::Win32::System::Services::{
    RegisterServiceCtrlHandlerExW, SetServiceStatus, StartServiceCtrlDispatcherW,
    SERVICE_ACCEPT_SHUTDOWN, SERVICE_ACCEPT_STOP, SERVICE_CONTROL_INTERROGATE,
    SERVICE_CONTROL_SHUTDOWN, SERVICE_CONTROL_STOP, SERVICE_NOTIFY_STOPPED, SERVICE_RUNNING,
    SERVICE_START_PENDING, SERVICE_STATUS, SERVICE_STATUS_HANDLE, SERVICE_STOPPED,
    SERVICE_STOP_PENDING, SERVICE_TABLE_ENTRYW, SERVICE_WIN32_OWN_PROCESS,
};

use super::{serve, Asks, Callers, Holds, Who, Work};
use crate::programs::ends::AppEnds;
use crate::programs::{apps_folder, user_folder, Maker, Rules, Said, Subsystem};
use dsx_process::link_listener::{connect_to, handed, Carries, Keeper, LinkListener};
use dsx_process::pipe::{client_user, wide};
use dsx_process::service_start::{empty_status, wait_for_state, WindowsServiceStarter};

/// Where a subsystem's service is.
#[derive(Debug, Clone, Copy)]
pub struct Place {
    /// What it is registered as.
    pub service: &'static str,
    /// `\\.\pipe\<name>`.
    pub pipe: &'static str,
    /// Whose it is, such as `DSL`.
    pub whose: &'static str,
}

/// Who may open the pipe: the system does anything with it, and a program of a user who is signed in at
/// this computer reads and writes. That is without `FILE_CREATE_PIPE_INSTANCE`, by which it could serve
/// the pipe itself. Windows asks for a container's own right as well, and there is none; and of a level
/// below the ordinary one it lets nobody read or write. The pipe is the system's own, by which whoever opens it
/// knows that it is no other program's: without that, Windows has it belong to the administrators.
const TAKES: &str = "O:SYD:P(A;;GA;;;SY)(A;;0x12019b;;;IU)S:(ML;;NWNR;;;ME)";

/// The programs that open the pipe.
pub struct PipeCallers(LinkListener);

impl PipeCallers {
    pub fn bind(pipe: &str) -> io::Result<Self> {
        Self::bind_as(pipe, TAKES)
    }

    /// [`PipeCallers::bind`], for those that `takes` names.
    fn bind_as(pipe: &str, takes: &str) -> io::Result<Self> {
        LinkListener::bind_as(pipe, Carries::Frames, takes).map(Self)
    }
}

impl Callers for PipeCallers {
    fn next(
        &mut self,
        timeout: Option<Duration>,
    ) -> Result<(Box<dyn Connection>, Who), TransportError> {
        let pipe = self.0.accept_pipe_within(timeout)?;
        let own = pipe.try_clone()?;
        let who = move || client_user(&own).map_err(|why| why.to_string());
        Ok((handed(pipe, Carries::Frames)?, Box::new(who)))
    }

    fn closer(&self) -> Closer {
        self.0.closer()
    }
}

/// The programs of every user's apps, as [`crate::programs`] makes them.
pub struct Programs {
    subsystem: &'static Subsystem,
    /// The folder of the subsystem's own programs.
    folder: PathBuf,
    rules: Box<dyn Rules>,
    ends: AppEnds,
    /// Whether Windows was told of the names that were there, which is done before the first change.
    told: Mutex<bool>,
}

impl Programs {
    /// Of `subsystem`, whose programs are in `folder`.
    pub fn new(subsystem: &'static Subsystem, folder: &Path, rules: Box<dyn Rules>) -> Self {
        Self {
            subsystem,
            folder: folder.to_owned(),
            rules,
            ends: AppEnds::new(subsystem, folder, &folder.join(subsystem.process), true),
            told: Mutex::default(),
        }
    }

    fn maker(&self, user: &str) -> Maker<'_> {
        Maker::of(self.subsystem, &self.folder, user, &*self.rules).with_ends(&self.ends)
    }

    /// Has Windows tell of the ends of the programs that are there, and of no other: an update of the
    /// subsystem took back what was set for apps. Gives what went wrong.
    fn tell(&self) -> Option<String> {
        let mut told = self.told.lock().unwrap_or_else(PoisonError::into_inner);
        if std::mem::replace(&mut *told, true) {
            return None;
        }
        self.ends.all().err()
    }

    /// Removes the programs of users whom this computer has no more, and gives what is left.
    pub fn clear_gone(&self, is_here: impl Fn(&str) -> bool) -> Vec<String> {
        let folders = std::fs::read_dir(apps_folder(&self.folder));
        let users = (folders.into_iter().flatten().flatten())
            .filter_map(|folder| folder.file_name().into_string().ok());
        let gone = users.filter(|user| !is_here(user));
        gone.flat_map(|user| self.maker(&user).clear()).collect()
    }
}

/// How many bytes the files in `folder` and below it have that are no further names of a program.
fn bytes_in(folder: &Path) -> u64 {
    let entries = std::fs::read_dir(folder).into_iter().flatten().flatten();
    let one = |entry: std::fs::DirEntry| match entry.metadata() {
        // Of a link this is what the link itself is, and nobody follows it.
        Ok(it) if it.is_dir() => bytes_in(&entry.path()),
        Ok(it) if it.is_file() && entry.path().extension().is_none_or(|it| it != "exe") => it.len(),
        _ => 0,
    };
    entries.map(one).sum()
}

impl Work for Programs {
    fn holds(&self, user: &str) -> Holds {
        Holds {
            apps: self.maker(user).packages().len(),
            bytes: bytes_in(&user_folder(&self.folder, user)),
        }
    }

    fn has(&self, user: &str, key: &str) -> bool {
        self.maker(user).has(key)
    }

    fn show(&self, user: &str, key: &str, asked: &ShowApp) -> Result<Vec<String>, String> {
        let mut left: Vec<String> = self.tell().into_iter().collect();
        let picture = |png: &Vec<u8>| (!png.is_empty()).then(|| png.clone());
        left.extend(self.maker(user).follow(&Said {
            package: key.to_owned(),
            label: asked.label.clone(),
            icon: picture(&asked.icon_png),
            small_icon: picture(&asked.small_icon_png),
            listed: true,
            ..Said::default()
        })?);
        Ok(left)
    }

    fn keep(&self, user: &str, keys: &BTreeSet<String>) -> Result<Vec<String>, String> {
        let mut left: Vec<String> = self.tell().into_iter().collect();
        let keys = keys.iter().map(String::as_str).collect();
        left.extend(self.maker(user).keep(&keys));
        Ok(left)
    }

    fn all(&self, user: &str) -> BTreeSet<String> {
        self.maker(user).packages().into_iter().collect()
    }
}

/// What the running service is.
struct Running {
    place: Place,
    work: Mutex<Option<Arc<dyn Work>>>,
    handle: Mutex<Option<usize>>,
    /// Ends the service before its last connection does.
    stop: Stop,
    result: Mutex<Result<(), String>>,
}

static RUNNING: OnceLock<Running> = OnceLock::new();

fn held<T>(lock: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    lock.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Running {
    fn report(&self, state: u32, failed: bool) {
        let Some(handle) = *held(&self.handle) else {
            return;
        };
        let status = SERVICE_STATUS {
            dwServiceType: SERVICE_WIN32_OWN_PROCESS,
            dwCurrentState: state,
            dwControlsAccepted: match state {
                SERVICE_RUNNING => SERVICE_ACCEPT_STOP | SERVICE_ACCEPT_SHUTDOWN,
                _ => 0,
            },
            dwWin32ExitCode: u32::from(failed),
            // How long Windows lets what is being done come to its end.
            dwWaitHint: 30_000,
            ..empty_status()
        };
        // SAFETY: the handle Windows gave this service, and a status that outlives the call.
        unsafe { SetServiceStatus(handle as SERVICE_STATUS_HANDLE, &status) };
    }

    fn run(&self) -> Result<(), String> {
        let work = held(&self.work).take().ok_or("it was started twice")?;
        let mut callers = PipeCallers::bind(self.place.pipe)
            .map_err(|why| format!("{}: {why}", self.place.pipe))?;
        let _ends = self.stop.close_on_stop(callers.closer());
        // Whoever started it is told that it runs, and connects then.
        self.report(SERVICE_RUNNING, false);
        serve(&mut callers, work).map_err(|why| why.to_string())
    }
}

/// Runs this program as the service at `place`, which does `work`, until its last connection is gone. Fails
/// at once in a program that the service manager did not start.
pub fn run(place: Place, work: Arc<dyn Work>) -> Result<(), String> {
    let running = Running {
        place,
        work: Mutex::new(Some(work)),
        handle: Mutex::default(),
        stop: Stop::new(),
        result: Mutex::new(Err("the service ended before it began".to_owned())),
    };
    let running = RUNNING.get_or_init(|| running);
    let mut name = wide(place.service);
    let table = [
        SERVICE_TABLE_ENTRYW {
            lpServiceName: name.as_mut_ptr(),
            lpServiceProc: Some(service_main),
        },
        SERVICE_TABLE_ENTRYW::default(),
    ];
    // SAFETY: a table that ends with an empty entry, whose name outlives the call. It returns once the
    // service stopped.
    if unsafe { StartServiceCtrlDispatcherW(table.as_ptr()) } == 0 {
        let why = io::Error::last_os_error();
        return Err(format!(
            "this program is started by Windows, as the service {:?}: {why}",
            place.service
        ));
    }
    held(&running.result).clone()
}

unsafe extern "system" fn service_main(_count: u32, _arguments: *mut windows_sys::core::PWSTR) {
    let Some(running) = RUNNING.get() else { return };
    let name = wide(running.place.service);
    // SAFETY: a name that ends with a zero, and a function that takes what Windows calls it with.
    let handle =
        unsafe { RegisterServiceCtrlHandlerExW(name.as_ptr(), Some(control), std::ptr::null()) };
    if handle.is_null() {
        return;
    }
    *held(&running.handle) = Some(handle as usize);
    running.report(SERVICE_START_PENDING, false);
    let result = running.run();
    let failed = result.is_err();
    if let Err(why) = &result {
        eprintln!("{}: {why}", running.place.service);
    }
    *held(&running.result) = result;
    running.report(SERVICE_STOPPED, failed);
}

unsafe extern "system" fn control(
    control: u32,
    _event: u32,
    _data: *mut std::ffi::c_void,
    _context: *mut std::ffi::c_void,
) -> u32 {
    use windows_sys::Win32::Foundation::ERROR_CALL_NOT_IMPLEMENTED;
    match (control, RUNNING.get()) {
        (SERVICE_CONTROL_STOP | SERVICE_CONTROL_SHUTDOWN, Some(running)) => {
            running.report(SERVICE_STOP_PENDING, false);
            running.stop.stop();
            NO_ERROR
        }
        (SERVICE_CONTROL_INTERROGATE, _) => NO_ERROR,
        _ => ERROR_CALL_NOT_IMPLEMENTED,
    }
}

/// Starts the service at `place` when it does not run, and greets it as the program `build`. It takes
/// `wait` at most, and says at once why when the service is not there.
pub fn ask(place: &Place, build: &str, wait: Duration) -> Result<Asks, String> {
    let deadline = Instant::now() + wait;
    let left = || deadline.saturating_duration_since(Instant::now());
    loop {
        WindowsServiceStarter::new(place.service, place.whose, left()).start_again()?;
        let why = match connect_to(place.pipe, Keeper::Service) {
            Ok(connection) => match Asks::new(connection, build, left()) {
                Ok(asks) => return Ok(asks),
                Err(why) => why,
            },
            // Somebody else has the pipe.
            Err(why) if why.kind() == io::ErrorKind::PermissionDenied => {
                return Err(format!("{}: {why}", place.pipe));
            }
            Err(why) => why.to_string(),
        };
        // It may have been about to end, which it says next. A service that goes on refused this program.
        let ends = wait_for_state(
            place.service,
            SERVICE_NOTIFY_STOPPED,
            &Stop::new(),
            Some(deadline),
        );
        if !ends {
            return Err(why);
        }
    }
}

/// Whether the app `key` ([`super::app_key`]) of the user `user` has programs of the installed release in
/// `folder`, that show `label` and `icon_png`: nobody has to be asked for them then. Gives its processes'.
pub fn made(
    subsystem: &'static Subsystem,
    folder: &Path,
    user: &str,
    key: &str,
    label: &str,
    icon_png: &[u8],
) -> Option<crate::programs::Programs> {
    let maker = Maker::of(subsystem, folder, user, &Reads);
    maker.made_as(key, label, icon_png)
}

/// The apps of the user `user` that have programs in `folder`.
pub fn apps_with_programs(
    subsystem: &'static Subsystem,
    folder: &Path,
    user: &str,
) -> BTreeSet<String> {
    let all = Maker::of(subsystem, folder, user, &Reads).packages();
    all.into_iter().collect()
}

/// For who only looks at what is there.
struct Reads;

impl Rules for Reads {
    fn make(&self, _: &Path, _: &str) -> Result<(), String> {
        Err("only the service makes rules".to_owned())
    }

    fn follow(&self, _: &Path, _: &Path, _: &str) -> Result<(), String> {
        Err("only the service makes rules".to_owned())
    }

    fn remove(&self, _: &[PathBuf]) -> Result<(), String> {
        Err("only the service removes rules".to_owned())
    }
}

#[cfg(test)]
#[path = "admin/tests.mingw.rs"]
mod tests;
