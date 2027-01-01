//! What is where, on every host.
//!
//! What a user has is in the folder of that user's state ([`crate::places::state`]):
//!
//! ```text
//! installed                          the installed distributions, one id per line
//! running                            held by the user's service while it runs
//! starting                           held by the program that starts that service
//! kernel                             the kernel's process of that service (Windows)
//! ended                              why the service last ended
//! dsl.log                            what the service and the guest said since the last start
//! dsl.log.1                          and what they said the time before, such as of a crash
//! run/                               where the service is reached (Linux and macOS)
//! changing                           held by a command that installs, moves or removes
//! installing/<id>/                   a distribution that is being installed
//! updating                           held by a command that updates DSL
//! update/                            the setup file of a newer DSL
//! maintenance                        the day on which the host has unused features go, when there is one
//! update.log                         what DSL's setup said of the last update (Windows)
//! distros/<id>/system/system.erofs   a distribution's user space as its publisher made it
//! distros/<id>/files/names.img       the names, owners and modes of all that changed (ext4)
//! distros/<id>/files/contents/       what each of those files holds, a file of the host for each
//! distros/<id>/data/data.img         both of these in one, from an earlier DSL
//! distros/<id>/limit                 the most its files may take of the host, when there is a most
//! distros/<id>/settings              which folders and drives of the host it sees
//! distros/<id>/options               its other settings that the user chose
//! distros/<id>/first-values          what its own `/etc/wsl.conf` said when it last started
//! distros/<id>/desktops               the desktops that are packages of it, one id per line
//! distros/<id>+<desktop>/            the same of a desktop with a file system of its own, except for the
//!                                    settings, which are the distribution's
//! distros/<id>/features-after        after how many days what nobody uses of its system goes
//! distros/<id>/imported              there when it came with users of its own
//! distros/<id>/publisher             what its publisher says of its first user and its profile in the terminal
//! distros/<id>/icon.ico              and its picture there
//! distros/<id>/asking                held by the window that asks for its default user
//! distros/<id>/ports                 which of its ports the user changed
//! distros/<id>.place                 where all of that is instead, when the user chose another folder,
//!                                    and what is being done to it
//! ```
//!
//! What DSL ships is one copy for every user of the computer, beside its programs:
//!
//! ```text
//! vmlinux                            DSL's kernel image
//! dsl-first-files.cpio               the guest's first files, dsl-init as /init
//! ```

use std::io;
use std::path::{Path, PathBuf};

use crate::kernel::{NAMES_FILE, SYSTEM_FILE};
use crate::place;
use crate::systems::kernel_of;

/// The folders of the publisher's files and of what changed, in a distribution's own.
pub const SYSTEM: &str = "system";
pub const FILES: &str = "files";
/// Where an earlier DSL kept what changed.
pub const OLD_DATA: &str = "data";

/// All that DSL keeps in a distribution's folder, which may be one that the user chose.
pub const OF_A_DISTRIBUTION: [&str; 15] = [
    SYSTEM,
    FILES,
    OLD_DATA,
    "limit",
    "settings",
    "ports",
    "options",
    "first-values",
    "features-after",
    "desktops",
    IMPORTED,
    "asking",
    GUIDED,
    PUBLISHER,
    ICON,
];

/// What a distribution's publisher says of it, and its icon ([`crate::publisher`]).
pub const PUBLISHER: &str = "publisher";
pub const ICON: &str = "icon.ico";

/// There in the folder of a distribution that came with users of its own.
pub const IMPORTED: &str = "imported";

/// There in the folder of a distribution, or of the state, once its first settings were gone through or left
/// for later.
pub const GUIDED: &str = "guided";

/// The end of the name of the file that says where a distribution is.
pub const PLACE: &str = ".place";

/// Makes `folder` and those it is in, unless they are there. One that is there and that this
/// user may not look into is told as that.
pub fn make_folder(folder: &Path) -> io::Result<()> {
    std::fs::create_dir_all(folder).map_err(|why| match why.kind() {
        // What keeps this user from seeing that it is a folder, if it is one.
        io::ErrorKind::AlreadyExists => std::fs::metadata(folder).err().unwrap_or(why),
        _ => why,
    })
}

pub fn installed(state: &Path) -> PathBuf {
    state.join("installed")
}

/// Held by the user's service while it runs.
pub fn running(state: &Path) -> PathBuf {
    state.join("running")
}

/// Held by the program that starts that service.
pub fn starting(state: &Path) -> PathBuf {
    state.join("starting")
}

/// Which processes of the host are the service's kernels.
pub fn kernel_process(state: &Path) -> PathBuf {
    state.join("kernel")
}

/// Why the service last ended.
pub fn ended(state: &Path) -> PathBuf {
    state.join("ended")
}

/// The service as macOS's launchd reads it, while it is started.
pub fn service_job(state: &Path) -> PathBuf {
    state.join("dsl-hostd.plist")
}

