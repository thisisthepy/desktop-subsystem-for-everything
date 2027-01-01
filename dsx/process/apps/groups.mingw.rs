//! What an app's window and processes are children of, so that Windows' task manager shows one row
//! for the app: it puts a process with its parent when both have one name.
//!
//! - The parent (`group.rs`, under the app's name) is there from the first process of the app, or
//!   the first window of it that the window manager opens, until the last of them ends. An app that
//!   does not run has none.
//! - Its input is a pipe whose other end is here, and it ends when that is closed: with the last of
//!   the app's, or with the service, however the service ends. It is no part of the kernel's
//!   process, whose crash ends the app's processes; the windows then close, and the parent goes
//!   with the last of them.
//! - The user may end it alone. Those below it go on, still in one row, and the next one to start
//!   has a new parent: the app has two rows until those of the earlier one ended.
//! - The parent is nobody's child. Task Manager has everything that comes from a service in the
//!   service's row, so below the service every app would be in one row with it and the kernel.
//! - A window the user opened while nothing of the app ran began before there was a parent. The
//!   parent then becomes a child of that window, which Windows shows in one row just the same.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::c_void;
use std::fs::File;
use std::io;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use dsx_process::above::Above;
use dsx_process::child::Child;
use dsx_process::contain::Container;
use windows_sys::Win32::Foundation::HANDLE;
use windows_sys::Win32::System::Threading::{
    OpenProcess, RegisterWaitForSingleObject, UnregisterWaitEx, INFINITE,
    PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE, WT_EXECUTEONLYONCE,
};

/// Opens the container that the user's guest runs in, and with it its apps' parents.
pub type OpenContainer = dyn Fn() -> io::Result<Container> + Send + Sync;

/// The parent of an app's processes.
struct Parent {
    process: Child,
    /// What it runs, which an app has another of once it is renamed.
    program: PathBuf,
    /// It ends once this is closed.
    _input: File,
}

/// The process of an app's windows, heard when it ends.
struct Window {
    process: OwnedHandle,
    id: u32,
    /// What Windows' thread pool waits by, let go of as it is heard.
    wait: usize,
}

/// The processes of one app.
#[derive(Default)]
struct Group {
    parent: Option<Parent>,
    /// The answers to the kernel that its processes still run by.
    guests: BTreeSet<u64>,
    windows: BTreeMap<u64, Window>,
    /// The windows that are about to have a process.
    opening: usize,
}

impl Group {
    fn is_over(&self) -> bool {
        self.guests.is_empty() && self.windows.is_empty() && self.opening == 0
    }

    /// The parent, while it runs.
    fn parent(&mut self) -> Option<&Parent> {
        let parent = self.parent.as_mut()?;
        matches!(parent.process.try_wait(), Ok(None)).then_some(&*parent)
    }
}

#[derive(Default)]
struct State {
    groups: BTreeMap<String, Group>,
    /// The last number given to an answer or a window.
    number: u64,
    /// The container, while there is a group.
    container: Option<Container>,
    /// Nobody starts anything here any more.
    over: bool,
}

impl State {
    /// Lets go of the group of `package` when nobody is in it.
    fn tidy(&mut self, package: &str) {
        if self.groups.get(package).is_some_and(Group::is_over) {
            self.groups.remove(package);
        }
        if self.groups.is_empty() {
            self.container = None;
        }
    }
}

struct Shared {
    open: Box<OpenContainer>,
    state: Mutex<State>,
}

impl Shared {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// `change` is of the group of `package`, which goes with its last member.
    fn change(&self, package: &str, change: impl FnOnce(&mut Group)) {
        let mut state = self.state();
        if let Some(group) = state.groups.get_mut(package) {
            change(group);
        }
        state.tidy(package);
    }
}

/// The groups of one user's apps. The parents end with this.
pub struct Groups(Arc<Shared>);

/// Keeps the parent of an app whose window is about to have a process.
pub struct Opening {
    shared: Arc<Shared>,
    package: String,
}

