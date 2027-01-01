//! The host's folders and drives in a distribution: each a mount of the host's own folder, so
//! there is no copy and nothing to bring up to date.
//!
//! The guest's first program makes the mounts, those the distribution starts with and those that
//! come while it runs ([`Shares::change`]). It holds another mount of the same file system, which
//! is at no place: the kernel does not unmount one that somebody holds, and the distribution
//! unmounts its own as it powers off, or when its user says so. One that is taken away is shut down
//! wherever the distribution has put it, not only unmounted: a file that is open in it gives an
//! error (EIO) from then on, and a page of one that a program has mapped ends the program as a
//! file cut short does (SIGBUS). Nothing is lost by that, since what a program wrote was the host's
//! at once.
//!
//! What the guest says of such a file (whose it is, its mode, its extended attributes) is kept by
//! the guest's kernel on the distribution's own disk, below [`RECORDS`]. The distribution's
//! programs see an empty folder there.

use std::ffi::{CStr, CString};
use std::fs::{File, Permissions};
use std::io::{self, Read};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{chown, MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};

use dsl_integration_protocol::shares::{plain, Place, Seen, DRIVES};

use crate::root::{path_of, Root};
use crate::user;

/// Where the kernel keeps what the guest says of the host's files, a folder for each mount.
const RECORDS: &str = "var/lib/dsl/files";

/// One folder of the host that the distribution sees.
#[derive(Debug)]
struct Made {
    seen: Seen,
    /// Where in the distribution it goes.
    at: String,
    /// The mount that goes there. Nobody holds it once it is in its place.
    placed: Option<OwnedFd>,
    /// Another one of the same file system, by which it is known wherever the first is.
    held: OwnedFd,
}

/// What one distribution sees of the host's.
#[derive(Debug)]
pub struct Shares {
    id: String,
    /// Where its files are for the guest's first program.
    root: PathBuf,
    /// Whose the host's files are there: its default user as it started, or the first one that
    /// was set up since.
    user: Mutex<String>,
    made: Mutex<Vec<Made>>,
    /// Ends once the distribution's first program runs, whose mounts are all there then.
    entered: Mutex<Option<File>>,
}

impl Shares {
    /// Makes the mounts that `words`, as the host says them, give the distribution `id`,
    /// whose files are at `root` and whose default user is `user`. Nobody sees them before [`Shares::place`]. One that cannot be
    /// made is said and left out: the distribution starts without it.
    pub fn make(root: &Path, id: &str, user: &str, words: &[&str]) -> Shares {
        let mut made = Vec::new();
        for seen in words.iter().filter_map(|word| Seen::parse(word)) {
            if seen.distribution() != id {
                continue;
            }
            match Root::open(root).and_then(|tree| make(root, &tree, user, seen.clone())) {
                Ok(one) => made.push(one),
                Err(error) => eprintln!("dsl-init: {id} does not see {seen:?}: {error}"),
            }
        }
        Shares {
            id: id.to_owned(),
            root: root.to_owned(),
            user: Mutex::new(user.to_owned()),
            made: Mutex::new(made),
            entered: Mutex::new(None),
        }
    }

    /// Puts them where they go. Called in the distribution's own namespace of mounts, before its
    /// first program.
    pub fn place(&self) {
        let id = &self.id;
        for one in self
            .made
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
        {
            // By its descriptor: a link the distribution has on the way leads nowhere else.
            let target = Root::open(&self.root)
                .and_then(|tree| tree.at(&one.at, libc::O_PATH | libc::O_DIRECTORY));
            let Some(mount) = &one.placed else { continue };
            if let Err(error) = target.and_then(|target| attach(mount, &target)) {
                say(&format!("{id} does not see {:?}: {error}", one.seen));
            }
        }
        // The mounts have the folder already; whoever is root in the distribution gets an empty
        // one, also when the first folder of the host comes later.
        let hidden = self.root.join(RECORDS);
        let flags = libc::MS_NOSUID | libc::MS_NODEV | libc::MS_NOEXEC | libc::MS_RDONLY;
        let done = prepare(&self.root)
            .and_then(|()| mount_at("none", &hidden, "tmpfs", flags, "size=0,mode=0700"));
        if let Err(error) = done {
            say(&format!("{} is open to {id}: {error}", hidden.display()));
        }
    }

