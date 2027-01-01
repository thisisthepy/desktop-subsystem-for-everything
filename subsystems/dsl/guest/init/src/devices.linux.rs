//! What a distribution's own files say of the devices in its `/dev`: whose each is, and who may open it.
//!
//! systemd starts a program twice for that (`systemd-tmpfiles`), and everything else of a start waits for
//! both. A distribution's lines are few and only name an owner and a mode, so the guest's first program,
//! which makes `/dev` anyway, does as they say while it does so. The lines are read at each start from
//! wherever the distribution has them. Where one asks for more than that, or is not understood here in
//! full, nothing is changed and systemd does all of it as on any computer.

use std::collections::BTreeMap;
use std::ffi::CString;
use std::fs::{self, Permissions};
use std::io;
use std::os::unix::fs::{chown, FileTypeExt, PermissionsExt};
use std::path::{Path, PathBuf};

use crate::distribution::follow;
use crate::sys::c_path;

/// Where systemd's programs look for the folder of their lines. Of two files with one name, that of the first
/// counts.
const PLACES: [&str; 4] = ["etc", "run", "usr/local/lib", "usr/lib"];

/// The folder with the lines about devices.
const FOLDER: &str = "tmpfiles.d";

/// Where systemd finds more lines for the same program, in files whose names begin with its own.
pub const CREDENTIALS: [&str; 8] = [
    "etc/credstore",
    "etc/credstore.encrypted",
    "run/credstore",
    "run/credstore.encrypted",
    "usr/local/lib/credstore",
    "usr/local/lib/credstore.encrypted",
    "usr/lib/credstore",
    "usr/lib/credstore.encrypted",
];

/// A line that gives the devices of a name an owner and a mode, where there are any.
#[derive(Debug, PartialEq, Eq)]
struct Rule {
    /// It may stand for several, as in a shell.
    name: CString,
    mode: Option<u32>,
    user: Option<String>,
    group: Option<String>,
}

/// What one device is to be.
#[derive(Debug, PartialEq, Eq)]
struct Change {
    path: PathBuf,
    user: Option<u32>,
    group: Option<u32>,
    mode: Option<u32>,
}

/// Does what the files of the distribution at `root` say of its `/dev`, whose kernel is `release`, or says why
/// that is left to systemd. Nothing is changed then.
pub fn settle(root: &Path, release: &str) -> Result<(), String> {
    for change in changes(root, release)? {
        let done = chown(&change.path, change.user, change.group).and_then(|()| {
            let mode = change.mode.map(Permissions::from_mode);
            mode.map_or(Ok(()), |mode| fs::set_permissions(&change.path, mode))
        });
        done.map_err(|why| format!("{}: {why}", change.path.display()))?;
    }
    Ok(())
}

fn changes(root: &Path, release: &str) -> Result<Vec<Change>, String> {
    // A kernel with modules has a list of devices beside them, which a program makes more lines of.
    for lib in ["lib", "usr/lib"] {
        let list = format!("{lib}/modules/{release}/modules.devname");
        if in_root(root, &list)?.is_some() {
            return Err(format!("/{list} names devices"));
        }
    }
    for folder in CREDENTIALS {
        for name in names(root, folder)? {
            if name.starts_with("tmpfiles.") {
                return Err(format!("/{folder}/{name} may name devices"));
            }
        }
    }
    let mut rules = Vec::new();
    for file in files(root, FOLDER)?.into_values() {
        let text = fs::read(&file).map_err(|why| format!("{}: {why}", file.display()))?;
        for line in String::from_utf8_lossy(&text).lines() {
            rules.extend(rule(line)?);
        }
    }
    let (users, groups) = (ids(root, "etc/passwd")?, ids(root, "etc/group")?);
    let mut changes = Vec::new();
    devices(root, Path::new("dev"), &mut |path, is_device| {
        let name = c_path(&Path::new("/").join(path));
        let mut of = rules.iter().filter(|rule| matches(&rule.name, &name));
        let Some(rule) = of.next() else {
            return Ok(());
        };
        let shown = path.display();
        if of.next().is_some() || !is_device {
            return Err(format!("/{shown} is no device with one line of its own"));
        }
        let number = |list: &str, name: &Option<String>| match name {
            Some(name) => match id_of(list, name) {
                Some(id) => Ok(Some(id)),
                None => Err(format!("/{shown} is to be of {name}, who is not listed")),
            },
            None => Ok(None),
        };
        changes.push(Change {
            path: root.join(path),
            user: number(&users, &rule.user)?,
            group: number(&groups, &rule.group)?,
            mode: rule.mode,
        });
        Ok(())
    })?;
    Ok(changes)
}

