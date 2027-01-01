//! The settings of each distribution, as `/etc/wsl.conf` has them for WSL.
//!
//! What they are, what each may be and which value counts is one definition for the host and the
//! guest ([`dsl_base_protocol::settings`]). Here is what the host keeps, in the folder of the
//! distribution, so that it goes with it:
//!
//! - `options`: what the user chose in the settings app or with `dsl option`, a `<name>=<value>` on
//!   each line. What was not chosen is not there.
//! - `first-values`: what the distribution's own `/etc/wsl.conf` said when it last started, in the
//!   same form. The guest reads that file, which nobody edits for the user, and tells the
//!   service. It counts for what was not chosen, and never opens anything of the host.
//!
//! The drives of the host are chosen with the shared folders
//! ([`crate::integration::shares::Chosen`]), which are kept in a file of their own.

use std::io;
use std::path::Path;

pub use dsl_base_protocol::settings::Setting;
use dsl_base_protocol::settings::{effective, host_name_of, with_name_of, ROOT};
pub use dsl_base_protocol::types::Settings;

use crate::integration::shares::{Chosen, ALL_DRIVES};
use crate::integration::{is_sandbox, shares};
use crate::systems::kernel_of;
use crate::{layout, ssh};

/// What the name of a file ends with until it takes the place of the one before.
const NEW: &str = "new";

/// The settings that the user chooses here. The drives are among the shared folders, and programs
/// of Windows' are there on Windows, where DSL is no sandbox.
pub fn shown() -> impl Iterator<Item = Setting> {
    (Setting::ALL.into_iter()).filter(|setting| match setting {
        Setting::Drives => false,
        Setting::WindowsPrograms | Setting::WindowsPath => cfg!(windows) && !is_sandbox(),
        // Elsewhere a program's own is NVIDIA's, on NVIDIA's driver.
        Setting::CudaRuntime => cfg!(windows),
        _ => true,
    })
}

/// Those the settings app shows on this computer.
pub fn in_app() -> impl Iterator<Item = Setting> {
    in_app_with(has_cuda())
}

/// Without NVIDIA's driver no program uses CUDA, so a switch of its runtime would do nothing. `dsl option`
/// still sets it, for a computer that gets the driver later.
fn in_app_with(cuda: bool) -> impl Iterator<Item = Setting> {
    shown().filter(move |setting| cuda || *setting != Setting::CudaRuntime)
}

#[cfg(windows)]
fn has_cuda() -> bool {
    dsl_host_cuda::service::has_driver()
}

#[cfg(not(windows))]
fn has_cuda() -> bool {
    false
}

fn parse(text: &str) -> Settings {
    let mut settings = Settings::default();
    for (name, value) in text.lines().filter_map(|line| line.split_once('=')) {
        if let Some(setting) = Setting::of_name(name) {
            // One that this build cannot take is as one that was not chosen.
            let _ = settings.set(setting, value);
        }
    }
    settings
}

fn text_of(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap_or_default()
}

/// What the user chose for the distribution `id`, the drives of the host too.
pub fn chosen(state: &Path, id: &str) -> Settings {
    let mut chosen = parse(&text_of(&layout::options(state, id)));
    chosen.drives = Chosen::read(state, id).known.get(ALL_DRIVES).copied();
    chosen
}

/// What the distribution's own file said when it last started.
pub fn first(state: &Path, id: &str) -> Settings {
    parse(&text_of(&layout::first_values(state, id)))
}

/// The name that was set for the distribution of `id`, a desktop with files of its own: on the host,
/// or in that one's own file at its last start. `None` for a distribution.
pub fn distribution_host_name(state: &Path, id: &str) -> Option<String> {
    let distribution = kernel_of(id);
    if distribution == id {
        return None;
    }
    let (chosen, first) = (chosen(state, distribution), first(state, distribution));
    effective(&chosen, &first, is_sandbox()).host_name
}

/// The value each setting of the distribution `id` has.
pub fn now(state: &Path, id: &str) -> Settings {
    let own = effective(&chosen(state, id), &first(state, id), is_sandbox());
    let mut now = with_name_of(own, distribution_host_name(state, id).as_deref());
    let host = dsx_hal::host_name::now();
    now.host_name = Some(host_name_of(id, &now, host.as_deref()));
    now
}

/// Who a shell of the distribution `id` is for when nobody is named: the user that was chosen on
/// the host, or whom its own file named at its last start.
pub fn default_user(state: &Path, id: &str) -> String {
    now(state, id)
        .default_user
        .unwrap_or_else(|| ROOT.to_owned())
}