    /// The process that puts the mounts in their places has them, and `entered` ends once it
    /// runs the distribution's first program. This one lets go of them.
    pub fn entering(&self, entered: File) {
        for one in &mut *self.made.lock().unwrap_or_else(PoisonError::into_inner) {
            one.placed = None;
        }
        *self.entered.lock().unwrap_or_else(PoisonError::into_inner) = Some(entered);
    }

    /// Takes the mounts of the words `removed` away and makes those of `added`, in the
    /// distribution whose first program is `systemd`. What could not be done is said together,
    /// after the rest was.
    pub fn change(&self, systemd: i32, removed: &[String], added: &[String]) -> Result<(), String> {
        let parse = |word: &String| Seen::parse(word).ok_or(format!("{word} is no folder"));
        let removed: Vec<Seen> = removed.iter().map(parse).collect::<Result<_, _>>()?;
        let added = added.iter().map(parse).collect::<Result<_, _>>()?;
        let made = self.made.lock().unwrap_or_else(PoisonError::into_inner);
        self.replace(made, systemd, &removed, added)
    }

    /// Has all that the distribution sees be `user`'s, in that user's home.
    pub fn give_to(&self, systemd: i32, user: &str) -> Result<(), String> {
        let made = self.made.lock().unwrap_or_else(PoisonError::into_inner);
        user.clone_into(&mut self.user.lock().unwrap_or_else(PoisonError::into_inner));
        let all: Vec<Seen> = made.iter().map(|one| one.seen.clone()).collect();
        self.replace(made, systemd, &all, all.clone())
    }

    fn replace(
        &self,
        mut made: MutexGuard<'_, Vec<Made>>,
        systemd: i32,
        removed: &[Seen],
        added: Vec<Seen>,
    ) -> Result<(), String> {
        let user = (self.user.lock().unwrap_or_else(PoisonError::into_inner)).clone();
        let mut failed: Vec<String> = Vec::new();
        for seen in removed {
            while let Some(at) = made.iter().position(|one| one.seen == *seen) {
                let one = made.swap_remove(at);
                // First that nothing of it is reached, wherever it is mounted, then its place.
                if let Err(why) = shut_down(&one.held) {
                    failed.push(format!("{}: {why}", one.at));
                }
                let gone = self
                    .wait_until_entered()
                    .and_then(|()| take_away(systemd, &one.held));
                if let Err(why) = gone {
                    failed.push(format!("{} stays, without files: {why}", one.at));
                }
            }
        }
        for seen in added {
            if made.iter().any(|one| one.seen == seen) {
                continue;
            }
            let done = self.wait_until_entered().and_then(|()| {
                // As the distribution's programs see it, with what they mounted.
                let tree = Root::open(Path::new(&format!("/proc/{systemd}/root")))?;
                let mut one = make(&self.root, &tree, &user, seen.clone())?;
                let target = tree.at(&one.at, libc::O_PATH | libc::O_DIRECTORY)?;
                if let Some(mount) = one.placed.take() {
                    within(systemd, || attach(&mount, &target))?;
                }
                Ok(one)
            });
            match done {
                Ok(one) => made.push(one),
                Err(why) => failed.push(format!("{} does not see {seen:?}: {why}", self.id)),
            }
        }
        if failed.is_empty() {
            Ok(())
        } else {
            Err(failed.join("; "))
        }
    }

    fn wait_until_entered(&self) -> io::Result<()> {
        let mut entered = self.entered.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(pipe) = &mut *entered {
            pipe.read_to_end(&mut Vec::new())?;
            *entered = None;
        }
        Ok(())
    }
}

/// Says a line without the lock of `eprintln!`, which another thread of the guest's first program
/// may have held as the new process was made of it.
fn say(line: &str) {
    let line = format!("dsl-init: {line}\n");
    // SAFETY: bytes that outlive the call. A console that takes nothing loses the line.
    unsafe { libc::write(libc::STDERR_FILENO, line.as_ptr().cast(), line.len()) };
}