impl Drop for Opening {
    fn drop(&mut self) {
        (self.shared).change(&self.package, |group| group.opening -= 1);
    }
}

/// What a process is started under: the parent's number, or why there is none.
pub type Under = Result<u32, String>;

impl Groups {
    pub fn new(open: Box<OpenContainer>) -> Self {
        Self(Arc::new(Shared {
            open,
            state: Mutex::default(),
        }))
    }

    /// The first of some processes of `package` starts. Returns the number that says that all of
    /// them ended ([`Self::guest_ended`]), and what they start under, which runs `program`.
    pub fn guest(&self, package: &str, program: &Path) -> (u64, Under) {
        let mut state = self.0.state();
        state.number += 1;
        let number = state.number;
        let group = state.groups.entry(package.to_owned()).or_default();
        group.guests.insert(number);
        (number, self.parent(&mut state, package, program))
    }

    /// Every process of the answer `number` ended.
    pub fn guest_ended(&self, number: u64) {
        let package = {
            let state = self.0.state();
            let of = |(_, group): &(&String, &Group)| group.guests.contains(&number);
            let found = state.groups.iter().find(of);
            found.map(|(package, _)| package.clone())
        };
        if let Some(package) = package {
            self.0.change(&package, |group| {
                group.guests.remove(&number);
            });
        }
    }

    /// The guest's kernel is gone, and every process of every app with it.
    pub fn guests_gone(&self) {
        let packages: Vec<String> = self.0.state().groups.keys().cloned().collect();
        for package in packages {
            self.0.change(&package, |group| group.guests.clear());
        }
    }

    /// The window manager starts a process for the windows of `package`. What it starts under, which
    /// runs `program`, is there until the [`Opening`] is dropped, and from then on while the app has
    /// a process.
    pub fn window_opens(&self, package: &str, program: &Path) -> (Opening, Under) {
        let mut state = self.0.state();
        let group = state.groups.entry(package.to_owned()).or_default();
        group.opening += 1;
        let opening = Opening {
            shared: Arc::clone(&self.0),
            package: package.to_owned(),
        };
        (opening, self.parent(&mut state, package, program))
    }

    /// The process `id`, one of the user `sid`'s, is the one of the windows of `package`. Returns
    /// whether it is shown with the app's others: `false` when those run under a parent that it is
    /// no child of. It is then none of the group's.
    pub fn window_runs(&self, package: &str, id: u32, sid: &str) -> Result<bool, String> {
        // SAFETY: a plain call, and the handle is this function's.
        let process = unsafe {
            let rights = PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE;
            let process = OpenProcess(rights, 0, id);
            if process.is_null() {
                let why = io::Error::last_os_error();
                return Err(format!("the process {id} cannot be opened: {why}"));
            }
            OwnedHandle::from_raw_handle(process.cast())
        };
        // The handle keeps the number this process's.
        match dsx_base::user::process_user_sid(id) {
            Ok(user) if user == sid => {}
            Ok(_) => return Err(format!("the process {id} is another user's")),
            Err(why) => return Err(format!("the user of the process {id}: {why}")),
        }
        let mut state = self.0.state();
        if state.over {
            return Err("the service is ending".into());
        }
        if let Some(group) = state.groups.get_mut(package) {
            if group.windows.values().any(|window| window.id == id) {
                return Ok(true);
            }
            if let Some(parent) = group.parent() {
                let over = Above::open(parent.process.id()).and_then(|above| above.is_above(id));
                if !over.map_err(|why| format!("the parent of the process {id}: {why}"))? {
                    return Ok(false);
                }
            }
        }
        state.number += 1;
        let number = state.number;
        // Whoever hears takes the lock that is held here, so it finds the window.
        let heard = Box::into_raw(Box::new(Heard {
            shared: Arc::clone(&self.0),
            package: package.to_owned(),
            number,
        }));
        let mut wait: HANDLE = std::ptr::null_mut();
        // SAFETY: the process stays open until the wait is let go of, and the context is the
        // function's to free, which is called once.
        let waits = unsafe {
            RegisterWaitForSingleObject(
                &mut wait,
                process.as_raw_handle().cast(),
                Some(ended),
                heard.cast(),
                INFINITE,
                WT_EXECUTEONLYONCE,
            )
        };
        if waits == 0 {
            let why = io::Error::last_os_error();
            // SAFETY: nothing else has the context.
            drop(unsafe { Box::from_raw(heard) });
            return Err(format!("the end of the process {id} is not heard: {why}"));
        }
        let wait = wait as usize;
        let group = state.groups.entry(package.to_owned()).or_default();
        group.windows.insert(number, Window { process, id, wait });
        Ok(true)
    }

