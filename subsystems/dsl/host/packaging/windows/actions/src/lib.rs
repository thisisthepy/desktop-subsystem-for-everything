//! What DSL's setup does on Windows besides putting files in place. Windows Installer calls the
//! functions here from the package itself, as the system:
//!
//! - `StopDsl`, before a file is replaced or removed: every signed-in user's DSL shuts its
//!   distributions down and ends, and none starts until `GoOn`, or `ForgetDsl` after a removal ([`stopping`]).
//! - `SetFirewallRules`, `UndoFirewallRules` and `RemoveFirewallRules` ([`firewall`]).
//! - `FollowEnds`, `RestoreEnds` and `RemoveEnds`: what is started before a process of a distribution is ended
//!   ([`endings`]).
//! - `TurnVirtualizationOn`, for what the user agreed to ([`virtualization`]), and `SayRestart`,
//!   which has Windows Installer recommend a restart where one is needed.
//! - `RemoveUsersData`, on a removal: what DSL made in every user's profile but the
//!   distributions ([`profiles`]).
//!
//! What an action needs is in its `CustomActionData`, and what it says goes to the log of the
//! installation.
#![cfg(windows)]

pub mod endings;
pub mod firewall;
mod installer;
pub mod machine;
pub mod pinned;
pub mod profiles;
pub mod registry;
pub mod stopping;
pub mod virtualization;

use installer::act;

/// # Safety
///
/// Windows Installer calls it with its own handle, as every function below.
#[no_mangle]
pub unsafe extern "system" fn StopDsl(install: u32) -> u32 {
    act(install, |installer| {
        machine::hold()?;
        stopping::stop(&installer.folder(), installer)
    })
}

/// # Safety
///
/// As [`StopDsl`].
#[no_mangle]
pub unsafe extern "system" fn GoOn(install: u32) -> u32 {
    act(install, |_| Ok(machine::go_on()?))
}

/// The end of a removal, in the place of [`GoOn`].
///
/// # Safety
///
/// As [`StopDsl`].
#[no_mangle]
pub unsafe extern "system" fn ForgetDsl(install: u32) -> u32 {
    act(install, |_| Ok(machine::forget_all()?))
}

/// # Safety
///
/// As [`StopDsl`].
#[no_mangle]
pub unsafe extern "system" fn SetFirewallRules(install: u32) -> u32 {
    act(install, |installer| {
        let made = firewall::make(&installer.folder())?;
        installer.log(&format!("the firewall's rules: {made:?}"));
        Ok(())
    })
}

/// # Safety
///
/// As [`StopDsl`].
#[no_mangle]
pub unsafe extern "system" fn UndoFirewallRules(install: u32) -> u32 {
    act(install, |installer| {
        Ok(firewall::undo(&installer.folder())?)
    })
}

/// # Safety
///
/// As [`StopDsl`].
#[no_mangle]
pub unsafe extern "system" fn RemoveFirewallRules(install: u32) -> u32 {
    act(install, |installer| {
        Ok(firewall::remove(&installer.folder())?)
    })
}

/// # Safety
///
/// As [`StopDsl`].
#[no_mangle]
pub unsafe extern "system" fn FollowEnds(install: u32) -> u32 {
    act(install, |installer| {
        let data = installer.property("CustomActionData");
        let (folder, trusted) = endings::read(&data);
        let kept = endings::follow(folder, trusted == "1")?;
        installer.log(&format!(
            "what is started before a process is ended: {kept:?}"
        ));
        Ok(())
    })
}

/// The rollback of [`FollowEnds`] and of [`RemoveEnds`].
///
/// # Safety
///
/// As [`StopDsl`].
#[no_mangle]
pub unsafe extern "system" fn RestoreEnds(install: u32) -> u32 {
    act(install, |installer| {
        let data = installer.property("CustomActionData");
        let (folder, before) = endings::read(&data);
        endings::restore(folder, before)?;
        Ok(())
    })
}

/// # Safety
///
/// As [`StopDsl`].
#[no_mangle]
pub unsafe extern "system" fn RemoveEnds(install: u32) -> u32 {
    act(install, |installer| {
        Ok(endings::remove(&installer.folder())?)
    })
}

/// # Safety
///
/// As [`StopDsl`].
#[no_mangle]
pub unsafe extern "system" fn TurnVirtualizationOn(install: u32) -> u32 {
    act(install, |installer| {
        let asked = installer.property("CustomActionData");
        let restart = virtualization::turn_on(&asked, &mut |line| installer.log(line))?;
        if restart {
            machine::needs_restart()?;
        }
        Ok(())
    })
}

/// Run at once after the installation, and not as the system: it only reads what
/// [`TurnVirtualizationOn`] left.
///
/// # Safety
///
/// As [`StopDsl`].
#[no_mangle]
pub unsafe extern "system" fn SayRestart(install: u32) -> u32 {
    act(install, |installer| {
        if machine::is_restart_needed() {
            installer.restart_at_end()?;
        }
        Ok(())
    })
}

/// # Safety
///
/// As [`StopDsl`].
#[no_mangle]
pub unsafe extern "system" fn RemoveUsersData(install: u32) -> u32 {
    act(install, |installer| {
        for why in profiles::remove_every_users_data() {
            installer.log(&why);
        }
        Ok(())
    })
}