fn prepare(root: &Path) -> io::Result<()> {
    let records = root.join(RECORDS);
    std::fs::create_dir_all(&records)?;
    std::fs::set_permissions(&records, Permissions::from_mode(0o700))
}

/// Makes the mount of `seen`, which is nowhere yet, and the folder it goes over. `root` is where
/// the distribution's files are, and `tree` the same with what is mounted there. It is the user
/// `name`'s.
fn make(root: &Path, tree: &Root, name: &str, seen: Seen) -> io::Result<Made> {
    prepare(root)?;
    let user = user::find(tree, name);
    let (folder, at) = match &seen {
        Seen::Drives { .. } => (DRIVES, "/mnt".to_owned()),
        Seen::Folder { folder, place, .. } => {
            let name = match place {
                Place::Standard(name) => user::standard_folder(tree, &user, name),
                Place::Named(name) => name.clone(),
            };
            let home = user.home.trim_end_matches('/');
            (folder.as_str(), format!("{home}/{name}"))
        }
    };
    if tree.at(&at, libc::O_PATH | libc::O_DIRECTORY).is_err() {
        make_folders(tree, &at, &user)?;
    }
    let records = root.join(RECORDS).join(folder);
    // What was taken away with things still in it, which the kernel only moves aside.
    match std::fs::remove_dir_all(records.join("gone")) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
        _ => std::fs::create_dir_all(&records)?,
    }
    std::fs::set_permissions(&records, Permissions::from_mode(0o700))?;
    let placed = new_mount(&[
        (c"source", folder),
        (c"uid", &user.uid.to_string()),
        (c"gid", &user.gid.to_string()),
        // Every file may be run, as in WSL: Windows has no such mark, and its programs are among them.
        (c"fmode", "0755"),
        (c"dmode", "0755"),
        (c"records", &records.to_string_lossy()),
        // Links are links, and one that names a place on a drive of the host leads to it below this.
        (c"links", "/mnt"),
    ])?;
    let held = another(&placed)?;
    Ok(Made {
        seen,
        at,
        placed: Some(placed),
        held,
    })
}

/// The kernel's numbers for its calls on mounts (`linux/mount.h`).
const FSOPEN_CLOEXEC: libc::c_uint = 1;
const FSCONFIG_SET_STRING: libc::c_uint = 1;
const FSCONFIG_CMD_CREATE: libc::c_uint = 6;
const FSMOUNT_CLOEXEC: libc::c_uint = 1;
const MOUNT_ATTR_NOSUID: libc::c_uint = 2;
const MOUNT_ATTR_NODEV: libc::c_uint = 4;
const MOVE_MOUNT_F_EMPTY_PATH: libc::c_uint = 4;
const MOVE_MOUNT_T_EMPTY_PATH: libc::c_uint = 0x40;
const OPEN_TREE_CLONE: libc::c_uint = 1;
const OPEN_TREE_CLOEXEC: libc::c_uint = libc::O_CLOEXEC as libc::c_uint;
/// `linux/fs.h`: shuts a file system down, with nothing written first.
const FS_IOC_SHUTDOWN: u32 = 0x8004_587d;
const FS_SHUTDOWN_FLAGS_NOLOGFLUSH: u32 = 2;

fn done(answer: libc::c_long) -> io::Result<libc::c_long> {
    if answer < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(answer)
    }
}

/// A mount of a folder of the host with these options, which is at no place yet.
fn new_mount(options: &[(&CStr, &str)]) -> io::Result<OwnedFd> {
    // SAFETY: a NUL-terminated name; the descriptor it gives is this caller's alone.
    let context = unsafe {
        let made = libc::syscall(libc::SYS_fsopen, c"hosted".as_ptr(), FSOPEN_CLOEXEC);
        OwnedFd::from_raw_fd(done(made)? as i32)
    };
    let set = |command: libc::c_uint, key: *const libc::c_char, value: *const libc::c_char| {
        // SAFETY: each is null where the command takes none, or NUL-terminated text that
        // outlives the call.
        done(unsafe {
            libc::syscall(
                libc::SYS_fsconfig,
                context.as_raw_fd(),
                command,
                key,
                value,
                0,
            )
        })
    };
    for (key, value) in options {
        let value = CString::new(*value)?;
        set(FSCONFIG_SET_STRING, key.as_ptr(), value.as_ptr())?;
    }
    set(FSCONFIG_CMD_CREATE, std::ptr::null(), std::ptr::null())?;
    let attributes = MOUNT_ATTR_NOSUID | MOUNT_ATTR_NODEV;
    // SAFETY: an open context; the descriptor it gives is this caller's alone.
    unsafe {
        let made = libc::syscall(
            libc::SYS_fsmount,
            context.as_raw_fd(),
            FSMOUNT_CLOEXEC,
            attributes,
        );
        Ok(OwnedFd::from_raw_fd(done(made)? as i32))
    }
}