/// Held by a command that installs or removes a distribution.
pub fn changing(state: &Path) -> PathBuf {
    state.join("changing")
}

/// Where a distribution is made before it is installed.
pub fn installing(state: &Path, id: &str) -> PathBuf {
    state.join("installing").join(id)
}

/// Held by a command that updates DSL.
pub fn updating(state: &Path) -> PathBuf {
    state.join("updating")
}

/// The setup file of a newer DSL.
pub fn update(state: &Path) -> PathBuf {
    state.join("update")
}

/// What DSL's setup said of the last update.
pub fn update_log(state: &Path) -> PathBuf {
    state.join("update.log")
}

/// The folder of every distribution.
pub fn distributions(state: &Path) -> PathBuf {
    state.join("distros")
}

/// The folder of all that is a distribution's, wherever the user has it.
pub fn distribution(state: &Path, id: &str) -> PathBuf {
    place::of(state, id)
}

/// Where that folder is when the user chose none.
pub fn own_place(state: &Path, id: &str) -> PathBuf {
    distributions(state).join(id)
}

/// The file that says where it is when the user did ([`crate::place`]).
pub fn place(state: &Path, id: &str) -> PathBuf {
    distributions(state).join(format!("{id}{PLACE}"))
}

/// The most that a distribution's files may take, in bytes ([`crate::limit`]).
pub fn limit(state: &Path, id: &str) -> PathBuf {
    distribution(state, id).join("limit")
}

/// The folder the kernel reads a distribution's user space from.
pub fn system(state: &Path, id: &str) -> PathBuf {
    distribution(state, id).join(SYSTEM)
}

pub fn system_disk(state: &Path, id: &str) -> PathBuf {
    system(state, id).join(SYSTEM_FILE)
}

/// The folder the kernel writes the user's files in ([`crate::data_files`]).
pub fn data(state: &Path, id: &str) -> PathBuf {
    distribution(state, id).join(FILES)
}

/// The folder of a distribution's old disk.
pub fn old_data(state: &Path, id: &str) -> PathBuf {
    distribution(state, id).join(OLD_DATA)
}

pub fn names(state: &Path, id: &str) -> PathBuf {
    data(state, id).join(NAMES_FILE)
}

pub fn kernel_image(programs: &Path) -> PathBuf {
    programs.join("vmlinux")
}

pub fn first_files(programs: &Path) -> PathBuf {
    programs.join("dsl-first-files.cpio")
}

/// What the guest said on its console and the service said of errors, since DSL last started.
pub fn log(state: &Path) -> PathBuf {
    state.join("dsl.log")
}

/// The same of the start before that.
pub fn log_before(state: &Path) -> PathBuf {
    state.join("dsl.log.1")
}

/// What the programs that have the apps' windows said, since the first of them last started.
pub fn windows_log(state: &Path) -> PathBuf {
    state.join("windows.log")
}

/// Where the apps' windows were left, for the next time.
pub fn app_windows(state: &Path) -> PathBuf {
    state.join("app-windows")
}

/// Which folders of the host a distribution sees, and every desktop of it: gone with it.
pub fn settings(state: &Path, id: &str) -> PathBuf {
    distribution(state, kernel_of(id)).join("settings")
}

/// The desktops of that distribution that are packages of it ([`crate::desktops`]).
pub fn desktops(state: &Path, id: &str) -> PathBuf {
    distribution(state, id).join("desktops")
}

/// The distribution the user made the default one, by its id.
pub fn default_distribution(state: &Path) -> PathBuf {
    state.join("default")
}

/// The other settings that the user chose for that distribution.
pub fn options(state: &Path, id: &str) -> PathBuf {
    distribution(state, id).join("options")
}

/// After how many days what nobody uses of its system goes, when the user chose that.
pub fn features_after(state: &Path, id: &str) -> PathBuf {
    distribution(state, id).join("features-after")
}

/// On which day the host's own maintenance runs DSL's.
pub fn maintenance(state: &Path) -> PathBuf {
    state.join("maintenance")
}

/// What the distribution's own `/etc/wsl.conf` said when it last started.
pub fn first_values(state: &Path, id: &str) -> PathBuf {
    distribution(state, id).join("first-values")
}

/// There for a distribution that was imported with the users it has.
pub fn imported(state: &Path, id: &str) -> PathBuf {
    distribution(state, id).join(IMPORTED)
}

/// What the publisher of that distribution says of it, and its icon ([`crate::publisher`]).
pub fn publisher(state: &Path, id: &str) -> PathBuf {
    distribution(state, id).join(PUBLISHER)
}

pub fn icon(state: &Path, id: &str) -> PathBuf {
    distribution(state, id).join(ICON)
}

/// Whether the first settings of that distribution, or of DSL itself, were gone through ([`GUIDED`]).
pub fn guided(state: &Path, id: Option<&str>) -> PathBuf {
    match id {
        Some(id) => distribution(state, id).join(GUIDED),
        None => state.join(GUIDED),
    }
}

