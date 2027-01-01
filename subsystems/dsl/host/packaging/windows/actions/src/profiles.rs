//! What a removal takes from every user's profile: the start menu's entries, the files and the
//! registry keys DSL made. A user's distributions stay in their folder, with the list of them,
//! so that a DSL installed later has them again.
//!
//! What a signed-in user has is removed with that user's own rights, wherever their folders are.
//! For one who is not signed in the system does it, in the folders below their profile and in the
//! registry's files there, which it loads for as long as it needs them.
//!
//! The distributions' folders stay, and nothing in them names DSL any more: the container of that user's
//! kernel, which was let into them, is taken out of who may use them.

use std::os::windows::process::CommandExt;
use std::path::{Component, Path, PathBuf, Prefix};
use std::process::Command;
use std::ptr::null_mut;

use dsl_host_core::{container, layout, ssh};
use dsl_integration_protocol::DESKTOP_PREFIX;
use dsx_base::user::{user_token, OwnedHandle};
use dsx_base::user_folders::{folder_by, UserFolder};
use dsx_process::contain::Container;
use windows_sys::Win32::Foundation::{ERROR_SUCCESS, LUID};
use windows_sys::Win32::Security::{
    AdjustTokenPrivileges, ImpersonateLoggedOnUser, LookupPrivilegeValueW, RevertToSelf,
    LUID_AND_ATTRIBUTES, SE_PRIVILEGE_ENABLED, TOKEN_ADJUST_PRIVILEGES, TOKEN_PRIVILEGES,
    TOKEN_QUERY,
};
use windows_sys::Win32::System::Environment::ExpandEnvironmentStringsW;
use windows_sys::Win32::System::Registry::{RegLoadKeyW, RegUnLoadKeyW, HKEY_USERS};
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, OpenProcessToken, CREATE_NO_WINDOW,
};

use crate::pinned::Pinned;
use crate::registry::{wide, Key, COMPUTER, USERS};

/// The user's distributions, the list of them and which one is the default, in the folder of DSL's state.
const KEPT: [&str; 3] = ["distros", "installed", "default"];

/// The folder of DSL's state, in the one for the user's local data.
const STATE: &str = "DSL";
const LOCAL: &str = r"AppData\Local";
/// The user's start menu, in the folder for their roaming data.
const MENU: &str = r"Microsoft\Windows\Start Menu\Programs";
const PROGRAMS: &str = r"AppData\Roaming\Microsoft\Windows\Start Menu\Programs";

/// The profiles of the user's distributions in the terminal, in the folder for their local data.
const TERMINAL: &str = r"Microsoft\Windows Terminal\Fragments\DSL";

/// What a user's registry is loaded as while its keys are removed.
const LOADED: &str = "DSL-Setup";

/// Removes what DSL made for every user with a profile. Gives what could not be removed.
pub fn remove_every_users_data() -> Vec<String> {
    let mut problems = Vec::new();
    for (sid, profile) in profiles() {
        forget_task(&sid);
        let result = match user_token(&sid) {
            Ok(user) => remove_signed_in(&sid, &user),
            Err(_) => remove_signed_out(&sid, &profile),
        };
        problems.extend(result.into_iter().map(|why| format!("{sid}: {why}")));
    }
    problems
}

/// Removes the task by which Windows runs DSL once for a user, when there is one (`maintenance.mingw.rs` of the
/// host's core).
fn forget_task(sid: &str) {
    let name = format!("DSL unused features {sid}");
    let program = expanded(r"%SystemRoot%\System32\schtasks.exe");
    // It fails when there is none, as for most.
    let _ = Command::new(program)
        .args(["/Delete", "/F", "/TN", &name])
        .creation_flags(CREATE_NO_WINDOW)
        .output();
}

