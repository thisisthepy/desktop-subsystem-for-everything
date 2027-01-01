//! What setup's actions do to the programs, the files and the registry of the users.
#![cfg(windows)]

use std::cell::RefCell;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::Duration;

use dsl_setup_actions::pinned::Pinned;
use dsl_setup_actions::registry::{Key, USER};
use dsl_setup_actions::stopping::{self, Answer, Asks, Over, QUESTION};
use dsl_setup_actions::{firewall, profiles, virtualization};
use dsx_process::contain::Container;
use windows_sys::Win32::Storage::FileSystem::{
    FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_WRITE_ATTRIBUTES,
};
use windows_sys::Win32::System::Ioctl::FSCTL_SET_REPARSE_POINT;
use windows_sys::Win32::System::Registry::REG_OPTION_VOLATILE;
use windows_sys::Win32::System::SystemServices::IO_REPARSE_TAG_MOUNT_POINT;
use windows_sys::Win32::System::IO::DeviceIoControl;

fn folder(name: &str) -> PathBuf {
    let folder = std::env::temp_dir().join(format!("dsl-setup-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&folder);
    std::fs::create_dir_all(&folder).unwrap();
    folder
}

/// Somebody who gives these answers, one after another.
struct User {
    answers: RefCell<Vec<Answer>>,
    asked: RefCell<usize>,
}

impl User {
    fn who_says(answers: &[Answer]) -> User {
        User {
            answers: RefCell::new(answers.iter().rev().copied().collect()),
            asked: RefCell::new(0),
        }
    }
}

impl Asks for User {
    fn ask(&self, question: &str) -> Answer {
        assert_eq!(question, QUESTION);
        *self.asked.borrow_mut() += 1;
        self.answers.borrow_mut().pop().unwrap()
    }

    fn log(&self, line: &str) {
        eprintln!("{line}");
    }
}

/// A program of the name `name` in `folder` that ends with its input.
fn program(folder: &Path, name: &str) -> Child {
    let shell = std::env::var("ComSpec").unwrap();
    let program = folder.join(name);
    std::fs::copy(shell, &program).unwrap();
    Command::new(program)
        .args(["/d", "/q", "/k"])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .spawn()
        .unwrap()
}

const SHORT: Duration = Duration::from_millis(200);

#[test]
fn x_fr11_a_service_that_does_not_end_is_ended_only_when_the_user_agrees() {
    let folder = folder("stop");
    let mut service = program(&folder, "dsl-hostd.exe");
    let user = User::who_says(&[Answer::Wait, Answer::Cancel]);
    let left = stopping::stop_within(&folder, &user, SHORT);
    assert_eq!(left, Err(Over::Cancelled));
    assert_eq!(*user.asked.borrow(), 2);
    assert!(service.try_wait().unwrap().is_none(), "it was ended");

    let user = User::who_says(&[Answer::End]);
    assert_eq!(stopping::stop_within(&folder, &user, SHORT), Ok(()));
    assert!(service.try_wait().unwrap().is_some());
    std::fs::remove_dir_all(&folder).unwrap();
}

#[test]
fn x_fr11_a_service_that_ends_in_time_is_not_asked_about() {
    let folder = folder("ends");
    let mut service = program(&folder, "dsl-hostd.exe");
    // The end of its input is what `dsl stop` is to the real one.
    drop(service.stdin.take());
    let user = User::who_says(&[]);
    assert_eq!(stopping::stop(&folder, &user), Ok(()));
    service.wait().unwrap();
    std::fs::remove_dir_all(&folder).unwrap();
}

#[test]
fn x_fr11_only_the_programs_of_the_folder_are_ended() {
    let (ours, other) = (folder("ours"), folder("other"));
    let mut left = program(&other, "dsl-hostd.exe");
    assert_eq!(stopping::stop(&ours, &User::who_says(&[])), Ok(()));
    assert!(left.try_wait().unwrap().is_none());
    left.kill().unwrap();
    left.wait().unwrap();
    let is_from =
        |image: &str| stopping::is_from(Path::new(r"C:\Program Files\DSL\"), Path::new(image));
    assert!(is_from(r"c:\program files\dsl\settings\DsxSettings.exe"));
    assert!(!is_from(r"C:\Program Files\DSL2\dsl.exe"));
    for folder in [ours, other] {
        std::fs::remove_dir_all(folder).unwrap();
    }
}

#[test]
fn x_fr11_a_service_is_asked_with_the_state_it_was_started_with() {
    let line = r#""C:\Program Files\DSL\dsl-hostd.exe" --state "D:\my state" --tell \\.\pipe\x"#;
    let arguments = stopping::arguments_of(line);
    let state = stopping::state_named(&arguments);
    assert_eq!(state.as_deref(), Some(r"D:\my state"));
    assert_eq!(stopping::state_named(&["dsl-hostd".to_owned()]), None);
    // This DSL knew no `--all`: its `dsl stop` ends every distribution.
    let words = |service: &[String]| stopping::stop_all(service).join(" ");
    assert_eq!(words(&arguments), r"--state D:\my state stop");
    let newer = stopping::arguments_of(&format!("{line} --start ubuntu-26.04"));
    assert_eq!(words(&newer), r"--state D:\my state stop --all");
}

#[test]
fn x_fr11_a_users_distributions_stay_and_all_else_goes() {
    let profile = folder("user");
    let state = profile.join(r"AppData\Local\DSL");
    let menu = profile.join("Menu");
    for folder in [
        state.join(r"distros\ubuntu-26.04\files"),
        state.join(r"apps\icons\x"),
        state.join(r"installing\ubuntu-24.04"),
        menu.clone(),
    ] {
        std::fs::create_dir_all(folder).unwrap();
    }
    std::fs::write(state.join(r"distros\ubuntu-26.04\files\names.img"), "disk").unwrap();
    std::fs::write(state.join("installed"), "ubuntu-26.04\n").unwrap();
    std::fs::write(state.join("default"), "ubuntu-26.04").unwrap();
    std::fs::write(state.join("dsl.log"), "log").unwrap();
    let index = "ubuntu-26.04\torg.x.Edit.desktop\tEdit\t00ff\n\
                 ubuntu-26.04\tevil.desktop\t..\\..\\outside\t00ff\n";
    std::fs::write(state.join(r"apps\index"), index).unwrap();
    for file in ["Edit.lnk", "Mine.lnk"] {
        std::fs::write(menu.join(file), "").unwrap();
    }
    let below = Path::new(r"AppData\Local\DSL");
    let problems = profiles::remove_files(&profile, below, &profile, Path::new("Menu"));
    assert_eq!(problems, Vec::<String>::new());
    let mut left: Vec<_> = std::fs::read_dir(&state)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    left.sort();
    assert_eq!(left, ["default", "distros", "installed"]);
    assert!(state
        .join(r"distros\ubuntu-26.04\files\names.img")
        .is_file());
    assert!(!menu.join("Edit.lnk").exists());
    assert!(menu.join("Mine.lnk").exists());

    std::fs::remove_dir_all(state.join(r"distros\ubuntu-26.04")).unwrap();
    profiles::remove_files(&profile, below, &profile, Path::new("Menu"));
    assert!(
        !state.exists(),
        "a user without distributions keeps nothing"
    );
    std::fs::remove_dir_all(&profile).unwrap();
}

#[test]
fn l_fr6_a_removal_takes_the_terminals_profiles_along() {
    let profile = folder("terminal");
    let fragments = profile.join(r"Windows Terminal\Fragments");
    for app in ["DSL", "Another"] {
        std::fs::create_dir_all(fragments.join(app)).unwrap();
        std::fs::write(fragments.join(app).join("profiles.json"), "{}").unwrap();
    }
    let own = Path::new(r"Windows Terminal\Fragments\DSL");
    assert_eq!(profiles::remove_folder(&profile, own), Vec::<String>::new());
    assert!(!fragments.join("DSL").exists());
    assert!(fragments.join(r"Another\profiles.json").is_file());
    // A user without them.
    assert_eq!(profiles::remove_folder(&profile, own), Vec::<String>::new());
    std::fs::remove_dir_all(&profile).unwrap();
}

#[test]
fn l_fr23_a_removal_takes_dsls_line_out_of_the_users_file_for_ssh() {
    use dsl_host_core::ssh;
    for is_users in [true, false] {
        let home = folder("ssh");
        let state = home.join(r"AppData\Local\DSL");
        std::fs::create_dir_all(home.join(".ssh")).unwrap();
        let file = home.join(ssh::USERS);
        let line = ssh::include(&ssh::names(&state));
        let forget = || profiles::forget_names(&home, &state, is_users);
        std::fs::write(&file, format!("{line}\r\nHost work\r\n")).unwrap();
        assert_eq!(forget(), Vec::<String>::new());
        assert_eq!(std::fs::read(&file).unwrap(), b"Host work\r\n");
        // Again, when nothing is DSL's.
        assert_eq!(forget(), Vec::<String>::new());
        assert_eq!(std::fs::read(&file).unwrap(), b"Host work\r\n");
        std::fs::write(&file, format!("{line}\n")).unwrap();
        assert_eq!(forget(), Vec::<String>::new());
        assert!(!file.exists() && home.join(".ssh").is_dir());
        assert_eq!(forget(), Vec::<String>::new());
        std::fs::remove_dir_all(&home).unwrap();
    }
}

/// Makes `link` lead to the folder `to`, as any user may.
fn junction(link: &Path, to: &Path) {
    let made = Command::new("cmd")
        .args(["/d", "/c", "mklink", "/J"])
        .args([link, to])
        .output()
        .unwrap();
    assert!(made.status.success(), "{made:?}");
}

#[test]
fn x_fr11_a_link_of_the_users_leads_the_removal_nowhere() {
    let (profile, others) = (folder("links"), folder("others"));
    std::fs::write(others.join("dsl.log"), "not the user's").unwrap();
    let state = Path::new("DSL");
    let nothing = Path::new("Menu");
    // In the place of the whole folder.
    junction(&profile.join("DSL"), &others);
    let problems = profiles::remove_files(&profile, state, &profile, nothing);
    assert_eq!(problems.len(), 1, "{problems:?}");
    assert!(others.join("dsl.log").exists());
    std::fs::remove_dir(profile.join("DSL")).unwrap();
    // In the folder, and deeper in it.
    std::fs::create_dir_all(profile.join(r"DSL\apps\icons")).unwrap();
    junction(&profile.join(r"DSL\run"), &others);
    junction(&profile.join(r"DSL\apps\icons\x"), &others);
    let problems = profiles::remove_files(&profile, state, &profile, nothing);
    assert_eq!(problems, Vec::<String>::new());
    assert!(others.join("dsl.log").exists());
    assert!(!profile.join("DSL").exists());
    for folder in [profile, others] {
        std::fs::remove_dir_all(folder).unwrap();
    }
}

#[test]
fn l_fr23_the_system_follows_no_link_to_the_users_file_for_ssh() {
    use dsl_host_core::ssh;
    let home = folder("ssh-link");
    let state = home.join(r"AppData\Local\DSL");
    let elsewhere = home.join("elsewhere");
    std::fs::create_dir_all(&elsewhere).unwrap();
    let text = format!("{}\n", ssh::include(&ssh::names(&state)));
    std::fs::write(elsewhere.join("config"), &text).unwrap();
    junction(&home.join(".ssh"), &elsewhere);
    let read = || std::fs::read_to_string(elsewhere.join("config"));
    profiles::forget_names(&home, &state, false);
    assert_eq!(read().unwrap(), text);
    // The user may have it there.
    assert_eq!(
        profiles::forget_names(&home, &state, true),
        Vec::<String>::new()
    );
    assert!(read().is_err());
    std::fs::remove_dir(home.join(".ssh")).unwrap();
    std::fs::remove_dir_all(&home).unwrap();
}

/// Whether the list of who may use `path` names the container `sid`.
fn names(path: &Path, sid: &str) -> bool {
    let said = Command::new("powershell")
        .args([
            "-NoProfile",
            "-Command",
            "(Get-Acl -LiteralPath $env:DSL_TEST_PATH).Sddl",
        ])
        .env("DSL_TEST_PATH", path)
        // A newer PowerShell above this program leaves its own modules in it, which this one cannot load.
        .env_remove("PSModulePath")
        .output()
        .unwrap();
    assert!(said.status.success(), "{said:?}");
    String::from_utf8_lossy(&said.stdout).contains(sid)
}

#[test]
fn x_fr11_the_distributions_that_stay_let_the_kernels_container_in_no_more() {
    let (profile, chosen) = (folder("let-out"), folder("let-out-chosen"));
    let distributions = profile.join(r"DSL\distros");
    let own = distributions.join("own").join("files");
    let elsewhere = chosen.join("files");
    let users = profile.join("users");
    for folder in [&own, &elsewhere, &users] {
        std::fs::create_dir_all(folder).unwrap();
        std::fs::write(folder.join("file"), "the user's").unwrap();
    }
    let place = format!("{}\n", chosen.display());
    std::fs::write(distributions.join("other.place"), place).unwrap();
    let name = format!("dsl-setup-test-{}", std::process::id());
    // Only the kernel's process is let in to write, by the capability of its own.
    let sid = Container::kernel_of(&Container::identity(&name).unwrap()).unwrap();
    for is_users in [true, false] {
        let container = Container::open(&name).unwrap();
        for folder in [&own, &elsewhere, &users] {
            container.admit_writing(folder).unwrap();
            assert!(names(&folder.join("file"), &sid));
        }
        // A link of the user's leads only the user's own rights to another folder.
        let link = distributions.join("link");
        std::fs::create_dir_all(&link).unwrap();
        junction(&link.join("files"), &users);
        let problems = profiles::let_out(&name, &profile, Path::new("DSL"), is_users);
        assert_eq!(problems.is_empty(), is_users, "{problems:?}");
        for folder in [&own, &elsewhere] {
            assert!(!names(folder, &sid) && !names(&folder.join("file"), &sid));
        }
        assert_eq!(names(&users, &sid), !is_users);
        std::fs::remove_dir(link.join("files")).unwrap();
        assert_eq!(std::fs::read(own.join("file")).unwrap(), b"the user's");
    }
    // The user may have put the whole folder on another drive.
    let container = Container::open(&name).unwrap();
    container.admit_writing(&own).unwrap();
    let elsewhere = folder("let-out-linked");
    junction(&elsewhere.join("distros"), &distributions);
    assert!(!profiles::let_out(&name, &elsewhere, Path::new(""), false).is_empty());
    assert!(names(&own, &sid));
    let problems = profiles::let_out(&name, &elsewhere, Path::new(""), true);
    assert!(problems.is_empty() && !names(&own, &sid), "{problems:?}");
    std::fs::remove_dir(elsewhere.join("distros")).unwrap();
    Container::remove(&name).unwrap();
    for folder in [profile, chosen, elsewhere] {
        std::fs::remove_dir_all(folder).unwrap();
    }
}

#[test]
fn x_fr11_distributions_on_a_drive_that_is_not_there_stay_in_the_list() {
    let (profile, drive) = (folder("away"), folder("drive"));
    let state = profile.join("DSL");
    std::fs::create_dir_all(&state).unwrap();
    std::fs::write(state.join("installed"), "ubuntu-26.04\n").unwrap();
    junction(&state.join("distros"), &drive);
    std::fs::remove_dir_all(&drive).unwrap();
    let problems = profiles::remove_files(&profile, Path::new("DSL"), &profile, Path::new("Menu"));
    assert_eq!(problems, Vec::<String>::new());
    assert!(state.join("installed").is_file());
    assert!(std::fs::symlink_metadata(state.join("distros")).is_ok());
    std::fs::remove_dir(state.join("distros")).unwrap();
    std::fs::remove_dir_all(&profile).unwrap();
}

#[test]
fn x_fr11_a_folder_that_files_are_removed_from_cannot_be_replaced_meanwhile() {
    let profile = folder("pinned");
    std::fs::create_dir_all(profile.join(r"Local\DSL")).unwrap();
    let held = Pinned::open(&profile, Path::new(r"Local\DSL"))
        .unwrap()
        .unwrap();
    for folder in ["Local", r"Local\DSL"] {
        let from = profile.join(folder);
        assert!(
            std::fs::rename(&from, profile.join("moved")).is_err(),
            "{folder}"
        );
    }
    assert!(held.remove(r"..\Local").is_err());
    drop(held);
    std::fs::remove_dir_all(&profile).unwrap();
}

/// Makes the empty folder `folder` itself a junction to `to`, as its owner may.
fn turn_into_junction(folder: &Path, to: &Path) -> std::io::Result<()> {
    let target: Vec<u16> = format!(r"\??\{}", to.display()).encode_utf16().collect();
    let length = target.len() as u16 * 2;
    // Where the target and the name to show are, then both, each with a NUL.
    let mut data: Vec<u16> = vec![0, length, length + 2, 0];
    data.extend(target);
    data.extend([0, 0]);
    let mut link = IO_REPARSE_TAG_MOUNT_POINT.to_le_bytes().to_vec();
    link.extend((data.len() as u16 * 2).to_le_bytes());
    link.extend([0, 0]);
    link.extend(data.iter().flat_map(|unit| unit.to_le_bytes()));
    let open = std::fs::OpenOptions::new()
        .access_mode(FILE_WRITE_ATTRIBUTES)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(folder)?;
    let mut returned = 0;
    // SAFETY: an open handle, and a buffer of the length given.
    let made = unsafe {
        DeviceIoControl(
            open.as_raw_handle(),
            FSCTL_SET_REPARSE_POINT,
            link.as_ptr().cast(),
            link.len() as u32,
            std::ptr::null_mut(),
            0,
            &mut returned,
            std::ptr::null_mut(),
        )
    };
    match made {
        0 => Err(std::io::Error::last_os_error()),
        _ => Ok(()),
    }
}

#[test]
fn x_fr11_an_empty_folder_that_files_are_removed_from_cannot_become_a_link_meanwhile() {
    let (profile, others) = (folder("emptied"), folder("others-emptied"));
    let state = profile.join("DSL");
    std::fs::create_dir(&state).unwrap();
    std::fs::write(others.join("dsl.log"), "not the user's").unwrap();
    let held = Pinned::open(&profile, Path::new("DSL")).unwrap().unwrap();
    assert_eq!(held.names().unwrap(), Vec::<String>::new());
    assert!(turn_into_junction(&state, &others).is_err());
    held.remove("dsl.log").unwrap();
    assert!(others.join("dsl.log").exists());
    drop(held);
    assert_eq!(std::fs::read_dir(&state).unwrap().count(), 0);
    // Without the hold it is possible, so the attempt above was a real one.
    turn_into_junction(&state, &others).unwrap();
    assert!(state.join("dsl.log").exists());
    std::fs::remove_dir(&state).unwrap();
    for folder in [profile, others] {
        std::fs::remove_dir_all(folder).unwrap();
    }
}

#[test]
fn x_fr11_the_registry_keeps_nothing_of_dsl_and_all_of_others() {
    let root = format!(r"Software\dsl-setup-test-{}", std::process::id());
    let make =
        |path: &str| Key::make(&USER, &format!(r"{root}\{path}"), REG_OPTION_VOLATILE).unwrap();
    // Volatile keys take no lasting ones below them, so each step is made here.
    for path in ["", "own", r"own\Software", "classes", r"classes\.txt"] {
        make(path);
    }
    let id = "dsl.ubuntu.org.x.Edit";
    let own = r"own\Software\DSL";
    for path in ["", r"\Apps"] {
        make(&format!("{own}{path}"));
    }
    for path in ["", r"\Capabilities", r"\Capabilities\FileAssociations"] {
        let key = make(&format!(r"{own}\Apps\{id}{path}"));
        if path.ends_with("FileAssociations") {
            key.set_text(".txt", id).unwrap();
        }
    }
    let registered = make(r"own\Software\RegisteredApplications");
    let types = make(r"classes\.txt\OpenWithProgids");
    for key in [&registered, &types] {
        key.set_text(id, "").unwrap();
        key.set_text("Other.App", "").unwrap();
    }
    make(&format!(r"classes\{id}"));
    make(r"classes\dslr-photos");
    let (user, classes) = (make("own"), make("classes"));
    let problems = profiles::remove_keys(&user, &classes);
    let left = (
        registered.values(),
        types.values(),
        classes.keys(),
        make(r"own\Software").keys(),
    );
    Key::open(&USER, "Software")
        .unwrap()
        .unwrap()
        .remove_tree(root.trim_start_matches(r"Software\"))
        .unwrap();
    assert_eq!(problems, Vec::<String>::new());
    assert_eq!(left.0, ["Other.App"]);
    assert_eq!(left.1, ["Other.App"]);
    assert_eq!(left.2, [".txt", "dslr-photos"]);
    assert_eq!(left.3, ["RegisteredApplications"]);
}

#[test]
fn x_fr11_virtualization_is_turned_on_only_as_agreed() {
    let asks = virtualization::asks_for;
    assert!(asks(
        "hypervisor_platform_feature_off",
        virtualization::FEATURE_OFF
    ));
    assert!(!asks(
        "hypervisor_platform_feature_off",
        virtualization::LAUNCH_OFF
    ));
    assert!(asks("1", virtualization::LAUNCH_OFF));
    assert!(!asks("0", virtualization::FEATURE_OFF));
    assert!(!asks("", virtualization::FEATURE_OFF));
    let entry = "Windows Boot Loader\r\n-----\r\nhypervisorlaunchtype    Off\r\n";
    assert!(virtualization::is_launch_off(entry));
    assert!(!virtualization::is_launch_off(
        &entry.replace("Off", "Auto")
    ));
    assert!(!virtualization::is_launch_off("nx    OptIn"));
}

#[test]
fn x_fr11_a_rule_is_known_by_its_program_however_it_is_written() {
    let folder = std::env::var("ProgramFiles").unwrap();
    let program = Path::new(&folder).join(r"DSL\dsl-process.exe");
    let named = |rule: &str| firewall::names_program(rule, &program);
    assert!(named(r"%ProgramFiles%\dsl\DSL-Process.exe"));
    assert!(!named(r"%ProgramFiles%\DSA\dsl-process.exe"));
    assert!(!named(""));
}

#[test]
fn x_fr35_the_package_says_what_was_there_and_what_may_be() {
    let folder = Path::new(r"C:\Program Files\DSL");
    let read = dsl_setup_actions::endings::read;
    assert_eq!(read(r"C:\Program Files\DSL\|1"), (folder, "1"));
    assert_eq!(read(r"C:\Program Files\DSL\|"), (folder, ""));
    assert_eq!(read(r"C:\Program Files\DSL\"), (folder, ""));
    let started = r#""C:\Program Files\DSL\dsl-notice.exe" %e"#;
    let data = format!(r"C:\Program Files\DSL\|{started}");
    assert_eq!(read(&data), (folder, started));
}
