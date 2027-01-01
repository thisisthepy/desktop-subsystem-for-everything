//! A service of Windows' for its clients: started when it is wanted ([`WindowsServiceStarter`]), and waited
//! for until it listens ([`ServiceStartWatch`]), through the service manager's own notification of the
//! service's state. Nothing here asks again and again.

use std::ffi::c_void;
use std::sync::Arc;
use std::time::{Duration, Instant};

use dsx_base::wait::wait_until_deadline;
use dsx_transport::{Closer, Stop};
use windows_sys::Win32::Foundation::{
    ERROR_SERVICE_ALREADY_RUNNING, ERROR_SERVICE_DISABLED, NO_ERROR,
};
use windows_sys::Win32::System::Services::{
    CloseServiceHandle, NotifyServiceStatusChangeW, OpenSCManagerW, OpenServiceW,
    QueryServiceStatus, StartServiceW, SC_HANDLE, SC_MANAGER_CONNECT, SERVICE_CONTINUE_PENDING,
    SERVICE_NOTIFY_2W, SERVICE_NOTIFY_CONTINUE_PENDING, SERVICE_NOTIFY_PAUSED,
    SERVICE_NOTIFY_PAUSE_PENDING, SERVICE_NOTIFY_RUNNING, SERVICE_NOTIFY_START_PENDING,
    SERVICE_NOTIFY_STATUS_CHANGE, SERVICE_NOTIFY_STOPPED, SERVICE_NOTIFY_STOP_PENDING,
    SERVICE_PAUSED, SERVICE_PAUSE_PENDING, SERVICE_QUERY_STATUS, SERVICE_RUNNING, SERVICE_START,
    SERVICE_START_PENDING, SERVICE_STATUS, SERVICE_STOPPED, SERVICE_STOP_PENDING,
};

use crate::follower::ServiceStarts;
use crate::pipe::{event, raw, set, wide};

/// A handle of the service manager's, or of a service, closed when it goes.
pub struct OwnedScHandle(pub SC_HANDLE);

impl Drop for OwnedScHandle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: a valid service handle, closed once.
            unsafe { CloseServiceHandle(self.0) };
        }
    }
}

/// Starts the Windows service `name` through the Service Control Manager if it is not
/// already running, waiting until it enters the running state.
pub struct WindowsServiceStarter {
    name: String,
    /// Whose files setup replaces while it holds the service.
    whose: &'static str,
    timeout: Duration,
}

impl WindowsServiceStarter {
    /// Of the subsystem `whose`, such as `DSA`.
    pub fn new(name: &str, whose: &'static str, timeout: Duration) -> WindowsServiceStarter {
        WindowsServiceStarter {
            name: name.to_string(),
            whose,
            timeout,
        }
    }

    /// [`WindowsServiceStarter::start`], for a service that ends by itself: one that is about to end is
    /// waited for, and started again.
    pub fn start_again(&self) -> Result<(), String> {
        self.start_again_in(&InWindows::open(&self.name, SERVICE_QUERY_STATUS)?)?;
        self.start()
    }

    fn start_again_in(&self, service: &dyn Service) -> Result<(), String> {
        let ends = service.status()?.dwCurrentState == SERVICE_STOP_PENDING;
        if ends && !service.comes_to(SERVICE_NOTIFY_STOPPED, Instant::now() + self.timeout) {
            return Err(format!(
                "timed out waiting for service {:?} to end",
                self.name
            ));
        }
        Ok(())
    }

    pub fn start(&self) -> Result<(), String> {
        let rights = SERVICE_START | SERVICE_QUERY_STATUS;
        self.start_in(&InWindows::open(&self.name, rights)?)
    }