/// Every person with a profile on the computer, and where it is.
fn profiles() -> Vec<(String, PathBuf)> {
    const LIST: &str = r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\ProfileList";
    let Ok(Some(list)) = Key::open_to_read(&COMPUTER, LIST) else {
        return Vec::new();
    };
    list.keys()
        .into_iter()
        // Accounts of the computer or a domain, and those of Microsoft Entra ID; the others are
        // the system's services.
        .filter(|sid| sid.starts_with("S-1-5-21-") || sid.starts_with("S-1-12-1-"))
        .filter_map(|sid| {
            let key = Key::open_to_read(&list, &sid).ok().flatten()?;
            let path = expanded(&key.text("ProfileImagePath")?);
            Some((sid, PathBuf::from(path)))
        })
        .collect()
}

/// `text` with the system's variables in it filled in.
fn expanded(text: &str) -> String {
    let text = wide(text);
    let mut full = vec![0u16; 32 << 10];
    // SAFETY: NUL-terminated text, and room of the length given.
    let length =
        unsafe { ExpandEnvironmentStringsW(text.as_ptr(), full.as_mut_ptr(), full.len() as u32) };
    String::from_utf16_lossy(&full[..(length as usize).saturating_sub(1).min(full.len())])
}

fn remove_signed_in(sid: &str, user: &OwnedHandle) -> Vec<String> {
    // Where DSL itself finds them for that user.
    let folders = folder_by(user, UserFolder::LocalAppData)
        .and_then(|local| Ok((local, folder_by(user, UserFolder::RoamingAppData)?)));
    let (local, roaming) = match folders {
        Ok(folders) => folders,
        Err(why) => return vec![why],
    };
    // SAFETY: an open token of the user's.
    if unsafe { ImpersonateLoggedOnUser(user.0) } == 0 {
        return vec![format!(
            "acting as the user: {}",
            std::io::Error::last_os_error()
        )];
    }
    // Before the files it leads to.
    let mut problems = match folder_by(user, UserFolder::Profile) {
        Ok(home) => forget_names(&home, &local.join(STATE), true),
        Err(why) => vec![why],
    };
    problems.extend(remove_files(
        &local,
        Path::new(STATE),
        &roaming,
        Path::new(MENU),
    ));
    problems.extend(remove_folder(&local, Path::new(TERMINAL)));
    match (
        Key::open(&USERS, sid),
        Key::open(&USERS, &format!("{sid}_Classes")),
    ) {
        (Ok(Some(own)), Ok(Some(classes))) => problems.extend(remove_keys(&own, &classes)),
        (Err(why), _) | (_, Err(why)) => problems.push(why),
        _ => {}
    }
    let name = container::name_for(sid);
    problems.extend(let_out(&name, &local, Path::new(STATE), true));
    // The kernel's container goes with the kernel, unless that was cut off.
    let _ = Container::remove(&name);
    // SAFETY: this thread took the user's rights above.
    if unsafe { RevertToSelf() } == 0 {
        // Going on as somebody else would give every later action the wrong rights.
        std::process::abort();
    }
    problems
}

/// Takes DSL's line out of the user's file for SSH, below `home`. `state` is DSL's folder of that user. With the
/// user's own rights (`is_users`) the file may be a link, as where they keep their settings elsewhere. The
/// system follows none for a user who is not signed in: a line that stays leads to no file, and SSH passes
/// over it.
pub fn forget_names(home: &Path, state: &Path, is_users: bool) -> Vec<String> {
    let file = home.join(ssh::USERS);
    let (folder, name) = ssh::USERS.split_once('/').unwrap_or(("", ssh::USERS));
    let held = match is_users {
        true => Ok(None),
        false => Pinned::open(home, Path::new(folder)),
    };
    let known = match (&held, is_users) {
        (Err(why), _) => return vec![why.to_string()],
        (Ok(None), false) => return Vec::new(),
        (_, true) => std::fs::metadata(&file),
        (_, false) => std::fs::symlink_metadata(&file),
    };
    if !known.is_ok_and(|known| known.is_file()) {
        return Vec::new();
    }
    let line = ssh::include(&ssh::names(state));
    let done = std::fs::read(&file).and_then(|before| {
        let after = ssh::without(&before, &line);
        match &held {
            _ if after == before => Ok(()),
            // DSL's line was all of it, so it was not there before.
            Ok(Some(held)) if after.is_empty() => held.remove(name),
            _ if after.is_empty() && !file.is_symlink() => std::fs::remove_file(&file),
            _ => std::fs::write(&file, after),
        }
    });
    let failed = done.err().map(|why| format!("{}: {why}", file.display()));
    failed.into_iter().collect()
}