/// Has `setting` of the distribution `id` be `value`, or `None` for what it is when nobody
/// chooses. Lines of the file that this build does not know stay as they are.
pub fn choose(state: &Path, id: &str, setting: Setting, value: Option<&str>) -> Result<(), String> {
    if setting == Setting::Drives {
        return Err(format!(
            "`dsl share {id} {} on|off` does this",
            shares::ALL_DRIVES
        ));
    }
    let opens = [Setting::WindowsPrograms, Setting::WindowsPath].contains(&setting);
    let mut line = String::new();
    if let Some(value) = value {
        let mut one = Settings::default();
        (one.set(setting, value)).map_err(|why| format!("{}: {why}", setting.name()))?;
        let value = one.get(setting).unwrap_or_default();
        if opens && is_sandbox() && value == "on" {
            return Err("a sandbox runs no programs of the host's".to_owned());
        }
        line = format!("{}={value}\n", setting.name());
    }
    let path = layout::options(state, id);
    let others: String = (text_of(&path).lines())
        .filter(|line| {
            line.split_once('=')
                .is_none_or(|(name, _)| name != setting.name())
        })
        .map(|line| format!("{line}\n"))
        .collect();
    dsx_files::file_write::replace_on_disk(&path, (others + &line).as_bytes(), NEW)
        .map_err(|why| format!("{}: {why}", path.display()))?;
    if setting == Setting::DefaultUser {
        ssh::follow_or_say(state);
    }
    Ok(())
}

