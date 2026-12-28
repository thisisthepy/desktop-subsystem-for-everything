//! The installation that calls (`dsx_setup::installer`), and the user behind it.

use dsx_setup::installer::Over;
use windows_sys::Win32::System::ApplicationInstallationAndServicing::{
    INSTALLMESSAGE_USER, MSIHANDLE,
};

use crate::stopping::{Answer, Asks};

pub use dsx_setup::installer::Installer;

/// The buttons of a question, and the answers, as Windows' message boxes number them.
const YES_NO_CANCEL: i32 = 3;
const CANCEL: i32 = 2;
const YES: i32 = 6;
const NO: i32 = 7;

/// Runs an action of DSL's package, and gives what Windows Installer takes for how it went.
pub fn act(install: MSIHANDLE, action: impl FnOnce(&Installer) -> Result<(), Over>) -> u32 {
    dsx_setup::installer::act("DSL", install, action)
}

impl Asks for Installer {
    fn ask(&self, question: &str) -> Answer {
        match self.say(INSTALLMESSAGE_USER | YES_NO_CANCEL, question) {
            YES => Answer::End,
            NO => Answer::Wait,
            CANCEL => Answer::Cancel,
            // Nobody is there to answer.
            _ => Answer::End,
        }
    }

    fn log(&self, line: &str) {
        Installer::log(self, line);
    }
}