fn remove_signed_out(sid: &str, profile: &Path) -> Vec<String> {
    let below = Path::new(LOCAL).join(STATE);
    let mut problems = forget_names(profile, &profile.join(&below), false);
    problems.extend(remove_files(profile, &below, profile, Path::new(PROGRAMS)));
    problems.extend(remove_folder(profile, &Path::new(LOCAL).join(TERMINAL)));
    let name = container::name_for(sid);
    problems.extend(let_out(&name, profile, &below, false));
    // This is the system's own of that name, which the line above made.
    let _ = Container::remove(&name);
    // Both files of the user's registry, held where they are as the folders are.
    let classes = Path::new(LOCAL).join(r"Microsoft\Windows");
    let hives = Pinned::open(profile, Path::new(""))
        .and_then(|own| Ok(own.zip(Pinned::open(profile, &classes)?)));
    let (own, classes) = match hives {
        Ok(Some(hives)) => hives,
        Ok(None) => return problems,
        Err(why) => return [problems, vec![why.to_string()]].concat(),
    };
    let removed = allow_loading().and_then(|()| {
        let own = Hive::load(&own.path().join("NTUSER.DAT"), LOADED)?;
        let classes = Hive::load(
            &classes.path().join("UsrClass.dat"),
            &format!("{LOADED}_Classes"),
        )?;
        Ok(remove_keys(&own.key, &classes.key))
    });
    match removed {
        Ok(more) => problems.extend(more),
        Err(why) => problems.push(why),
    }
    problems
}

/// Takes the container `name` out of who may use the distributions' folders, which are in the state
/// `below` in `root` or where the user chose. With the user's own rights (`is_users`) a folder is found as
/// DSL finds it. The system follows no link in the place of one, which may lead to what is not the user's.
pub fn let_out(name: &str, root: &Path, below: &Path, is_users: bool) -> Vec<String> {
    let below = below.join(KEPT[0]);
    let distributions = root.join(&below);
    // Held for the system until this is done.
    let held = match is_users {
        true => Ok(distributions.is_dir().then_some(None)),
        false => Pinned::open(root, &below).map(|held| held.map(Some)),
    };
    let _held = match held {
        Ok(Some(held)) => held,
        Ok(None) => return Vec::new(),
        Err(why) => return vec![why.to_string()],
    };
    let names = match names_in(&distributions) {
        Ok(names) if names.is_empty() => return Vec::new(),
        Ok(names) => names,
        Err(why) => return vec![format!("{}: {why}", distributions.display())],
    };
    let container = match Container::open(name) {
        Ok(container) => container,
        Err(why) => return vec![format!("the container {name}: {why}")],
    };
    let mut problems = Vec::new();
    for name in names {
        let entry = distributions.join(&name);
        let is_file = std::fs::symlink_metadata(&entry).is_ok_and(|known| known.is_file());
        let folder = match name.strip_suffix(layout::PLACE) {
            None if is_file => continue,
            None => entry,
            Some(_) if !is_file => continue,
            Some(_) => match std::fs::read_to_string(&entry) {
                Ok(text) => PathBuf::from(text.lines().next().unwrap_or_default()),
                Err(why) => {
                    problems.push(format!("{}: {why}", entry.display()));
                    continue;
                }
            },
        };
        for part in [layout::SYSTEM, layout::FILES, layout::OLD_DATA] {
            let part = folder.join(part);
            // Held where it is until its list is written.
            let held = match is_users {
                true => Ok(part.is_dir().then_some(None)),
                false => on_its_drive(&part).map(|held| held.map(Some)),
            };
            let done = match &held {
                Ok(None) => Ok(()),
                Ok(Some(_)) => container.expel(&part),
                Err(why) => Err(std::io::Error::new(why.kind(), why.to_string())),
            };
            if let Err(why) = done {
                problems.push(format!("{}: {why}", part.display()));
            }
        }
    }
    problems
}