/// Keeps what the guest read in the distribution's own file, for the settings app and for the next
/// start. What it sent is checked: the guest is not trusted.
pub fn keep_first(state: &Path, id: &str, read: &Settings) -> io::Result<()> {
    let read = read.checked();
    let text: String = (Setting::ALL.into_iter())
        .filter_map(|setting| Some(format!("{}={}\n", setting.name(), read.get(setting)?)))
        .collect();
    let path = layout::first_values(state, id);
    if text == text_of(&path) {
        return Ok(());
    }
    // The guest sends it again at each start, so nothing waits for the disk.
    dsx_files::file_write::replace_in_new_folder(&path, text.as_bytes(), NEW)?;
    // Its file may name another default user.
    ssh::follow_or_say(state);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn state(name: &str) -> PathBuf {
        let state = std::env::temp_dir().join(format!("dsl-own-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&state);
        std::fs::create_dir_all(&state).unwrap();
        state
    }

    /// What the distribution `id` is called without a name that was chosen.
    fn called(id: &str) -> String {
        dsx_hal::host_name::now().unwrap_or_else(|| id.to_owned())
    }

    #[test]
    fn l_fr19_the_name_that_is_shown_is_the_computers_until_one_is_chosen() {
        let state = state("name");
        assert_eq!(now(&state, "a").host_name, Some(called("a")));
        // It is nobody's choice: the distribution takes another name of the computer's.
        assert_eq!(chosen(&state, "a").host_name, None);
        // One that was chosen stays, as an installation of an earlier build wrote it too.
        std::fs::create_dir_all(layout::distribution(&state, "a")).unwrap();
        std::fs::write(layout::options(&state, "a"), "host-name=a\n").unwrap();
        assert_eq!(now(&state, "a").host_name.as_deref(), Some("a"));
        std::fs::remove_dir_all(state).unwrap();
    }

    #[test]
    fn l_fr19_a_desktop_with_files_of_its_own_has_the_name_of_its_distribution() {
        let state = state("desktop");
        let desktop = crate::systems::system_of("a", "d");
        for id in ["a", &desktop] {
            std::fs::create_dir_all(layout::distribution(&state, id)).unwrap();
        }
        let shown = || now(&state, &desktop).host_name.unwrap();
        // Without a name for either, the computer's names both.
        assert_eq!(distribution_host_name(&state, &desktop), None);
        assert_eq!(shown(), called(&desktop.replace('+', "-")));
        // As the distribution's own file had it at its last start.
        let read = Settings {
            host_name: Some("of-the-file".into()),
            ..Settings::default()
        };
        keep_first(&state, "a", &read).unwrap();
        assert_eq!(shown(), "of-the-file");
        choose(&state, "a", Setting::HostName, Some("work")).unwrap();
        assert_eq!(shown(), "work");
        assert_eq!(distribution_host_name(&state, "a"), None);
        // It stays the distribution's choice, and one of the desktop's own comes first.
        assert_eq!(chosen(&state, &desktop).host_name, None);
        choose(&state, &desktop, Setting::HostName, Some("play")).unwrap();
        assert_eq!(shown(), "play");
        assert_eq!(now(&state, "a").host_name.as_deref(), Some("work"));
        std::fs::remove_dir_all(state).unwrap();
    }

    #[test]
    fn l_fr8_the_app_shows_the_cuda_runtime_only_where_nvidias_driver_is() {
        let runtime = |mut all: Box<dyn Iterator<Item = Setting>>| {
            all.any(|setting| setting == Setting::CudaRuntime)
        };
        assert!(!runtime(Box::new(in_app_with(false))));
        assert_eq!(runtime(Box::new(in_app_with(true))), cfg!(windows));
        // Nothing else goes with it.
        let others = |cuda| in_app_with(cuda).filter(|one| *one != Setting::CudaRuntime);
        assert!(others(false).eq(others(true)));
    }

    #[test]
    fn l_fr19_each_distribution_has_its_own_settings() {
        let state = state("own");
        choose(&state, "a", Setting::HostName, Some("work")).unwrap();
        choose(&state, "a", Setting::DefaultUser, Some("ana")).unwrap();
        choose(&state, "a", Setting::DefaultUser, Some("bo")).unwrap();
        assert_eq!(now(&state, "a").host_name.as_deref(), Some("work"));
        assert_eq!(default_user(&state, "a"), "bo");
        assert_eq!(chosen(&state, "b"), Settings::default());
        assert_eq!(default_user(&state, "b"), "root");
        // What a later build wrote stays, and one that is taken back is as it was.
        let path = layout::options(&state, "a");
        std::fs::write(&path, text_of(&path) + "later=1\n").unwrap();
        choose(&state, "a", Setting::DefaultUser, None).unwrap();
        assert_eq!(text_of(&path), "host-name=work\nlater=1\n");
        assert!(choose(&state, "a", Setting::HostName, Some("a b")).is_err());
        assert!(choose(&state, "a", Setting::HostsFile, Some("maybe")).is_err());
        assert_eq!(text_of(&path), "host-name=work\nlater=1\n");
        std::fs::remove_dir_all(state).unwrap();
    }

    /// The flush of a name opens the folder to read it, and nothing else of a write does: in a
    /// folder that can be written and not listed, a choice that waits for the disk cannot say it is
    /// kept.
    #[cfg(unix)]
    #[test]
    fn l_fr19_a_choice_is_kept_only_once_its_name_is_on_the_disk() {
        use std::fs::{read_dir, set_permissions, Permissions};
        use std::os::unix::fs::PermissionsExt;
        let state = state("on-disk");
        let folder = layout::distribution(&state, "a");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(layout::installed(&state), "a\n").unwrap();
        let port = dsx_protocol::host_api::types::SetGuestPort {
            owner: "a".into(),
            port: 8080,
            open: false,
            host_port: 0,
            udp: false,
        };
        let all = || {
            [
                choose(&state, "a", Setting::HostName, Some("work")).is_ok(),
                crate::ports::keep(&state, &port).is_ok(),
                shares::Chosen::default().write(&state, "a").is_ok(),
                crate::choosing::set_default(&state, "a").is_ok(),
            ]
        };
        for folder in [&folder, &state] {
            set_permissions(folder, Permissions::from_mode(0o300)).unwrap();
        }
        // An administrator lists every folder, so there is nothing to see here as one.
        if read_dir(&state).is_err() {
            assert_eq!(all(), [false; 4]);
            // What the guest says again at each start does not wait.
            let read = Settings {
                default_user: Some("ana".into()),
                ..Settings::default()
            };
            keep_first(&state, "a", &read).unwrap();
        }
        for folder in [&state, &folder] {
            set_permissions(folder, Permissions::from_mode(0o700)).unwrap();
        }
        assert_eq!(all(), [true; 4]);
        std::fs::remove_dir_all(state).unwrap();
    }

    #[test]
    fn l_fr19_the_guests_values_count_until_the_user_chooses() {
        let state = state("first");
        let read = Settings {
            default_user: Some("ana".into()),
            host_name: Some("no name".into()),
            hosts_file: Some(false),
            drives: Some(false),
            ..Settings::default()
        };
        keep_first(&state, "a", &read).unwrap();
        let now_ = now(&state, "a");
        assert_eq!(now_.default_user.as_deref(), Some("ana"));
        // A name that no host can have is as none: the computer's names it.
        assert_eq!(now_.host_name, Some(called("a")));
        assert_eq!(now_.hosts_file, Some(false));
        assert_eq!(now_.drives, Some(false));
        choose(&state, "a", Setting::DefaultUser, Some("root")).unwrap();
        choose(&state, "a", Setting::HostsFile, Some("on")).unwrap();
        assert_eq!(default_user(&state, "a"), "root");
        assert_eq!(now(&state, "a").hosts_file, Some(true));
        // The file was changed since: what it no longer says no longer counts.
        keep_first(&state, "a", &Settings::default()).unwrap();
        assert_eq!(now(&state, "a").drives, Some(!is_sandbox()));
        std::fs::remove_dir_all(state).unwrap();
    }

    #[test]
    fn l_fr19_what_the_app_turned_off_no_file_of_the_guests_turns_on() {
        let state = state("off");
        let mut shares = Chosen::default();
        shares.set(ALL_DRIVES, false).unwrap();
        shares.write(&state, "a").unwrap();
        choose(&state, "a", Setting::WindowsPrograms, Some("off")).unwrap();
        let read = Settings {
            drives: Some(true),
            windows_programs: Some(true),
            windows_path: Some(true),
            ..Settings::default()
        };
        keep_first(&state, "a", &read).unwrap();
        let now = now(&state, "a");
        assert_eq!(now.drives, Some(false));
        assert_eq!(now.windows_programs, Some(false));
        assert_eq!(now.windows_path, Some(false));
        assert!(!Chosen::read(&state, "a").is_on(ALL_DRIVES, false));
        std::fs::remove_dir_all(state).unwrap();
    }
}