    fn start_in(&self, service: &dyn Service) -> Result<(), String> {
        let state = service.status()?.dwCurrentState;
        if state == SERVICE_RUNNING {
            return Ok(());
        }
        if state != SERVICE_START_PENDING {
            if let Err(err) = service.start() {
                if err.raw_os_error() == Some(ERROR_SERVICE_DISABLED as i32) {
                    return Err(format!(
                        "the service {:?} is held while setup replaces {}'s files; it starts \
                         again when setup is done",
                        self.name, self.whose
                    ));
                }
                if err.raw_os_error() != Some(ERROR_SERVICE_ALREADY_RUNNING as i32) {
                    return Err(format!("starting service {:?} failed: {err}", self.name));
                }
            }
        }
        // The SCM says when the service runs or stops; the time limit bounds that one wait.
        let settled = SERVICE_NOTIFY_RUNNING | SERVICE_NOTIFY_STOPPED;
        if !service.comes_to(settled, Instant::now() + self.timeout) {
            return Err(format!(
                "timed out waiting for service {:?} to start",
                self.name
            ));
        }
        let status = service.status()?;
        if status.dwCurrentState == SERVICE_RUNNING {
            return Ok(());
        }
        Err(format!(
            "service {:?} stopped (exit code {})",
            self.name, status.dwWin32ExitCode
        ))
    }
}

/// What a start asks of the service manager.
trait Service {
    fn status(&self) -> Result<SERVICE_STATUS, String>;
    fn start(&self) -> std::io::Result<()>;
    /// Whether the service comes to one of the states of `mask` before `deadline` ([`wait_for_state`]).
    fn comes_to(&self, mask: u32, deadline: Instant) -> bool;
}

/// A service that Windows has.
struct InWindows<'a> {
    name: &'a str,
    handle: OwnedScHandle,
}

impl<'a> InWindows<'a> {
    fn open(name: &'a str, rights: u32) -> Result<Self, String> {
        let handle = open_service(name, rights)?;
        Ok(Self { name, handle })
    }
}

impl Service for InWindows<'_> {
    fn status(&self) -> Result<SERVICE_STATUS, String> {
        status_of(&self.handle, self.name)
    }

    fn start(&self) -> std::io::Result<()> {
        // SAFETY: valid service handle, no arguments passed to start.
        match unsafe { StartServiceW(self.handle.0, 0, std::ptr::null()) } {
            0 => Err(std::io::Error::last_os_error()),
            _ => Ok(()),
        }
    }

    fn comes_to(&self, mask: u32, deadline: Instant) -> bool {
        wait_for_state(self.name, mask, &Stop::new(), Some(deadline))
    }
}

/// What tells a client of the local API that the service `name` has begun listening: the
/// SCM's notification of the service's state (`NotifyServiceStatusChangeW`), and the service
/// reports running only once its pipe listens. A named pipe cannot be
/// waited for while it does not exist: `WaitNamedPipe` returns at once then, whatever its
/// time-out, and the pipe namespace gives no notice of a new pipe.
///
/// A service that was running when the try was armed, and refused or ended the watch, is
/// waited for until it has stopped and runs again. Where the service is not installed (a test,
/// or a service run in a console), nothing tells a start and the wait lasts until the stop.
pub struct ServiceStartWatch {
    name: String,
    running_at_arm: bool,
}

impl ServiceStartWatch {
    pub fn new(name: &str) -> ServiceStartWatch {
        ServiceStartWatch {
            name: name.to_string(),
            running_at_arm: false,
        }
    }
}

impl ServiceStarts for ServiceStartWatch {
    fn arm(&mut self) {
        self.running_at_arm = open_service(&self.name, SERVICE_QUERY_STATUS)
            .and_then(|service| query_state(&service, &self.name))
            .is_ok_and(|state| state == SERVICE_RUNNING);
    }

    fn wait(&mut self, stop: &Stop) {
        self.wait_for(stop, None);
    }

    fn wait_until(&mut self, stop: &Stop, deadline: Instant) -> bool {
        self.wait_for(stop, Some(deadline))
    }
}

impl ServiceStartWatch {
    /// Waits for the service to run again since the arm, the stop, or `deadline` (never, when
    /// `None`). True when it runs.
    fn wait_for(&mut self, stop: &Stop, deadline: Option<Instant>) -> bool {
        const NOT_RUNNING: u32 = SERVICE_NOTIFY_STOPPED
            | SERVICE_NOTIFY_START_PENDING
            | SERVICE_NOTIFY_STOP_PENDING
            | SERVICE_NOTIFY_CONTINUE_PENDING
            | SERVICE_NOTIFY_PAUSE_PENDING
            | SERVICE_NOTIFY_PAUSED;
        if self.running_at_arm && !wait_for_state(&self.name, NOT_RUNNING, stop, deadline) {
            return false;
        }
        wait_for_state(&self.name, SERVICE_NOTIFY_RUNNING, stop, deadline)
    }
}