fn names_in(folder: &Path) -> std::io::Result<Vec<String>> {
    std::fs::read_dir(folder)?
        .map(|entry| Ok(entry?.file_name().to_string_lossy().into_owned()))
        .collect()
}

/// The folder `path` of a drive of this computer's, held with every folder it is in; `None` when it is
/// not there.
fn on_its_drive(path: &Path) -> std::io::Result<Option<Pinned>> {
    let mut steps = path.components();
    let drive = steps.next().map(|step| match step {
        Component::Prefix(prefix) => matches!(prefix.kind(), Prefix::Disk(_)),
        _ => false,
    });
    if drive != Some(true) || steps.next() != Some(Component::RootDir) {
        return Err(std::io::Error::other("it is on no drive of this computer"));
    }
    let root: PathBuf = path.components().take(2).collect();
    Pinned::open(&root, steps.as_path())
}

/// Removes the start menu's entries that DSL's list names, and DSL's files but the distributions.
pub fn remove_files(root: &Path, state: &Path, menu: &Path, programs: &Path) -> Vec<String> {
    let state = match Pinned::open(root, state) {
        Ok(Some(state)) => state,
        Ok(None) => return Vec::new(),
        Err(why) => return vec![why.to_string()],
    };
    let mut problems = Vec::new();
    let mut said = |result: std::io::Result<()>| {
        if let Err(why) = result {
            problems.push(why.to_string());
        }
    };
    match Pinned::open(menu, programs) {
        Ok(Some(programs)) => {
            let apps = Pinned::open(state.path(), Path::new("apps"));
            let index = apps.ok().flatten().and_then(|apps| {
                // A link in its place would have the system read another file.
                let index = apps.path().join("index");
                let known = std::fs::symlink_metadata(&index).ok()?;
                let text = known.is_file().then(|| std::fs::read_to_string(index))?;
                text.ok()
            });
            for file in entries(&index.unwrap_or_default()) {
                said(programs.remove(&file));
            }
        }
        Ok(None) => {}
        Err(why) => said(Err(why)),
    }
    match state.names() {
        Ok(names) => {
            for name in names {
                if !KEPT.iter().any(|kept| name.eq_ignore_ascii_case(kept)) {
                    said(state.remove(&name));
                }
            }
        }
        Err(why) => said(Err(why)),
    }
    // Nobody has distributions to keep: neither the empty folder for them, nor the list. One that
    // cannot be read is not empty, and a link may lead to a drive that is not there now.
    let distributions = state.path().join(KEPT[0]);
    let none = match std::fs::symlink_metadata(&distributions) {
        Ok(known) if known.is_symlink() => false,
        Ok(_) => std::fs::read_dir(&distributions).is_ok_and(|mut all| all.next().is_none()),
        Err(why) => why.kind() == std::io::ErrorKind::NotFound,
    };
    if none {
        for kept in KEPT {
            said(state.remove(kept));
        }
    }
    state.remove_if_empty();
    problems
}

/// Removes a folder that is DSL's alone.
pub fn remove_folder(root: &Path, below: &Path) -> Vec<String> {
    let folder = match Pinned::open(root, below) {
        Ok(Some(folder)) => folder,
        Ok(None) => return Vec::new(),
        Err(why) => return vec![why.to_string()],
    };
    let names = match folder.names() {
        Ok(names) => names,
        Err(why) => return vec![why.to_string()],
    };
    let problems = names
        .iter()
        .filter_map(|name| folder.remove(name).err())
        .map(|why| why.to_string())
        .collect();
    folder.remove_if_empty();
    problems
}

/// The files of the start menu that DSL's list of its entries names. A name that is not one
/// file's is no entry's.
pub fn entries(index: &str) -> Vec<String> {
    index
        .lines()
        .filter_map(|line| line.split('\t').nth(2))
        .filter(|file| !file.is_empty() && !file.contains(['\\', '/', ':']))
        .map(|file| format!("{file}.lnk"))
        .collect()
}

