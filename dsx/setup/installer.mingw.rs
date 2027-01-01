//! The installation that calls an action of a subsystem's package: what it was told, and its log. Windows
//! Installer calls the action from the package itself, as the system.

use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::PathBuf;

use windows_sys::Win32::Foundation::{ERROR_INSTALL_FAILURE, ERROR_INSTALL_USEREXIT};
use windows_sys::Win32::System::ApplicationInstallationAndServicing::{
    MsiCloseHandle, MsiCreateRecord, MsiGetPropertyW, MsiProcessMessage, MsiRecordSetStringW,
    MsiSetMode, INSTALLMESSAGE_INFO, MSIHANDLE, MSIRUNMODE_REBOOTATEND,
};

/// Why an action ends without having done its work.
#[derive(Debug, PartialEq, Eq)]
pub enum Over {
    Cancelled,
    Failed(String),
}

impl From<String> for Over {
    fn from(why: String) -> Over {
        Over::Failed(why)
    }
}

pub struct Installer {
    install: MSIHANDLE,
    /// Whose package it is, for the log.
    of: &'static str,
}

/// Runs an action of the package of the subsystem `of`, and gives what Windows Installer takes for how it
/// went. A failure is in the log; whether it ends the installation is the package's to say.
pub fn act(
    of: &'static str,
    install: MSIHANDLE,
    action: impl FnOnce(&Installer) -> Result<(), Over>,
) -> u32 {
    let installer = Installer { install, of };
    // A panic must not go into Windows Installer's own code.
    match catch_unwind(AssertUnwindSafe(|| action(&installer))) {
        Ok(Ok(())) => 0,
        Ok(Err(Over::Cancelled)) => ERROR_INSTALL_USEREXIT,
        Ok(Err(Over::Failed(why))) => {
            installer.log(&why);
            ERROR_INSTALL_FAILURE
        }
        Err(_) => {
            installer.log("the action of the setup panicked");
            ERROR_INSTALL_FAILURE
        }
    }
}

impl Installer {
    pub fn property(&self, name: &str) -> String {
        let name = wide(name);
        let mut length = 0;
        let mut empty = [0u16];
        // SAFETY: NUL-terminated text; with no room the call only says the length.
        unsafe { MsiGetPropertyW(self.install, name.as_ptr(), empty.as_mut_ptr(), &mut length) };
        length += 1;
        let mut text = vec![0u16; length as usize];
        // SAFETY: room of the length given.
        let read =
            unsafe { MsiGetPropertyW(self.install, name.as_ptr(), text.as_mut_ptr(), &mut length) };
        match read {
            0 => String::from_utf16_lossy(&text[..length as usize]),
            _ => String::new(),
        }
    }

    /// The folder that the package gives an action, which it names with a backslash at its end.
    pub fn folder(&self) -> PathBuf {
        let named = self.property("CustomActionData");
        PathBuf::from(named.trim_end_matches(['\\', '/']))
    }

    /// Says `text` to the installation, and gives its answer. `kind` is one of Windows Installer's kinds of
    /// messages.
    pub fn say(&self, kind: i32, text: &str) -> i32 {
        // Field 1 through a format, since field 0 reads brackets in the text as its own.
        let (format, text) = (wide("[1]"), wide(text));
        // SAFETY: a record of this function's, with NUL-terminated text, closed once.
        unsafe {
            let record = MsiCreateRecord(1);
            MsiRecordSetStringW(record, 0, format.as_ptr());
            MsiRecordSetStringW(record, 1, text.as_ptr());
            let answer = MsiProcessMessage(self.install, kind, record);
            MsiCloseHandle(record);
            answer
        }
    }

    pub fn log(&self, line: &str) {
        self.say(INSTALLMESSAGE_INFO, &format!("{}: {line}", self.of));
    }

    /// The installation ends by recommending a restart.
    pub fn restart_at_end(&self) -> Result<(), String> {
        // SAFETY: the handle of the installation that calls.
        match unsafe { MsiSetMode(self.install, MSIRUNMODE_REBOOTATEND, 1) } {
            0 => Ok(()),
            status => Err(format!(
                "Windows Installer takes no restart: {}",
                std::io::Error::from_raw_os_error(status as i32)
            )),
        }
    }
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}