unsafe extern "system" fn state_notified(_context: *const c_void) {
    // The wait that queued the call reads the result from the buffer.
}

/// Waits for `stop`, or until `deadline` when there is one.
fn wait_out(stop: &Stop, deadline: Option<Instant>) {
    match deadline {
        Some(deadline) => {
            let left = deadline.saturating_duration_since(Instant::now());
            if !left.is_zero() {
                stop.wait_timeout(left);
            }
        }
        None => stop.wait(),
    }
}

/// Waits until the service `name` is in one of the states of `mask` (at once when it is now),
/// until `stop` comes, or until `deadline` (never, when `None`). True when the state came.
/// The SCM delivers its notification as an asynchronous procedure call to this thread, which
/// waits alertably on the stop's event.
pub fn wait_for_state(name: &str, mask: u32, stop: &Stop, deadline: Option<Instant>) -> bool {
    use windows_sys::Win32::Foundation::{WAIT_IO_COMPLETION, WAIT_OBJECT_0, WAIT_TIMEOUT};
    use windows_sys::Win32::System::Threading::{SleepEx, WaitForSingleObjectEx};
    let Ok(stopped) = event().map(Arc::new) else {
        wait_out(stop, deadline);
        return false;
    };
    let _closing = stop.close_on_stop({
        let stopped = Arc::clone(&stopped);
        Closer::new(move || set(&stopped))
    });
    let Ok(service) = open_service(name, SERVICE_QUERY_STATUS) else {
        // Not installed: nothing tells a start of it.
        wait_out(stop, deadline);
        return false;
    };
    // Boxed so it stays where the SCM writes it until the call came or the handle is closed.
    let mut notify: Box<SERVICE_NOTIFY_2W> = Box::default();
    notify.dwVersion = SERVICE_NOTIFY_STATUS_CHANGE;
    notify.pfnNotifyCallback = Some(state_notified);
    loop {
        // SAFETY: a service handle opened with SERVICE_QUERY_STATUS and a buffer that stays
        // valid until the call came (below) or the handle is closed (on the stop).
        let asked = unsafe { NotifyServiceStatusChangeW(service.0, mask, &*notify) };
        if asked != NO_ERROR {
            // A service marked for deletion, or an SCM that refuses: nothing will tell a
            // start of this service any more.
            wait_out(stop, deadline);
            return false;
        }
        // Times out only once the deadline has passed, though Windows ends a timed wait on its
        // clock tick, which can come before it; the request stays asked meanwhile.
        let woke = wait_until_deadline(deadline, |millis| {
            // SAFETY: an event this function owns; alertable, so the SCM's call runs here.
            unsafe { WaitForSingleObjectEx(raw(&stopped), millis, 1) }
        });
        if woke == WAIT_IO_COMPLETION {
            if notify.dwNotificationStatus == NO_ERROR
                && state_bit(notify.ServiceStatus.dwCurrentState) & mask != 0
            {
                return true;
            }
            continue;
        }
        // The stop: closing the service handle cancels the request, and the SCM queues no
        // more calls after it; one queued before runs in the alertable zero wait, while the
        // buffer is still alive.
        drop(service);
        // SAFETY: an alertable zero wait only runs calls already queued to this thread.
        unsafe { SleepEx(0, 1) };
        if woke != WAIT_OBJECT_0 && woke != WAIT_TIMEOUT {
            wait_out(stop, deadline);
        }
        return false;
    }
}