/// Held by the window that asks for that distribution's default user.
pub fn asking(state: &Path, id: &str) -> PathBuf {
    distribution(state, id).join("asking")
}

/// What the user chose for that distribution's ports at the host's localhost.
pub fn ports(state: &Path, id: &str) -> PathBuf {
    distribution(state, id).join("ports")
}

/// macOS: the profiles of the distributions for the Terminal app, which has no folder of its own for them.
pub fn terminal_profiles(state: &Path) -> PathBuf {
    state.join("terminal")
}

/// The apps' icons, and which entries of the host's start menu are DSL's.
pub fn apps(state: &Path) -> PathBuf {
    state.join("apps")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A new empty folder for a test.
    fn scratch(name: &str) -> PathBuf {
        let name = format!("dsl-layout-{name}-{}", std::process::id());
        let folder = std::env::temp_dir().join(name);
        std::fs::create_dir_all(&folder).unwrap();
        folder
    }

    #[test]
    fn x_nfr5_a_folder_is_made_once_and_a_file_in_its_place_is_told() {
        let scratch = scratch("file");
        let folder = scratch.join("one").join("two");
        make_folder(&folder).unwrap();
        make_folder(&folder).unwrap();
        assert!(folder.is_dir());
        let file = scratch.join("file");
        std::fs::write(&file, "").unwrap();
        let why = make_folder(&file).unwrap_err();
        assert_eq!(why.kind(), io::ErrorKind::AlreadyExists);
        std::fs::remove_dir_all(&scratch).unwrap();
    }

    /// Does `what` with this thread's use of an administrator's right to read and write every
    /// file, whatever its rules say, switched off. A user without that right loses nothing.
    #[cfg(windows)]
    fn held_to_the_rules<T>(what: impl FnOnce() -> T) -> T {
        use windows_sys::Win32::Foundation::{CloseHandle, LUID};
        use windows_sys::Win32::Security::{
            AdjustTokenPrivileges, ImpersonateSelf, LookupPrivilegeValueW, RevertToSelf,
            SecurityImpersonation, LUID_AND_ATTRIBUTES, SE_BACKUP_NAME, SE_RESTORE_NAME,
            TOKEN_ADJUST_PRIVILEGES, TOKEN_PRIVILEGES,
        };
        use windows_sys::Win32::System::Threading::{GetCurrentThread, OpenThreadToken};

        // SAFETY: plain calls on this thread's own token, which is closed once. The thread is the
        // process's user again after `what`.
        unsafe {
            assert_ne!(ImpersonateSelf(SecurityImpersonation), 0);
            let mut token = std::ptr::null_mut();
            let opened =
                OpenThreadToken(GetCurrentThread(), TOKEN_ADJUST_PRIVILEGES, 1, &mut token);
            assert_ne!(opened, 0);
            for name in [SE_BACKUP_NAME, SE_RESTORE_NAME] {
                let mut right = LUID::default();
                assert_ne!(LookupPrivilegeValueW(std::ptr::null(), name, &mut right), 0);
                let off = TOKEN_PRIVILEGES {
                    PrivilegeCount: 1,
                    Privileges: [LUID_AND_ATTRIBUTES {
                        Luid: right,
                        Attributes: 0,
                    }],
                };
                let none = std::ptr::null_mut();
                let done = AdjustTokenPrivileges(token, 0, &off, 0, none, std::ptr::null_mut());
                assert_ne!(done, 0);
            }
            CloseHandle(token);
            let done = what();
            assert_ne!(RevertToSelf(), 0);
            done
        }
    }

    #[cfg(windows)]
    #[test]
    fn x_nfr5_a_folder_that_this_user_may_not_look_into_is_told_as_that() {
        fn icacls(folder: &Path, change: &[&str]) {
            let mut run = std::process::Command::new("icacls");
            let done = run.arg(folder).args(change).output().unwrap();
            assert!(done.status.success(), "{done:?}");
        }
        let scratch = scratch("closed");
        let folder = scratch.join("DSL");
        std::fs::create_dir(&folder).unwrap();
        icacls(&folder, &["/inheritance:r", "/deny", "*S-1-1-0:(RA)"]);
        // Listing the folder it is in would tell what it is.
        icacls(&scratch, &["/deny", "*S-1-1-0:(RD)"]);
        let (seen, made) =
            held_to_the_rules(|| (std::fs::metadata(&folder).err(), make_folder(&folder)));
        icacls(&scratch, &["/remove:d", "*S-1-1-0"]);
        icacls(&folder, &["/reset"]);
        // An administrator too, once held to the rules.
        let seen = seen.expect("the folder's rules let this user look into it all the same");
        assert_eq!(seen.kind(), io::ErrorKind::PermissionDenied);
        assert_eq!(made.unwrap_err().kind(), io::ErrorKind::PermissionDenied);
        std::fs::remove_dir_all(&scratch).unwrap();
    }
}
