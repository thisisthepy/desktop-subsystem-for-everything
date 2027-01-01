//! Makes the places of [`super`] for a user, and says which variables lead a shell's programs there.

use std::fs;
use std::io::{self, ErrorKind};
use std::os::unix::fs::{chown, symlink, DirBuilderExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use super::windows::{x11_number, HOST, WAYLAND, X11_FOLDER};
use super::{
    display, environment, folder, has_displays, runtime, units, ENVIRONMENT, MAIN, RELAYED, USERS,
};
use crate::browser;
use crate::user::User;

/// Where a distribution's packages put the units of each user's own systemd.
const USER_UNITS: &str = "usr/lib/systemd/user";
/// Where systemd looks for units that no disk has.
const RUNTIME: &str = "/run/systemd/system";

/// `path` of the distribution whose files are at `root`.
fn at(root: &Path, path: &str) -> PathBuf {
    root.join(path.trim_start_matches('/'))
}

/// Whether the host has a desktop to show windows on.
pub fn host_has_a_desktop() -> bool {
    Path::new(HOST).exists()
}

/// Makes the folders of `user` in the distribution whose files are at `root`, with what has to be there before
/// systemd listens.
pub fn make_folders(root: &Path, user: &User, is_main: bool) -> io::Result<()> {
    let own = at(root, &folder(user.uid));
    fs::create_dir_all(at(root, USERS))?;
    own_folder(&own, user.uid, user.gid)?;
    if host_has_a_desktop() {
        let file = at(root, &format!("{}{ENVIRONMENT}", folder(user.uid)));
        write_new(&file, &environment(user.uid, is_main))?;
    }
    if is_main {
        lead(&at(root, USERS).join(MAIN), &user.uid.to_string())?;
    }
    lay_out(root, user.uid, user.gid, false)
}

/// A folder that is the user's alone. One that is there already stays.
fn own_folder(path: &Path, uid: u32, gid: u32) -> io::Result<()> {
    match fs::DirBuilder::new().mode(0o700).create(path) {
        Ok(()) => chown(path, Some(uid), Some(gid)),
        Err(why) if why.kind() == ErrorKind::AlreadyExists => Ok(()),
        Err(why) => Err(why),
    }
}

/// Has a file that others may read say `text`, never half of it.
fn write_new(path: &Path, text: &str) -> io::Result<()> {
    let new = path.with_extension("new");
    fs::write(&new, text)?;
    fs::set_permissions(&new, fs::Permissions::from_mode(0o644))?;
    fs::rename(new, path)
}

/// Has the link at `path` lead to `target` from now on, at no moment nowhere.
fn lead(path: &Path, target: &str) -> io::Result<()> {
    if fs::read_link(path).is_ok_and(|to| to == Path::new(target)) {
        return Ok(());
    }
    let new = path.with_extension("dsl-new");
    match fs::remove_file(&new) {
        Err(why) if why.kind() != ErrorKind::NotFound => return Err(why),
        _ => symlink(target, &new)?,
    }
    fs::rename(new, path)
}

/// Makes the user's folder for what runs, with the names that a program looks for in it. `anew` puts them in
/// place of what the user's own systemd listened at, once that has ended.
fn lay_out(root: &Path, uid: u32, gid: u32, anew: bool) -> io::Result<()> {
    let runtime = at(root, &runtime(uid));
    if let Some(all) = runtime.parent() {
        fs::create_dir_all(all)?;
    }
    own_folder(&runtime, uid, gid)?;
    let has = |unit: &str| root.join(USER_UNITS).join(unit).exists();
    for (name, _) in RELAYED.iter().filter(|(_, unit)| has(unit)) {
        let place = runtime.join(name);
        // Only in this folder of the user's, whose name is root's.
        if anew {
            let _ = fs::remove_file(&place);
        }
        match symlink(format!("{}/{name}", folder(uid)), place) {
            Err(why) if why.kind() != ErrorKind::AlreadyExists => return Err(why),
            _ => {}
        }
    }
    if host_has_a_desktop() {
        let place = format!("{}/{WAYLAND}", folder(shown_with(root, uid)));
        lead(&runtime.join(WAYLAND), &place)?;
    }
    Ok(())
}

/// The user whose apps the host opens, once that is known.
fn main_user(root: &Path) -> Option<u32> {
    let main = fs::read_link(at(root, USERS).join(MAIN)).ok()?;
    main.to_str()?.parse().ok()
}

/// Whose displays the apps of the user `uid` are shown on.
fn shown_with(root: &Path, uid: u32) -> u32 {
    match main_user(root) {
        Some(main) if !has_displays(uid, main == uid) => main,
        _ => uid,
    }
}

/// What the unit of a user's folder for what runs does, for the user of number `uid`.
pub fn lay_out_for(uid: &str, anew: bool) -> Result<(), String> {
    let number = uid
        .parse()
        .map_err(|_| format!("{uid:?} is no user's number"))?;
    let users = fs::read_to_string("/etc/passwd").unwrap_or_default();
    // Nobody but the user reaches it, whichever group it is of.
    let group = group_of(&users, number).unwrap_or(number);
    lay_out(Path::new("/"), number, group, anew).map_err(|why| why.to_string())
}

fn group_of(users: &str, uid: u32) -> Option<u32> {
    users.lines().find_map(|line| {
        let mut parts = line.split(':').skip(2);
        let is_it = parts.next()?.parse() == Ok(uid);
        parts.next().filter(|_| is_it)?.parse().ok()
    })
}

/// Whether systemd listens for the user `uid`.
fn is_listened(root: &Path, uid: u32) -> bool {
    let has = |uid, name: &str| at(root, &folder(uid)).join(name).exists();
    RELAYED.iter().all(|(name, _)| has(uid, name))
        && (!host_has_a_desktop() || has(shown_with(root, uid), WAYLAND))
}

/// Has all of it be there for `user`, in the distribution that this program runs in. It is there from the start for
/// root and for the user whose apps the host opens, so this only looks then. For another user systemd is told
/// once, and this returns when it listens.
pub fn prepare(user: &User, is_main: bool) -> io::Result<()> {
    let root = Path::new("/");
    let uid = user.uid;
    let is_known = !is_main || main_user(root) == Some(uid);
    let is_listened = is_listened(root, uid);
    if is_listened && is_known {
        return Ok(());
    }
    make_folders(root, user, is_main)?;
    if !is_listened {
        let units = units(uid, is_main);
        for (name, text) in &units {
            write_new(&Path::new(RUNTIME).join(name), text)?;
        }
        let sockets = units.iter().map(|(name, _)| name);
        let started = Command::new("systemctl")
            .arg("start")
            .args(sockets.filter(|name| name.ends_with(".socket")))
            .stdin(Stdio::null())
            .output()?;
        if !started.status.success() {
            let why = String::from_utf8_lossy(&started.stderr).trim().to_owned();
            return Err(io::Error::other(why));
        }
    }
    if !is_known && host_has_a_desktop() {
        // Another user had the first display until now.
        let own = format!("X{}", x11_number(uid));
        lead(&Path::new(X11_FOLDER).join("X0"), &own)?;
    }
    Ok(())
}

/// The variables by which the programs of a shell of `user` find all of it: only those that lead somewhere.
/// Root's apps are shown with those of the user whose apps the host opens, as in WSL.
pub fn variables(root: &Path, user: &User) -> Vec<(&'static str, String)> {
    let mut found = Vec::new();
    if fs::symlink_metadata(at(root, browser::PLACE)).is_ok() {
        found.push(("BROWSER", browser::PLACE.to_owned()));
    }
    let runtime = runtime(user.uid);
    if at(root, &runtime).is_dir() {
        found.push(("XDG_RUNTIME_DIR", runtime));
    }
    let shows = shown_with(root, user.uid);
    let place = format!("{}/{WAYLAND}", folder(shows));
    if at(root, &place).exists() {
        let wayland = if shows == user.uid {
            WAYLAND.to_owned()
        } else {
            place
        };
        found.push(("WAYLAND_DISPLAY", wayland));
        let is_main = main_user(root) == Some(shows);
        found.push(("DISPLAY", display(shows, is_main)));
        found.push(("XDG_SESSION_TYPE", "wayland".to_owned()));
        if Path::new("/dev/host-graphics").exists() {
            // The X server has no GPU, which Mesa takes for a reason not to use one for OpenGL.
            found.push(("LIBGL_KOPPER_DRI2", "1".to_owned()));
        }
    }
    let [(bus, unit), _] = RELAYED;
    let place = format!("{}/{bus}", folder(user.uid));
    if at(root, &place).exists() && root.join(USER_UNITS).join(unit).exists() {
        found.push(("DBUS_SESSION_BUS_ADDRESS", format!("unix:path={place}")));
    }
    if at(root, crate::proxy::PLACE).exists() {
        found.extend(crate::proxy::VARIABLES.map(|(name, value)| (name, value.to_owned())));
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::windows::MAIN_X11;
    use std::os::unix::fs::MetadataExt;

    struct Files(PathBuf);

    impl Files {
        fn new(name: &str) -> Files {
            let root =
                std::env::temp_dir().join(format!("dsl-session-{}-{name}", std::process::id()));
            let _ = fs::remove_dir_all(&root);
            fs::create_dir_all(root.join(USER_UNITS)).unwrap();
            Files(root)
        }

        /// What systemd's listening leaves to be seen.
        fn listen(&self, uid: u32, names: &[&str]) {
            for name in names {
                fs::write(at(&self.0, &folder(uid)).join(name), "").unwrap();
            }
        }
    }

    impl Drop for Files {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    /// A user of this name whose files this test may make.
    fn user(name: &str) -> User {
        let own = fs::metadata("/proc/self").unwrap();
        User {
            name: name.to_owned(),
            uid: own.uid(),
            gid: own.gid(),
            home: "/".into(),
            shell: "/bin/sh".into(),
        }
    }

    fn names(root: &Path, user: &User) -> Vec<&'static str> {
        let all = variables(root, user).into_iter();
        all.map(|(name, _)| name).collect()
    }

    #[test]
    fn l_fr6_a_shell_gets_only_the_variables_that_lead_somewhere() {
        let files = Files::new("variables");
        let ana = user("ana");
        assert!(variables(&files.0, &ana).is_empty());
        make_folders(&files.0, &ana, true).unwrap();
        assert_eq!(names(&files.0, &ana), ["XDG_RUNTIME_DIR"]);
        // A host without a desktop, and a distribution whose users have no D-Bus of their own.
        files.listen(ana.uid, &["bus", "pipewire-0"]);
        assert_eq!(names(&files.0, &ana), ["XDG_RUNTIME_DIR"]);
        fs::write(files.0.join(USER_UNITS).join("dbus.socket"), "").unwrap();
        let bus = "DBUS_SESSION_BUS_ADDRESS";
        assert_eq!(names(&files.0, &ana), ["XDG_RUNTIME_DIR", bus]);
        files.listen(ana.uid, &["wayland-0"]);
        let all = variables(&files.0, &ana);
        let value = |wanted: &str| {
            let found = all.iter().find(|(name, _)| *name == wanted);
            found.map(|(_, value)| value.clone()).unwrap()
        };
        assert_eq!(value("WAYLAND_DISPLAY"), "wayland-0");
        assert_eq!(value("DISPLAY"), MAIN_X11);
        assert_eq!(
            value(bus),
            format!("unix:path=/run/dsl/users/{}/bus", ana.uid)
        );
    }

    #[test]
    fn l_fr6_root_opens_windows_where_the_default_user_does_and_another_user_their_own() {
        let files = Files::new("root");
        let of = |uid| User {
            uid,
            ..user("anybody")
        };
        for uid in [1000, 1001] {
            fs::create_dir_all(at(&files.0, &folder(uid))).unwrap();
            files.listen(uid, &["wayland-0"]);
        }
        lead(&at(&files.0, USERS).join(MAIN), "1000").unwrap();
        let other = variables(&files.0, &of(1001));
        assert!(other.contains(&("WAYLAND_DISPLAY", WAYLAND.to_owned())));
        assert!(
            other.contains(&("DISPLAY", ":1101".to_owned())),
            "{other:?}"
        );

        let of_root = variables(&files.0, &of(0));
        let place = "/run/dsl/users/1000/wayland-0".to_owned();
        assert!(of_root.contains(&("WAYLAND_DISPLAY", place)), "{of_root:?}");
        assert!(of_root.contains(&("DISPLAY", MAIN_X11.to_owned())));
    }

    #[test]
    fn l_fr6_the_folder_for_what_runs_is_the_users_alone_and_leads_to_the_bus_again_after_a_login()
    {
        let files = Files::new("folder");
        fs::write(files.0.join(USER_UNITS).join("dbus.socket"), "").unwrap();
        let ana = user("ana");
        make_folders(&files.0, &ana, true).unwrap();
        let runtime = at(&files.0, &runtime(ana.uid));
        assert_eq!(fs::metadata(&runtime).unwrap().mode() & 0o777, 0o700);
        let bus = runtime.join("bus");
        let relayed = PathBuf::from(format!("/run/dsl/users/{}/bus", ana.uid));
        assert_eq!(fs::read_link(&bus).unwrap(), relayed);
        assert!(!runtime.join("pipewire-0").is_symlink());

        // The user's own systemd listens there itself, and a shell that opens meanwhile leaves it.
        fs::remove_file(&bus).unwrap();
        fs::write(&bus, "").unwrap();
        fs::write(runtime.join("kept"), "a program's").unwrap();
        lay_out(&files.0, ana.uid, ana.gid, false).unwrap();
        assert!(!bus.is_symlink());
        lay_out(&files.0, ana.uid, ana.gid, true).unwrap();
        assert_eq!(fs::read_link(&bus).unwrap(), relayed);
        assert!(runtime.join("kept").exists());
    }

    #[test]
    fn l_fr6_a_users_group_is_the_one_of_the_list() {
        let users = "root:x:0:0::/root:/bin/sh\nana:x:1000:100::/home/ana:/bin/sh\nodd\n";
        assert_eq!(group_of(users, 1000), Some(100));
        assert_eq!(group_of(users, 7), None);
    }
}