/// The files with lines in the folders `of` of the distribution at `root`, by their names.
pub fn files(root: &Path, of: &str) -> Result<BTreeMap<String, PathBuf>, String> {
    let mut files = BTreeMap::new();
    for place in PLACES {
        let folder = format!("{place}/{of}");
        for name in names(root, &folder)? {
            if !name.ends_with(".conf") || files.contains_key(&name) {
                continue;
            }
            let place = in_root(root, &format!("{folder}/{name}"))?;
            let place = place.ok_or_else(|| format!("/{folder}/{name} is gone"))?;
            let file = match fs::read_link(&place) {
                // How one is turned off.
                Ok(target) if target == Path::new("/dev/null") => target,
                Ok(_) => return Err(format!("/{folder}/{name} is a link")),
                Err(_) => place,
            };
            files.insert(name, file);
        }
    }
    Ok(files)
}

/// The names in the distribution's folder `folder`, none where there is no such folder.
fn names(root: &Path, folder: &str) -> Result<Vec<String>, String> {
    let failed = |why: io::Error| format!("/{folder}: {why}");
    let Some(place) = in_root(root, &format!("{folder}/."))? else {
        return Ok(Vec::new());
    };
    let mut names = Vec::new();
    for file in fs::read_dir(place).map_err(failed)? {
        let name = file.map_err(failed)?.file_name();
        names.push(name.to_string_lossy().into_owned());
    }
    Ok(names)
}

/// Where the distribution's file `path` is, once the links to the folder it is in are followed as its own
/// programs do.
fn in_root(root: &Path, path: &str) -> Result<Option<PathBuf>, String> {
    // The last name of what is asked about is not followed, so a folder is asked about with one more.
    let (path, folder) = match path.strip_suffix("/.") {
        Some(folder) => (format!("{folder}/any"), true),
        None => (path.to_owned(), false),
    };
    let real = follow(root, Path::new(&path)).map_err(|why| format!("/{path}: {why}"))?;
    let mut place = root.join(real);
    if folder {
        place.pop();
    }
    match fs::symlink_metadata(&place) {
        Ok(_) => Ok(Some(place)),
        Err(why)
            if [io::ErrorKind::NotFound, io::ErrorKind::NotADirectory].contains(&why.kind()) =>
        {
            Ok(None)
        }
        Err(why) => Err(format!("{}: {why}", place.display())),
    }
}

/// What `line` says of the devices, if it is about them.
fn rule(line: &str) -> Result<Option<Rule>, String> {
    let line = line.trim();
    if line.is_empty() || line.starts_with('#') {
        return Ok(None);
    }
    let mut words = line.split_whitespace();
    let (kind, path) = (words.next().unwrap_or(""), words.next().unwrap_or(""));
    let more = || Err(format!("the line \"{line}\" is not for here"));
    // Quoted words may hold anything, and a path may begin with something that stands for another.
    if [kind, path]
        .iter()
        .any(|word| word.contains(['"', '\'', '\\']))
        || path.starts_with("/%")
    {
        return more();
    }
    let parts: Vec<&str> = path
        .split('/')
        .filter(|part| !matches!(*part, "" | "."))
        .collect();
    if !path.starts_with('/') || (parts.first() != Some(&"dev") && !parts.contains(&"..")) {
        return Ok(None);
    }
    let is_plain = kind
        .strip_prefix('z')
        .is_some_and(|flags| flags.chars().all(|flag| matches!(flag, '!' | '-')));
    if !is_plain || parts.contains(&"..") || path.contains(['%', '{']) {
        return more();
    }
    let mut word = || words.next().filter(|word| *word != "-");
    let (mode, user, group) = (word(), word(), word());
    let mode = match mode {
        Some(mode) => match u32::from_str_radix(mode, 8) {
            Ok(bits) if bits <= 0o7777 && !mode.starts_with('+') => Some(bits),
            _ => return more(),
        },
        None => None,
    };
    // Quoted, with something that stands for another, or for a new file alone.
    let is_name = |name: &&str| !name.contains(['"', '\'', '\\', '%', ':']);
    if ![user, group].iter().flatten().all(is_name) {
        return more();
    }
    let name = CString::new(format!("/{}", parts.join("/")));
    Ok(Some(Rule {
        name: name.map_err(|_| format!("the line \"{line}\" is not text"))?,
        mode,
        user: user.map(str::to_owned),
        group: group.map(str::to_owned),
    }))
}