/// The notification bit (`SERVICE_NOTIFY_*`) of a service state (`SERVICE_*`).
fn state_bit(state: u32) -> u32 {
    match state {
        SERVICE_STOPPED => SERVICE_NOTIFY_STOPPED,
        SERVICE_START_PENDING => SERVICE_NOTIFY_START_PENDING,
        SERVICE_STOP_PENDING => SERVICE_NOTIFY_STOP_PENDING,
        SERVICE_RUNNING => SERVICE_NOTIFY_RUNNING,
        SERVICE_CONTINUE_PENDING => SERVICE_NOTIFY_CONTINUE_PENDING,
        SERVICE_PAUSE_PENDING => SERVICE_NOTIFY_PAUSE_PENDING,
        SERVICE_PAUSED => SERVICE_NOTIFY_PAUSED,
        _ => 0,
    }
}

/// Opens the service `name` with `access`.
pub fn open_service(name: &str, access: u32) -> Result<OwnedScHandle, String> {
    // SAFETY: null machine and database names connect to the local active SCM database.
    let scm = unsafe { OpenSCManagerW(std::ptr::null(), std::ptr::null(), SC_MANAGER_CONNECT) };
    if scm.is_null() {
        return Err(format!(
            "opening the Service Control Manager failed: {}",
            std::io::Error::last_os_error()
        ));
    }
    let scm = OwnedScHandle(scm);
    let name_w = wide(name);
    // SAFETY: a valid SCM handle and a NUL-terminated service name.
    let service = unsafe { OpenServiceW(scm.0, name_w.as_ptr(), access) };
    if service.is_null() {
        return Err(format!(
            "opening service {name:?} failed: {}",
            std::io::Error::last_os_error()
        ));
    }
    Ok(OwnedScHandle(service))
}

pub fn empty_status() -> SERVICE_STATUS {
    SERVICE_STATUS {
        dwServiceType: 0,
        dwCurrentState: 0,
        dwControlsAccepted: 0,
        dwWin32ExitCode: 0,
        dwServiceSpecificExitCode: 0,
        dwCheckPoint: 0,
        dwWaitHint: 0,
    }
}

/// What the SCM says of the service `name`, which is open.
pub fn status_of(service: &OwnedScHandle, name: &str) -> Result<SERVICE_STATUS, String> {
    let mut status = empty_status();
    // SAFETY: a valid service handle and status pointer.
    if unsafe { QueryServiceStatus(service.0, &mut status) } == 0 {
        return Err(format!(
            "querying service {name:?} status failed: {}",
            std::io::Error::last_os_error()
        ));
    }
    Ok(status)
}