/// Another mount of the file system of `mount`, which is at no place.
fn another(mount: &OwnedFd) -> io::Result<OwnedFd> {
    // SAFETY: an open mount and an empty NUL-terminated path; the descriptor it gives is this
    // caller's alone.
    unsafe {
        let made = libc::syscall(
            libc::SYS_open_tree,
            mount.as_raw_fd(),
            c"".as_ptr(),
            OPEN_TREE_CLONE | OPEN_TREE_CLOEXEC | libc::AT_EMPTY_PATH as libc::c_uint,
        );
        Ok(OwnedFd::from_raw_fd(done(made)? as i32))
    }
}

/// Puts `mount` over the folder `target`, which is in this thread's namespace of mounts.
fn attach(mount: &OwnedFd, target: &File) -> io::Result<()> {
    // SAFETY: two open descriptors, and two empty NUL-terminated paths.
    done(unsafe {
        libc::syscall(
            libc::SYS_move_mount,
            mount.as_raw_fd(),
            c"".as_ptr(),
            target.as_raw_fd(),
            c"".as_ptr(),
            MOVE_MOUNT_F_EMPTY_PATH | MOVE_MOUNT_T_EMPTY_PATH,
        )
    })
    .map(drop)
}

/// Takes the mounts of the file system of `held` from their places in the distribution whose
/// first program is `systemd`, wherever those are by now. There is none when the distribution
/// unmounted it itself.
fn take_away(systemd: i32, held: &OwnedFd) -> io::Result<()> {
    let device = File::open(format!("/proc/self/fd/{}", held.as_raw_fd()))?
        .metadata()?
        .dev();
    let tree = Root::open(Path::new(&format!("/proc/{systemd}/root")))?;
    let mounts = std::fs::read_to_string(format!("/proc/{systemd}/mountinfo"))?;
    for place in places(&mounts, device) {
        let folder = tree.at(&place, libc::O_PATH | libc::O_DIRECTORY)?;
        if folder.metadata()?.dev() != device {
            return Err(io::Error::other(format!(
                "something else is mounted over {place}"
            )));
        }
        within(systemd, || detach(&folder))?;
    }
    Ok(())
}

/// Where `mounts`, a process's `mountinfo`, has the whole of the file system `device`, the last
/// one mounted first.
fn places(mounts: &str, device: u64) -> Vec<String> {
    let device = format!("{}:{}", libc::major(device), libc::minor(device));
    mounts
        .lines()
        .rev()
        .filter_map(|line| {
            let mut words = line.split(' ').skip(2);
            let whole = words.next()? == device && words.next()? == "/";
            whole.then(|| words.next().map(plain)).flatten()
        })
        .collect()
}

/// Takes the mount that `folder` is the root of from its place in this thread's namespace of
/// mounts.
fn detach(folder: &File) -> io::Result<()> {
    // SAFETY: an open folder, and a NUL-terminated path: the folder this thread is in.
    unsafe {
        done(libc::fchdir(folder.as_raw_fd()).into())?;
        done(libc::umount2(c".".as_ptr(), libc::MNT_DETACH).into()).map(drop)
    }
}