    /// The parent of the processes of `package`, made where none runs `program`. The app's group is
    /// there.
    fn parent(&self, state: &mut State, package: &str, program: &Path) -> Under {
        let State {
            groups,
            container,
            over,
            ..
        } = state;
        let group = groups.get_mut(package).ok_or("the app has no processes")?;
        if *over {
            return Err("the service is ending".into());
        }
        if let Some(parent) = group.parent().filter(|parent| parent.program == program) {
            return Ok(parent.process.id());
        }
        let container = match container {
            Some(container) => container,
            none => none.insert(
                (self.0.open)().map_err(|why| format!("the container of the app's: {why}"))?,
            ),
        };
        let window = (group.windows.values()).find_map(|window| {
            let window = Above::open(window.id).ok()?;
            window.runs().then_some(window)
        });
        // Below this service it would be in the service's row, with every other app.
        let started = match &window {
            // The window may end just now, which is no reason to have no parent.
            Some(window) => (container.start_above(program, Some(window)))
                .or_else(|_| container.start_below_nobody(program)),
            None => container.start_below_nobody(program),
        };
        let (process, input) =
            started.map_err(|why| format!("{} does not start: {why}", program.display()))?;
        let id = process.id();
        // An earlier one ends here: nobody new is put under it.
        group.parent = Some(Parent {
            process,
            program: program.to_path_buf(),
            _input: input,
        });
        Ok(id)
    }
}

impl Drop for Groups {
    fn drop(&mut self) {
        let mut state = self.0.state();
        state.over = true;
        for group in state.groups.values_mut() {
            group.parent = None;
        }
    }
}

/// Starts `program`, which has an app's windows, with `arguments` as a child of the process `parent`. Without
/// one, or where it ended meanwhile, the window is shown by itself, which `note` is told.
pub fn start_window(
    program: &Path,
    arguments: &[&str],
    parent: Result<u32, &str>,
    note: &dyn Fn(String),
) -> Result<Child, String> {
    let below = parent.map_err(str::to_owned).and_then(|parent| {
        let above = Above::open(parent).map_err(|why| why.to_string())?;
        (above.start(program, arguments)).map_err(|why| why.to_string())
    });
    below.or_else(|why| {
        note(format!(
            "{} is no child of its app's process: {why}",
            program.display()
        ));
        start_alone(program, arguments)
    })
}

/// Runs `program` with `arguments`.
pub fn start_alone(program: &Path, arguments: &[&str]) -> Result<Child, String> {
    // Started by a program, not by the user, so the pointer does not turn busy while it starts:
    // the app's window shows once it is ready.
    Child::in_background(program, arguments)
        .map_err(|why| format!("could not run {}: {why}", program.display()))
}

/// What is told of the end of a window's process.
struct Heard {
    shared: Arc<Shared>,
    package: String,
    number: u64,
}

unsafe extern "system" fn ended(heard: *mut c_void, _timed_out: bool) {
    // SAFETY: the box that was given with this function, which is called once.
    let heard = unsafe { Box::from_raw(heard.cast::<Heard>()) };
    heard.shared.change(&heard.package, |group| {
        if let Some(window) = group.windows.remove(&heard.number) {
            // SAFETY: this window's own wait, whose function runs now, so nobody waits for it here.
            unsafe { UnregisterWaitEx(window.wait as HANDLE, std::ptr::null_mut()) };
            drop(window.process);
        }
    });
}
