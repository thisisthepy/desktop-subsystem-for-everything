//! The programs that run from the folder a subsystem is installed in, which a setup has to end before it
//! replaces or removes them.

use std::ffi::OsString;
use std::os::windows::ffi::OsStringExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use dsx_base::user::OwnedHandle;
use windows_sys::Win32::Foundation::{HANDLE, INVALID_HANDLE_VALUE, WAIT_OBJECT_0};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
};
use windows_sys::Win32::System::Threading::{
    OpenProcess, QueryFullProcessImageNameW, TerminateProcess, WaitForSingleObject,
    PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE, PROCESS_TERMINATE,
};

/// How long a program may take to be gone once it was ended.
pub const GONE: Duration = Duration::from_secs(10);

pub struct Program {
    pub id: u32,
    pub image: PathBuf,
    pub process: OwnedHandle,
}

impl Program {
    /// Whether its file has one of these names.
    pub fn is(&self, names: &[&str]) -> bool {
        let own = self.image.file_name().unwrap_or_default().to_string_lossy();
        names.iter().any(|name| own.eq_ignore_ascii_case(name))
    }

    pub fn ended_within(&self, limit: Duration) -> bool {
        // A process handle is signalled by the end of its process.
        // SAFETY: an open handle with the right to wait on it.
        let waited = unsafe { WaitForSingleObject(self.process.0, limit.as_millis() as u32) };
        waited == WAIT_OBJECT_0
    }

    pub fn end(&self) -> bool {
        // SAFETY: an open handle with the right to end it. One that is ending already refuses.
        unsafe { TerminateProcess(self.process.0, 1) };
        self.ended_within(GONE)
    }
}

/// Whether `image` is a program in `folder` or below it, as Windows compares names.
pub fn is_from(folder: &Path, image: &Path) -> bool {
    let plain = |path: &Path| {
        let text = path.to_string_lossy().replace('/', r"\").to_lowercase();
        text.trim_end_matches('\\').to_owned()
    };
    let (folder, image) = (plain(folder), plain(image));
    !folder.is_empty()
        && image
            .strip_prefix(&folder)
            .is_some_and(|rest| rest.starts_with('\\'))
}

/// Calls `each` with the number of every process there is and the name of its program's file.
fn all(mut each: impl FnMut(u32, &str)) -> Result<(), String> {
    let failed = || {
        format!(
            "listing the programs that run: {}",
            std::io::Error::last_os_error()
        )
    };
    // SAFETY: a snapshot of every process, owned below.
    let list = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
    if list == INVALID_HANDLE_VALUE {
        return Err(failed());
    }
    let list = OwnedHandle(list);
    let mut entry = PROCESSENTRY32W {
        dwSize: size_of::<PROCESSENTRY32W>() as u32,
        ..Default::default()
    };
    // SAFETY: the snapshot above, and an entry with its size.
    let mut more = unsafe { Process32FirstW(list.0, &mut entry) } != 0;
    while more {
        let name = &entry.szExeFile;
        let length = name.iter().position(|unit| *unit == 0);
        let name = String::from_utf16_lossy(&name[..length.unwrap_or(name.len())]);
        each(entry.th32ProcessID, &name);
        // SAFETY: as above.
        more = unsafe { Process32NextW(list.0, &mut entry) } != 0;
    }
    Ok(())
}

/// How many processes run a program whose file is called `name`, whoever started them. A user is told of
/// another one's processes by their names alone.
pub fn count(name: &str) -> Result<usize, String> {
    let mut found = 0;
    all(|_, own| found += usize::from(own.eq_ignore_ascii_case(name)))?;
    Ok(found)
}

/// The programs that run from `folder` or below it, whoever started them.
pub fn running_from(folder: &Path) -> Result<Vec<Program>, String> {
    let mut found = Vec::new();
    all(|id, _| {
        let rights = PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE | PROCESS_TERMINATE;
        // SAFETY: gives a handle of this process's own, or none.
        let process = unsafe { OpenProcess(rights, 0, id) };
        if process.is_null() {
            return;
        }
        let process = OwnedHandle(process);
        if id == std::process::id() {
            return;
        }
        if let Some(image) = image_of(process.0).filter(|image| is_from(folder, image)) {
            found.push(Program { id, image, process });
        }
    })?;
    Ok(found)
}

/// Ends every program that runs from `folder`, for a subsystem whose programs have nothing to be asked for
/// first. One that was started meanwhile is ended too. Gives those that could not be ended.
pub fn end_all_from(folder: &Path) -> Result<Vec<PathBuf>, String> {
    loop {
        let running = running_from(folder)?;
        if running.is_empty() {
            return Ok(Vec::new());
        }
        let left = running.iter().filter(|program| !program.end());
        let left: Vec<PathBuf> = left.map(|program| program.image.clone()).collect();
        if !left.is_empty() {
            return Ok(left);
        }
    }
}

fn image_of(process: HANDLE) -> Option<PathBuf> {
    let mut name = vec![0u16; 32 << 10];
    let mut length = name.len() as u32;
    // SAFETY: a live process, and room of the length given.
    let told = unsafe { QueryFullProcessImageNameW(process, 0, name.as_mut_ptr(), &mut length) };
    (told != 0).then(|| OsString::from_wide(&name[..length as usize]).into())
}