/// Shows what is mounted at `from` in this program's namespace at the folder `at` too, in the distribution
/// whose first program is `systemd`. The folder is made when it is not there, and is an empty one.
pub fn show(systemd: i32, from: &Path, at: &str) -> io::Result<()> {
    let tree = Root::open(Path::new(&format!("/proc/{systemd}/root")))?;
    let device = mounted_at(from)?;
    let mounts = std::fs::read_to_string(format!("/proc/{systemd}/mountinfo"))?;
    if all_places(&mounts, &device).iter().any(|place| place == at) {
        return Ok(());
    }
    let flags = libc::O_PATH | libc::O_DIRECTORY;
    if tree.at(at, flags).is_err() {
        make_folders(&tree, at, &user::or_root("", user::ROOT))?;
    }
    let target = tree.at(at, flags)?;
    if std::fs::read_dir(path_of(&target))?.next().is_some() {
        return Err(io::Error::other(format!(
            "{at} is there already, and is not empty"
        )));
    }
    let mount = another(&File::open(from)?.into())?;
    within(systemd, || attach(&mount, &target))
}

/// Unmounts what is mounted at `from` in this program's namespace wherever the distribution has it whose first
/// program is `systemd`. An error is of the kind [`io::ErrorKind::ResourceBusy`] while a program there uses
/// it, and then it is mounted there still. The folder `at` goes with it when it is empty.
pub fn unshow(systemd: i32, from: &Path, at: &str) -> io::Result<()> {
    let device = mounted_at(from)?;
    let mounts = std::fs::read_to_string(format!("/proc/{systemd}/mountinfo"))?;
    for place in all_places(&mounts, &device) {
        let place = CString::new(place)?;
        within(systemd, || {
            // SAFETY: a NUL-terminated path.
            done(unsafe { libc::umount2(place.as_ptr(), libc::UMOUNT_NOFOLLOW) }.into()).map(drop)
        })?;
    }
    let tree = Root::open(Path::new(&format!("/proc/{systemd}/root")))?;
    if let Some((parent, name)) = at.rsplit_once('/') {
        let parent = tree.at(parent, libc::O_PATH | libc::O_DIRECTORY)?;
        // One with something in it stays.
        let _ = std::fs::remove_dir(format!("{}/{name}", path_of(&parent)));
    }
    Ok(())
}

/// The number of the file system that is mounted at `at` in this program's namespace, as a `mountinfo` has it.
/// What a file says of itself is another one with Btrfs.
fn mounted_at(at: &Path) -> io::Result<String> {
    let mounts = std::fs::read_to_string("/proc/self/mountinfo")?;
    let place = at.to_str().and_then(|at| number_at(&mounts, at));
    place.ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::NotFound,
            format!("nothing is at {}", at.display()),
        )
    })
}

fn number_at(mounts: &str, at: &str) -> Option<String> {
    let mut found = None;
    for line in mounts.lines() {
        let mut words = line.split(' ').skip(2);
        let (number, place) = (words.next()?, words.nth(1).map(plain)?);
        if place == at {
            found = Some(number.to_owned());
        }
    }
    found
}

/// Where `mounts` has anything of the file system `number`, the last one mounted first.
fn all_places(mounts: &str, number: &str) -> Vec<String> {
    let one = |line: &str| {
        let mut words = line.split(' ').skip(2);
        (words.next()? == number).then(|| words.nth(1).map(plain))?
    };
    mounts.lines().rev().filter_map(one).collect()
}

/// Has the kernel reach nothing of the mount's file system any more, wherever it is mounted and
/// whoever has a file of it.
fn shut_down(mount: &OwnedFd) -> io::Result<()> {
    let folder = File::open(format!("/proc/self/fd/{}", mount.as_raw_fd()))?;
    // SAFETY: the call reads one number, which outlives it.
    let shut = done(
        unsafe {
            libc::ioctl(
                folder.as_raw_fd(),
                FS_IOC_SHUTDOWN as _,
                &FS_SHUTDOWN_FLAGS_NOLOGFLUSH,
            )
        }
        .into(),
    );
    match shut {
        Err(error) if error.raw_os_error() == Some(libc::EBUSY) => Err(io::Error::other(
            "a program still holds memory of a file in it, which the host has back when that ends",
        )),
        shut => shut.map(drop),
    }
}