/// Whether `name` is one of those that `pattern` stands for.
fn matches(pattern: &CString, name: &CString) -> bool {
    let flags = libc::FNM_PATHNAME | libc::FNM_PERIOD;
    // SAFETY: both are NUL-terminated and live through the call.
    unsafe { libc::fnmatch(pattern.as_ptr(), name.as_ptr(), flags) == 0 }
}

/// Tells `found` of all that is in `folder` of `root`, and whether each is a device.
fn devices(
    root: &Path,
    folder: &Path,
    found: &mut dyn FnMut(&Path, bool) -> Result<(), String>,
) -> Result<(), String> {
    let failed = |why: io::Error| format!("/{}: {why}", folder.display());
    for entry in fs::read_dir(root.join(folder)).map_err(failed)? {
        let entry = entry.map_err(failed)?;
        let path = folder.join(entry.file_name());
        let kind = entry.file_type().map_err(failed)?;
        found(&path, kind.is_char_device() || kind.is_block_device())?;
        if kind.is_dir() {
            devices(root, &path, found)?;
        }
    }
    Ok(())
}

/// The text of a list of users or groups.
fn ids(root: &Path, list: &str) -> Result<String, String> {
    match in_root(root, list)? {
        Some(file) if !file.is_symlink() => {
            let text = fs::read(&file).map_err(|why| format!("/{list}: {why}"))?;
            Ok(String::from_utf8_lossy(&text).into_owned())
        }
        _ => Err(format!("/{list} is not a file")),
    }
}

/// The number that `list` gives the user or the group `name`, which may be a number itself.
fn id_of(list: &str, name: &str) -> Option<u32> {
    let mut lines = list.lines().map(|line| line.split(':'));
    let listed = lines.find_map(|mut words| {
        (words.next() == Some(name)).then(|| words.nth(1).and_then(|id| id.parse().ok()))
    });
    listed.unwrap_or_else(|| name.parse().ok())
}