/// Removes what DSL wrote in a user's registry, which `own` is, and in `classes`, where Windows
/// keeps what opens which files.
pub fn remove_keys(own: &Key, classes: &Key) -> Vec<String> {
    let mut problems = Vec::new();
    let mut said = |result: Result<(), String>| {
        if let Err(why) = result {
            problems.push(why);
        }
    };
    const APPS: &str = r"Software\DSL\Apps";
    let is_own = |id: &String| id.starts_with(DESKTOP_PREFIX);
    let apps = Key::open_to_read(own, APPS).ok().flatten();
    for id in apps.iter().flat_map(Key::keys).filter(is_own) {
        let types = format!(r"{id}\Capabilities\FileAssociations");
        let types = apps
            .as_ref()
            .and_then(|apps| Key::open_to_read(apps, &types).ok().flatten());
        for ending in types.iter().flat_map(Key::values) {
            if ending.starts_with('.') && !ending.contains('\\') {
                said(classes.remove_value(&format!(r"{ending}\OpenWithProgids"), &id));
            }
        }
        said(own.remove_value(r"Software\RegisteredApplications", &id));
    }
    drop(apps);
    for id in classes.keys().iter().filter(|id| is_own(id)) {
        said(classes.remove_tree(id));
    }
    said(own.remove_tree(r"Software\DSL"));
    problems
}

/// A user's registry, loaded from its file.
struct Hive {
    name: Vec<u16>,
    key: Key,
}

impl Hive {
    fn load(file: &Path, name: &str) -> Result<Hive, String> {
        // The registry follows no link in the place of the file itself.
        let known = std::fs::symlink_metadata(file);
        if !known.is_ok_and(|known| known.is_file()) {
            return Err(format!("{} is not a file", file.display()));
        }
        let name_wide = wide(name);
        // SAFETY: NUL-terminated text; it is unloaded when this value is dropped.
        let status = unsafe {
            RegLoadKeyW(
                HKEY_USERS,
                name_wide.as_ptr(),
                wide(&file.to_string_lossy()).as_ptr(),
            )
        };
        if status != ERROR_SUCCESS {
            let why = std::io::Error::from_raw_os_error(status as i32);
            return Err(format!("loading {}: {why}", file.display()));
        }
        match Key::open(&USERS, name) {
            Ok(Some(key)) => Ok(Hive {
                name: name_wide,
                key,
            }),
            other => {
                unload(&name_wide);
                let why = other.err().unwrap_or_default();
                Err(format!("opening the loaded {}: {why}", file.display()))
            }
        }
    }
}

impl Drop for Hive {
    fn drop(&mut self) {
        // It is unloaded only once nothing of it is open.
        self.key = Key::none();
        unload(&self.name);
    }
}

fn unload(name: &[u16]) {
    // SAFETY: NUL-terminated text, of what was loaded above.
    unsafe { RegUnLoadKeyW(HKEY_USERS, name.as_ptr()) };
}

/// Turns on the two privileges that loading a registry needs, which the system has.
fn allow_loading() -> Result<(), String> {
    let mut token = null_mut();
    let rights = TOKEN_ADJUST_PRIVILEGES | TOKEN_QUERY;
    // SAFETY: this process's own token, owned below.
    if unsafe { OpenProcessToken(GetCurrentProcess(), rights, &mut token) } == 0 {
        return Err(std::io::Error::last_os_error().to_string());
    }
    let token = OwnedHandle(token);
    for name in ["SeBackupPrivilege", "SeRestorePrivilege"] {
        let mut luid = LUID::default();
        // SAFETY: NUL-terminated text, an open token and one privilege.
        let turned = unsafe {
            LookupPrivilegeValueW(std::ptr::null(), wide(name).as_ptr(), &mut luid) != 0
                && AdjustTokenPrivileges(
                    token.0,
                    0,
                    &TOKEN_PRIVILEGES {
                        PrivilegeCount: 1,
                        Privileges: [LUID_AND_ATTRIBUTES {
                            Luid: luid,
                            Attributes: SE_PRIVILEGE_ENABLED,
                        }],
                    },
                    0,
                    null_mut(),
                    null_mut(),
                ) != 0
        };
        if !turned {
            return Err(format!("{name}: {}", std::io::Error::last_os_error()));
        }
    }
    Ok(())
}