/// The state of the service `name` (`SERVICE_*`), which is open.
pub fn query_state(service: &OwnedScHandle, name: &str) -> Result<u32, String> {
    Ok(status_of(service, name)?.dwCurrentState)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::{Cell, RefCell};
    use std::collections::VecDeque;

    const LONG: Duration = Duration::from_secs(60);

    /// A service that begins to start as it is asked to, and goes through its next states while somebody waits.
    struct Fake {
        state: Cell<u32>,
        next: RefCell<VecDeque<u32>>,
        /// What a start is answered with, where it is refused.
        refuses: Option<u32>,
        starts: Cell<u32>,
        waits: Cell<u32>,
    }

    impl Fake {
        fn new(state: u32, next: &[u32]) -> Fake {
            Fake {
                state: Cell::new(state),
                next: RefCell::new(next.iter().copied().collect()),
                refuses: None,
                starts: Cell::default(),
                waits: Cell::default(),
            }
        }

        fn counts(&self) -> (u32, u32) {
            (self.starts.get(), self.waits.get())
        }
    }

    impl Service for Fake {
        fn status(&self) -> Result<SERVICE_STATUS, String> {
            Ok(SERVICE_STATUS {
                dwCurrentState: self.state.get(),
                dwWin32ExitCode: 7,
                ..empty_status()
            })
        }

        fn start(&self) -> std::io::Result<()> {
            self.starts.set(self.starts.get() + 1);
            let refused = |code: u32| std::io::Error::from_raw_os_error(code as i32);
            if self.refuses != Some(ERROR_SERVICE_DISABLED) {
                self.state.set(SERVICE_START_PENDING);
            }
            self.refuses.map_or(Ok(()), |code| Err(refused(code)))
        }

        fn comes_to(&self, mask: u32, _: Instant) -> bool {
            self.waits.set(self.waits.get() + 1);
            while state_bit(self.state.get()) & mask == 0 {
                let Some(next) = self.next.borrow_mut().pop_front() else {
                    return false;
                };
                self.state.set(next);
            }
            true
        }
    }

    fn starter() -> WindowsServiceStarter {
        WindowsServiceStarter::new("DsxTest", "DSX", LONG)
    }

    #[test]
    fn x_fr41_a_service_that_does_not_run_is_started_once_and_waited_for() {
        let service = Fake::new(SERVICE_START_PENDING, &[SERVICE_RUNNING]);
        assert_eq!(starter().start_in(&service), Ok(()));
        assert_eq!(service.counts(), (0, 1), "somebody else started it");
        let service = Fake::new(SERVICE_STOPPED, &[SERVICE_RUNNING]);
        assert_eq!(starter().start_in(&service), Ok(()));
        assert_eq!(service.counts(), (1, 1));
    }

    #[test]
    fn x_fr41_a_service_that_runs_is_neither_started_nor_waited_for() {
        let service = Fake::new(SERVICE_RUNNING, &[]);
        assert_eq!(starter().start_again_in(&service), Ok(()));
        assert_eq!(starter().start_in(&service), Ok(()));
        assert_eq!(service.counts(), (0, 0));
    }

    #[test]
    fn x_fr41_a_service_that_is_about_to_end_is_started_after_it_ended() {
        let service = Fake::new(SERVICE_STOP_PENDING, &[SERVICE_STOPPED]);
        assert_eq!(starter().start_again_in(&service), Ok(()));
        assert_eq!(service.state.get(), SERVICE_STOPPED);
        assert_eq!(service.counts(), (0, 1));
        let stuck = Fake::new(SERVICE_STOP_PENDING, &[]);
        let why = starter().start_again_in(&stuck).unwrap_err();
        assert!(why.contains("to end"), "{why}");
    }

    /// Two programs of the user's that ask at once: Windows tells the second that it runs.
    #[test]
    fn x_fr41_a_service_that_another_program_started_first_is_as_good() {
        let mut service = Fake::new(SERVICE_STOPPED, &[SERVICE_RUNNING]);
        service.refuses = Some(ERROR_SERVICE_ALREADY_RUNNING);
        assert_eq!(starter().start_in(&service), Ok(()));
        assert_eq!(service.counts(), (1, 1));
    }

    #[test]
    fn x_fr41_a_service_that_does_not_come_says_why() {
        let mut held = Fake::new(SERVICE_STOPPED, &[]);
        held.refuses = Some(ERROR_SERVICE_DISABLED);
        let why = starter().start_in(&held).unwrap_err();
        assert!(why.contains("setup replaces DSX's files"), "{why}");
        assert_eq!(held.counts(), (1, 0), "nobody waits for it");
        let ends = Fake::new(SERVICE_START_PENDING, &[SERVICE_STOPPED]);
        let why = starter().start_in(&ends).unwrap_err();
        assert!(why.contains("exit code 7"), "{why}");
        let stuck = Fake::new(SERVICE_START_PENDING, &[]);
        let why = starter().start_in(&stuck).unwrap_err();
        assert!(why.contains("timed out"), "{why}");
    }

    /// Windows' own service for calls between programs runs as long as Windows does.
    #[test]
    fn x_fr41_windows_says_the_state_of_a_service() {
        const ALWAYS: &str = "RpcSs";
        let comes = |mask, left| {
            let deadline = Instant::now() + left;
            wait_for_state(ALWAYS, mask, &Stop::new(), Some(deadline))
        };
        assert!(comes(SERVICE_NOTIFY_RUNNING, LONG));
        assert!(!comes(SERVICE_NOTIFY_STOPPED, Duration::from_millis(1)));
        let stop = Stop::new();
        stop.stop();
        assert!(!wait_for_state(ALWAYS, SERVICE_NOTIFY_STOPPED, &stop, None));
    }

    #[test]
    fn x_fr41_a_service_that_is_not_registered_is_refused_at_once() {
        let begun = Instant::now();
        let none = WindowsServiceStarter::new("DsxNoSuchService", "DSX", LONG);
        assert!(none.start().is_err() && none.start_again().is_err());
        assert!(begun.elapsed() < LONG);
    }
}