/// Runs `run` in the namespace of mounts of the process `systemd`, on a thread of its own: a
/// thread that went there does not come back.
fn within(systemd: i32, run: impl FnOnce() -> io::Result<()> + Send) -> io::Result<()> {
    let space = File::open(format!("/proc/{systemd}/ns/mnt"))?;
    let enter = move || {
        // SAFETY: plain calls on this thread and an open namespace. A thread that shares its
        // current folder with others may not change its namespace.
        unsafe {
            done(libc::unshare(libc::CLONE_FS).into())?;
            done(libc::setns(space.as_raw_fd(), libc::CLONE_NEWNS).into())?;
        }
        run()
    };
    std::thread::scope(|scope| {
        std::thread::Builder::new()
            .name("mounting".into())
            .spawn_scoped(scope, enter)?
            .join()
            .unwrap_or_else(|_| Err(io::Error::other("the thread that mounts ended")))
    })
}

/// Makes the folders of `at` that are not there, as the user's.
fn make_folders(tree: &Root, at: &str, user: &user::User) -> io::Result<()> {
    let mut done = String::new();
    for name in at.split('/').filter(|name| !name.is_empty()) {
        let parent = tree.at(
            if done.is_empty() { "/" } else { &done },
            libc::O_PATH | libc::O_DIRECTORY,
        )?;
        let made = format!("{}/{name}", path_of(&parent));
        done = format!("{done}/{name}");
        match std::fs::create_dir(&made) {
            Ok(()) => chown(&made, Some(user.uid), Some(user.gid))?,
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

fn mount_at(
    source: &str,
    target: &Path,
    kind: &str,
    flags: libc::c_ulong,
    options: &str,
) -> io::Result<()> {
    let source = CString::new(source)?;
    let target = CString::new(target.as_os_str().as_bytes())?;
    let kind = CString::new(kind)?;
    let options = CString::new(options)?;
    // SAFETY: every pointer is a NUL-terminated string that outlives the call.
    let done = unsafe {
        libc::mount(
            source.as_ptr(),
            target.as_ptr(),
            kind.as_ptr(),
            flags,
            options.as_ptr().cast(),
        )
    };
    if done == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn l_fr16_a_disk_is_found_wherever_it_is_mounted() {
        let mounts = "22 1 0:20 / / rw - overlay overlay rw\n\
                      40 22 259:1 / /media/a\\040disk rw - ext4 /dev/sda1 rw\n\
                      41 22 259:1 /x /srv/x rw - ext4 /dev/sda1 rw\n\
                      42 22 259:2 / /media/other rw - ext4 /dev/sda2 rw\n";
        assert_eq!(number_at(mounts, "/media/a disk").as_deref(), Some("259:1"));
        assert_eq!(number_at(mounts, "/media"), None);
        assert_eq!(all_places(mounts, "259:1"), ["/srv/x", "/media/a disk"]);
    }

    #[test]
    fn x_fr21_the_places_of_a_folder_of_the_host_are_found() {
        let mounts = "\
22 1 0:30 / / rw,relatime - overlay overlay rw,lowerdir=/a
40 22 0:41 / /home/ana/My\\040Work rw,nosuid,nodev - hosted dsl-0 rw
41 22 0:42 / /mnt rw,nosuid,nodev - hosted dsx-drives rw
42 22 0:41 /inner /srv/part rw,nosuid,nodev - hosted dsl-0 rw
43 22 0:41 / /srv/whole rw,nosuid,nodev - hosted dsl-0 rw
";
        let found = places(mounts, libc::makedev(0, 41));
        assert_eq!(found, ["/srv/whole", "/home/ana/My Work"]);
        assert!(places(mounts, libc::makedev(0, 4)).is_empty());
    }

    #[test]
    fn x_fr21_a_folder_is_made_where_the_host_folder_goes() {
        let folder = std::env::temp_dir().join(format!("dsl-shares-{}", std::process::id()));
        std::fs::create_dir_all(folder.join("home/ana")).unwrap();
        let tree = Root::open(&folder).unwrap();
        // SAFETY: these cannot fail.
        let (uid, gid) = unsafe { (libc::getuid(), libc::getgid()) };
        let ana = user::User {
            name: "ana".into(),
            uid,
            gid,
            home: "/home/ana".into(),
            shell: "/bin/bash".into(),
        };
        make_folders(&tree, "/home/ana/work/내 폴더", &ana).unwrap();
        assert!(folder.join("home/ana/work/내 폴더").is_dir());
        std::fs::remove_dir_all(folder).unwrap();
    }
}
