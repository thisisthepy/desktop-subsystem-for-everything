//! Windows: a held file is of one process, so the service writes down which kernels it started, a line
//! for each: its number and its program.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::io;
use std::os::windows::ffi::OsStringExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus};
use std::sync::{Mutex, PoisonError};

use windows_sys::Win32::Foundation::{WAIT_OBJECT_0, WAIT_TIMEOUT};
use windows_sys::Win32::System::Threading::{
    OpenProcess, QueryFullProcessImageNameW, WaitForSingleObject, INFINITE,
    PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE,
};

use crate::layout;
use dsx_files::lock::Lock;

/// The program that `process` runs.
fn program_of(process: &OwnedHandle) -> Option<PathBuf> {
    let mut name = vec![0u16; 32 << 10];
    let mut length = name.len() as u32;
    // SAFETY: a live process, and room of the length given.
    let told = unsafe {
        QueryFullProcessImageNameW(process.as_raw_handle(), 0, name.as_mut_ptr(), &mut length)
    };
    (told != 0).then(|| OsString::from_wide(&name[..length as usize]).into())
}

/// Whether a kernel of a service that crashed still runs, or did until now with `wait`.
pub fn kernel_left(state: &Path, wait: bool) -> io::Result<bool> {
    let written = std::fs::read_to_string(layout::kernel_process(state)).unwrap_or_default();
    for line in written.lines() {
        if one_left(line, wait)? {
            return Ok(true);
        }
    }
    Ok(false)
}

fn one_left(line: &str, wait: bool) -> io::Result<bool> {
    let Some((id, program)) = line.split_once(' ') else {
        return Ok(false);
    };
    let Ok(id) = id.parse() else {
        return Ok(false);
    };
    let rights = PROCESS_SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION;
    // SAFETY: gives a handle of this process's own, or none.
    let process = unsafe { OpenProcess(rights, 0, id) };
    if process.is_null() {
        return Ok(false);
    }
    // SAFETY: just opened, and nobody else has it.
    let process = unsafe { OwnedHandle::from_raw_handle(process) };
    // Windows gives the number of a process that ended to another one.
    if program_of(&process).as_deref() != Some(Path::new(program)) {
        return Ok(false);
    }
    // SAFETY: a live handle that may be waited on.
    match unsafe { WaitForSingleObject(process.as_raw_handle(), if wait { INFINITE } else { 0 }) } {
        WAIT_OBJECT_0 => Ok(false),
        WAIT_TIMEOUT => Ok(true),
        _ => Err(io::Error::last_os_error()),
    }
}

/// The kernels that run, by the number of each one's process, with its program.
#[derive(Debug, Default)]
pub struct Kernels(Mutex<BTreeMap<u32, PathBuf>>);

impl Kernels {
    fn change(
        &self,
        state: &Path,
        change: impl FnOnce(&mut BTreeMap<u32, PathBuf>),
    ) -> io::Result<()> {
        let mut now = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        change(&mut now);
        let line = |(id, program): (&u32, &PathBuf)| format!("{id} {}\n", program.display());
        let text: String = now.iter().map(line).collect();
        std::fs::write(layout::kernel_process(state), text)
    }

    pub fn start(&self, _lock: &Lock, state: &Path, kernel: &mut Command) -> io::Result<Child> {
        let child = kernel.spawn()?;
        // SAFETY: the child's own handle, which is only looked at here.
        let process = std::mem::ManuallyDrop::new(unsafe {
            OwnedHandle::from_raw_handle(child.as_raw_handle())
        });
        if let Some(program) = program_of(&process) {
            self.change(state, |now| drop(now.insert(child.id(), program)))?;
        }
        Ok(child)
    }

    pub fn ended(&self, state: &Path, process: u32) {
        // A line of one that ended is told from another process by its program.
        if let Err(why) = self.change(state, |now| drop(now.remove(&process))) {
            eprintln!("dsl-hostd: which kernels run is not written down: {why}");
        }
    }
}

pub fn how_ended(status: ExitStatus) -> String {
    status.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Stdio;

    #[test]
    fn l_fr1_every_kernel_of_a_service_that_crashed_is_waited_for() {
        let state = std::env::temp_dir().join(format!("dsl-running-{}", std::process::id()));
        std::fs::create_dir_all(&state).unwrap();
        let lock = Lock::take(&layout::running(&state)).unwrap().unwrap();
        let kernels = Kernels::default();
        // Each lasts until its input ends.
        let start = || {
            let mut program = Command::new("findstr");
            program.arg("x").stdin(Stdio::piped());
            kernels.start(&lock, &state, &mut program).unwrap()
        };
        let end = |mut child: Child| {
            drop(child.stdin.take());
            child.wait().unwrap();
            child.id()
        };
        let (one, other) = (start(), start());
        kernels.ended(&state, end(one));
        assert!(kernel_left(&state, false).unwrap());
        end(other);
        // Nobody wrote its end down, as after a crash.
        assert!(!kernel_left(&state, false).unwrap());
        drop(lock);
        std::fs::remove_dir_all(state).unwrap();
    }
}
