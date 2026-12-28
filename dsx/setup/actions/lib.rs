//! What the package of a subsystem without a service of its own does on Windows besides putting files in place
//! (`package.mingw/package.wxs`). Windows Installer calls the functions here from the package itself, as the
//! system.
#![cfg(windows)]

use dsx_setup::{installer::act, running};

/// Ends every program that runs from the subsystem's folder, before a file there is replaced or removed. The
/// folder is in the action's `CustomActionData`. A program that stays keeps its file until the computer
/// starts again, which Windows Installer says.
///
/// # Safety
///
/// Windows Installer calls it with its own handle.
#[no_mangle]
pub unsafe extern "system" fn StopPrograms(install: u32) -> u32 {
    act("DSX", install, |installer| {
        for left in running::end_all_from(&installer.folder())? {
            installer.log(&format!("{} could not be ended", left.display()));
        }
        Ok(())
    })
}