/// The kernel's release, by which the folder of its modules is called.
pub fn release() -> io::Result<String> {
    let text = fs::read_to_string("/proc/sys/kernel/osrelease")?;
    Ok(text.trim().to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The lines that Ubuntu 24.04 and 26.04 have of devices.
    const PUBLISHERS: &str = "\
# This file adds permissions on top of static-nodes.conf generated by
z /dev/snd/seq      0660 - audio -
z /dev/snd/timer    0660 - audio -
z /dev/loop-control 0660 - disk  -
z /dev/net/tun      0666 - -     -
z /dev/fuse         0666 - -     -
z /dev/vfio/vfio    0666 - -     -
z /dev/kvm          0660 - kvm -
z /dev/vhost-net    0660 - kvm -
z /dev/vhost-vsock  0660 - kvm -
";
    const TPM: &str = "\
z /dev/tpm[0-9]*   0660 tss root
z /dev/tpmrm[0-9]* 0660 tss tss
d /var/lib/tpm     0755 tss tss
";
    const RELEASE: &str = "1.2.3";

    /// The files of a distribution. Making a device needs root, so none is in its `/dev`.
    struct Files(PathBuf);

    impl Files {
        fn new(name: &str) -> Files {
            let base = std::env::temp_dir().join(format!("dsl-dev-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&base);
            let files = Files(base);
            fs::create_dir_all(files.0.join("dev/snd")).unwrap();
            files.write(
                "etc/passwd",
                "root:x:0:0::/root:/bin/sh\ntss:x:106:112::/:\n",
            );
            files.write("etc/group", "root:x:0:\ndisk:x:6:\naudio:x:29:\n");
            files.write(
                "usr/lib/tmpfiles.d/static-nodes-permissions.conf",
                PUBLISHERS,
            );
            files.write("usr/lib/tmpfiles.d/tpm-udev.conf", TPM);
            files
        }

        fn write(&self, path: &str, text: &str) {
            let path = self.0.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }

        fn changes(&self) -> Result<Vec<Change>, String> {
            changes(&self.0, RELEASE)
        }
    }

    impl Drop for Files {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn said(line: &str) -> Rule {
        rule(line).unwrap().unwrap()
    }

    #[test]
    fn l_fr3_the_publishers_lines_of_devices_are_understood() {
        let lines = PUBLISHERS.lines().chain(TPM.lines());
        let rules: Vec<_> = lines.filter_map(|line| rule(line).unwrap()).collect();
        assert_eq!(rules.len(), 11);
        assert_eq!(
            rules[0],
            Rule {
                name: c"/dev/snd/seq".into(),
                mode: Some(0o660),
                user: None,
                group: Some("audio".into()),
            }
        );
        assert_eq!((rules[3].mode, &rules[3].group), (Some(0o666), &None));
        assert_eq!(rules[9].user.as_deref(), Some("tss"));
        // The owner of one that names none stays, and so does its mode.
        let bare = said("z! //dev/./null");
        assert_eq!((bare.name.as_c_str(), bare.mode), (c"/dev/null", None));
    }

    #[test]
    fn l_fr3_a_line_that_asks_for_more_is_left_to_systemd() {
        for line in [
            "c! /dev/mine 0600 root root - 10:200",
            "L+ /dev/mine - - - - /run/mine",
            "d /dev/mine 0755 root root -",
            "Z /dev/snd 0660 root audio -",
            "a+ /dev/snd/seq - - - - u:me:rw",
            "z+ /dev/null 0666",
            "z /dev/%H 0660",
            "z /dev/{a,b} 0660",
            "z /dev/null ~0660",
            "z /dev/null :0660 - -",
            "z /dev/null 0666 :me -",
            "z /dev/null rw",
            "z \"/dev/null\" 0666",
            "z /run/../dev/null 0666",
            "z /%H/null 0666",
        ] {
            assert!(rule(line).is_err(), "{line}");
        }
        for line in [
            "",
            "  # z /dev/null 0600",
            "d /run/user 0755 root root -",
            "d %t/mine 0755",
            "z /developers 0755",
            "L /etc/mine - - - - ../dev/null",
        ] {
            assert_eq!(rule(line), Ok(None), "{line}");
        }
    }

    #[test]
    fn l_fr3_a_line_is_for_the_devices_its_name_stands_for() {
        let is_for =
            |line: &str, name: &str| matches(&said(line).name, &CString::new(name).unwrap());
        let tpm = "z /dev/tpm[0-9]* 0660 tss root";
        assert!(is_for(tpm, "/dev/tpm0") && is_for(tpm, "/dev/tpm10"));
        assert!(!is_for(tpm, "/dev/tpmrm0") && !is_for(tpm, "/dev/tpm0/a"));
        assert!(!is_for("z /dev/snd/seq", "/dev/snd/seq2"));
    }

    #[test]
    fn l_fr3_the_files_of_the_first_folder_count_and_a_name_that_is_not_there_changes_nothing() {
        let files = Files::new("files");
        // None of what they name is in this one.
        assert_eq!(files.changes(), Ok(vec![]));
        // What is there and no device is systemd's to look at.
        files.write("dev/snd/seq", "");
        assert!(files.changes().is_err());
        // One of the same name takes the place of the publisher's, and a link to nothing turns it off.
        let own = "etc/tmpfiles.d/static-nodes-permissions.conf";
        files.write(own, "z /dev/kvm 0666\n");
        assert_eq!(files.changes(), Ok(vec![]));
        fs::remove_file(files.0.join(own)).unwrap();
        std::os::unix::fs::symlink("/dev/null", files.0.join(own)).unwrap();
        assert_eq!(files.changes(), Ok(vec![]));
        // The user asks for a device of their own.
        files.write(
            "etc/tmpfiles.d/mine.conf",
            "c /dev/mine 0600 - - - 10:200\n",
        );
        assert!(files.changes().is_err());
        fs::remove_file(files.0.join("etc/tmpfiles.d/mine.conf")).unwrap();
        assert_eq!(files.changes(), Ok(vec![]));
    }

    #[test]
    fn l_fr3_lines_from_elsewhere_are_left_to_systemd() {
        for path in [
            "etc/credstore/tmpfiles.extra",
            "usr/lib/credstore.encrypted/tmpfiles.extra",
            "usr/lib/modules/1.2.3/modules.devname",
        ] {
            let files = Files::new("elsewhere");
            files.write(path, "");
            assert!(files.changes().is_err(), "{path}");
        }
    }

    #[test]
    fn l_fr3_an_owner_is_found_by_name_or_number() {
        let groups = "root:x:0:\ndisk:x:6:me\nbroken\n";
        assert_eq!(id_of(groups, "disk"), Some(6));
        assert_eq!(id_of(groups, "44"), Some(44));
        assert_eq!(id_of(groups, "kvm"), None);
    }
}
