//! The disks of the host that the user has the distribution have: images and devices that somebody else made
//! (`dsl mount`).
//!
//! The kernel makes a disk of what the host lends it, and a file system of it is mounted once in the first
//! namespace, at [`DISKS`]. Every system of the distribution has it at `/media/<name>`, one that starts
//! later too, and the disk itself in its `/dev`.
//!
//! A disk may answer slowly, and a journal may have to be gone through first. So a process of its own does
//! each of these things, one after another, and the guest's first program hears its end as that of any
//! other child.

use std::collections::VecDeque;
use std::ffi::CString;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::net::Shutdown;
use std::os::fd::{AsFd, AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::fs::{FileTypeExt, MetadataExt};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use dsl_base_protocol::types::{AttachDisk, DetachDisk, DiskDone};
use dsl_base_protocol::{decode, encode, Body};
use dsl_integration::root::{path_of, Root};
use dsl_integration::shares::{show, unshow};

use crate::disks;
use crate::file_systems::{self, Found, LOOKED_AT, READ_ONLY};
use crate::sys;

/// Where they are mounted for the guest's first program, each by its name.
const DISKS: &str = "/disks";

/// The word with which this program is run once more for one of them.
pub const DISK: &str = "attached-disk";

/// What such a process is to do.
#[derive(Debug, Clone, PartialEq)]
pub enum Task {
    Attach(AttachDisk),
    Detach(DetachDisk),
    /// A system came up, whose first process this is: it is shown what there is.
    Show(libc::pid_t),
}

/// The one process that does something, and what comes after it.
#[derive(Default)]
pub struct Tasks {
    waiting: VecDeque<Task>,
    working: Option<Working>,
    /// Whether there was a disk at all. Without one there is nothing to show to a system.
    any: bool,
    /// Where the kernel says that a disk has other partitions than before, from the first disk on.
    news: Option<OwnedFd>,
}

struct Working {
    pid: libc::pid_t,
    task: Task,
    /// Where it says how that went.
    said: UnixStream,
}

/// The answer to `task` when nobody else gives one.
fn failed(task: &Task, why: String) -> Option<DiskDone> {
    let (request, left) = match task {
        Task::Attach(asked) => (asked.request, Vec::new()),
        Task::Detach(asked) => (asked.request, asked.names.clone()),
        Task::Show(_) => {
            eprintln!("dsl-init: a system does not see the host's disks: {why}");
            return None;
        }
    };
    Some(DiskDone {
        request,
        failure: why,
        left,
        ..DiskDone::default()
    })
}

impl Tasks {
    pub fn add(&mut self, task: Task) {
        if matches!(task, Task::Attach(_)) && !self.any {
            self.any = true;
            self.news = hear_of_disks()
                .inspect_err(|why| eprintln!("dsl-init: new partitions are not seen: {why}"))
                .ok();
        }
        if self.any || !matches!(task, Task::Show(_)) {
            self.waiting.push_back(task);
        }
    }

    /// What is waited for until the kernel says something of a disk.
    pub fn fd(&self) -> libc::c_int {
        self.news.as_ref().map_or(-1, |news| news.as_raw_fd())
    }

    /// The kernel said something. A program of a system, `systems` being their first processes, may have
    /// partitioned a disk: each has the partitions in its `/dev` then. What this program does itself with a
    /// disk is seen to as it does it.
    pub fn heard(&mut self, systems: &[libc::pid_t]) {
        let Some(news) = &self.news else {
            return;
        };
        let mut is_of_disk = false;
        let mut bytes = [0u8; 8192];
        loop {
            // SAFETY: an open socket, and room of the length given.
            let length = unsafe {
                libc::recv(
                    news.as_raw_fd(),
                    bytes.as_mut_ptr().cast(),
                    bytes.len(),
                    libc::MSG_DONTWAIT,
                )
            };
            match usize::try_from(length) {
                Ok(length) => is_of_disk |= tells_of_partition(&bytes[..length]),
                // Some of it was lost, and may have been of a disk. The next ones come.
                Err(_) if io::Error::last_os_error().raw_os_error() == Some(libc::ENOBUFS) => {
                    is_of_disk = true;
                }
                Err(_) => break,
            }
        }
        let own = self.working.as_ref().map(|one| &one.task);
        if !is_of_disk || matches!(own, Some(Task::Attach(_) | Task::Detach(_))) {
            return;
        }
        for systemd in systems {
            let again = Task::Show(*systemd);
            if !self.waiting.contains(&again) {
                self.waiting.push_back(again);
            }
        }
    }

    /// Begins the next one when none is done now, for the systems whose first processes are `systems`. While
    /// a system starts it has what is mounted here for a moment, so nothing is taken away then. Gives the
    /// answer of one that could not begin.
    pub fn go_on(&mut self, systems: &[libc::pid_t], one_starts: bool) -> Vec<DiskDone> {
        let mut answers = Vec::new();
        while self.working.is_none() {
            if one_starts && matches!(self.waiting.front(), Some(Task::Detach(_))) {
                break;
            }
            let Some(task) = self.waiting.pop_front() else {
                break;
            };
            match begin(&task, systems) {
                Ok((pid, said)) => self.working = Some(Working { pid, task, said }),
                Err(why) => answers.extend(failed(&task, why.to_string())),
            }
        }
        answers
    }

    /// The child `pid` ended. `None` when it was none of these, and else the answer for the host, if there
    /// is one.
    pub fn ended(&mut self, pid: libc::pid_t) -> Option<Option<DiskDone>> {
        let mut done = self.working.take_if(|one| one.pid == pid)?;
        let mut said = Vec::new();
        // All it said is there: it has ended. What is still open says nothing more.
        let _ = done.said.set_nonblocking(true);
        let _ = done.said.read_to_end(&mut said);
        Some(match (decode(&said), &done.task) {
            (_, Task::Show(_)) => None,
            (Ok(Body::DiskDone(answer)), _) => Some(answer),
            _ => failed(&done.task, "the guest did not do it".to_owned()),
        })
    }
}

/// A socket on which the kernel says what devices come and go.
fn hear_of_disks() -> io::Result<OwnedFd> {
    let kind = libc::SOCK_DGRAM | libc::SOCK_CLOEXEC | libc::SOCK_NONBLOCK;
    // SAFETY: plain values; the descriptor it gives is this caller's alone.
    let socket = unsafe {
        let made = libc::socket(libc::AF_NETLINK, kind, libc::NETLINK_KOBJECT_UEVENT);
        if made < 0 {
            return Err(io::Error::last_os_error());
        }
        OwnedFd::from_raw_fd(made)
    };
    // SAFETY: plain data, for which zero is the start.
    let mut own: libc::sockaddr_nl = unsafe { std::mem::zeroed() };
    own.nl_family = libc::AF_NETLINK as libc::sa_family_t;
    // What the kernel itself says.
    own.nl_groups = 1;
    // SAFETY: an open socket and an address of the size given.
    let bound = unsafe {
        libc::bind(
            socket.as_raw_fd(),
            (&raw const own).cast(),
            size_of_val(&own) as libc::socklen_t,
        )
    };
    match bound {
        0 => Ok(socket),
        _ => Err(io::Error::last_os_error()),
    }
}

/// Whether the kernel says in `event` that a partition of one of these disks came or went.
fn tells_of_partition(event: &[u8]) -> bool {
    let mut words = event.split(|byte| *byte == 0);
    let is_partition = words.clone().any(|word| word == b"DEVTYPE=partition");
    is_partition && words.any(|word| word.starts_with(b"DEVNAME=sd"))
}

/// Starts the process that does `task`. It is this program once more, in the same namespaces.
fn begin(task: &Task, systems: &[libc::pid_t]) -> io::Result<(libc::pid_t, UnixStream)> {
    let (mut said, says) = UnixStream::pair()?;
    let (body, systems) = match task {
        Task::Attach(asked) => (Body::AttachDisk(asked.clone()), systems),
        Task::Detach(asked) => (Body::DetachDisk(asked.clone()), systems),
        // One message stands for it, which no host sends so.
        Task::Show(systemd) => (
            Body::AttachDisk(AttachDisk::default()),
            std::slice::from_ref(systemd),
        ),
    };
    let child = Command::new(std::env::current_exe()?)
        .arg(DISK)
        .args(systems.iter().map(|pid| pid.to_string()))
        .stdin(Stdio::from(OwnedFd::from(says)))
        .spawn()?;
    said.write_all(&encode(body))?;
    said.shutdown(Shutdown::Write)?;
    Ok((child.id() as libc::pid_t, said))
}

/// The whole of that process.
pub fn main() -> ! {
    let done = run();
    if let Err(why) = &done {
        eprintln!("dsl-init: a disk of the host: {why}");
    }
    std::process::exit(i32::from(done.is_err()));
}

fn run() -> io::Result<()> {
    let numbers = std::env::args().skip(2).map(|word| word.parse());
    let systems: Vec<libc::pid_t> = numbers
        .collect::<Result<_, _>>()
        .map_err(io::Error::other)?;
    let mut host = UnixStream::from(io::stdin().as_fd().try_clone_to_owned()?);
    let mut asked = Vec::new();
    host.read_to_end(&mut asked)?;
    let answer = match decode(&asked).map_err(io::Error::other)? {
        Body::AttachDisk(asked) if asked.disk.is_empty() => show_all(&systems),
        Body::AttachDisk(asked) => attach(&asked, &systems),
        Body::DetachDisk(asked) => detach(&asked, &systems),
        _ => return Err(io::ErrorKind::InvalidInput.into()),
    };
    host.write_all(&encode(Body::DiskDone(answer)))
}

/// Shows the system `systems` all that is there. What cannot be shown is said, and the rest is.
fn show_all(systems: &[libc::pid_t]) -> DiskDone {
    let mounted = fs::read_dir(DISKS).into_iter().flatten().flatten();
    let mounted: Vec<PathBuf> = mounted.map(|entry| entry.path()).collect();
    for systemd in systems {
        for disk in all_disks() {
            let nodes = nodes_of(&disk);
            nodes
                .iter()
                .for_each(|node| report(&disk, make_node(*systemd, node)));
            report(&disk, remove_others(*systemd, &disk, &nodes));
        }
        for from in &mounted {
            let name = from.file_name().unwrap_or_default().to_string_lossy();
            report(&name, show(*systemd, from, &place_of(&name)));
        }
    }
    DiskDone::default()
}

fn report(name: &str, done: io::Result<()>) {
    if let Err(why) = done {
        eprintln!("dsl-init: {name} is not seen in a system: {why}");
    }
}

/// Where a system has what is called `name`.
fn place_of(name: &str) -> String {
    format!("/media/{name}")
}

/// The disks that were attached: the kernel has no others that are called so.
fn all_disks() -> Vec<String> {
    let all = fs::read_dir("/sys/block").into_iter().flatten().flatten();
    let names = all.filter_map(|entry| entry.file_name().into_string().ok());
    names.filter(|name| name.starts_with("sd")).collect()
}

/// The partitions of `disk`, in the order of their numbers.
fn partitions(disk: &str) -> Vec<(u32, String)> {
    let inside = fs::read_dir(Path::new("/sys/block").join(disk));
    let one = |entry: fs::DirEntry| {
        let number = fs::read_to_string(entry.path().join("partition")).ok()?;
        Some((
            number.trim().parse().ok()?,
            entry.file_name().into_string().ok()?,
        ))
    };
    let mut all: Vec<_> = inside
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(one)
        .collect();
    all.sort_unstable();
    all
}

fn nodes_of(disk: &str) -> Vec<String> {
    let parts = partitions(disk).into_iter().map(|(_, name)| name);
    std::iter::once(disk.to_owned()).chain(parts).collect()
}

/// The folder `/dev` of the system whose first process is `systemd`.
fn devices_of(systemd: libc::pid_t) -> io::Result<File> {
    let tree = Root::open(Path::new(&format!("/proc/{systemd}/root")))?;
    tree.at("/dev", libc::O_PATH | libc::O_DIRECTORY)
}

/// Gives that system the disk or the partition `node` in its `/dev`, for its root.
fn make_node(systemd: libc::pid_t, node: &str) -> io::Result<()> {
    let about = fs::metadata(Path::new("/dev").join(node))?;
    if !about.file_type().is_block_device() {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let folder = devices_of(systemd)?;
    let name = CString::new(node)?;
    // SAFETY: an open folder and a NUL-terminated name.
    let made = unsafe {
        libc::mknodat(
            folder.as_raw_fd(),
            name.as_ptr(),
            libc::S_IFBLK | 0o600,
            about.rdev() as libc::dev_t,
        )
    };
    match made {
        0 => Ok(()),
        _ => match io::Error::last_os_error() {
            why if why.kind() == io::ErrorKind::AlreadyExists => Ok(()),
            why => Err(why),
        },
    }
}

/// Takes the partitions of `disk` out of that system's `/dev` which it has no longer.
fn remove_others(systemd: libc::pid_t, disk: &str, nodes: &[String]) -> io::Result<()> {
    // Kept open for as long as its path is used.
    let devices = devices_of(systemd)?;
    let folder = path_of(&devices);
    for entry in fs::read_dir(&folder)? {
        let Ok(name) = entry?.file_name().into_string() else {
            continue;
        };
        let number = name.strip_prefix(disk);
        let is_part = number.is_some_and(|it| it.bytes().all(|byte| byte.is_ascii_digit()));
        if is_part && !nodes.contains(&name) {
            fs::remove_file(format!("{folder}/{name}"))?;
        }
    }
    Ok(())
}

fn remove_node(systemd: libc::pid_t, node: &str) -> io::Result<()> {
    fs::remove_file(format!("{}/{node}", path_of(&devices_of(systemd)?)))
}

fn attach(asked: &AttachDisk, systems: &[libc::pid_t]) -> DiskDone {
    let is_new = !asked.folder.is_empty();
    let done = attached(asked, systems, is_new);
    let partitions = nodes_of(&asked.disk).split_off(1);
    let failure = match done {
        Ok(()) => String::new(),
        Err(why) => {
            if is_new {
                // Whoever asks again begins anew.
                let nodes = nodes_of(&asked.disk);
                for (systemd, node) in all_of(systems, &nodes) {
                    let _ = remove_node(systemd, node);
                }
                let _ = disks::detach(&asked.disk);
            }
            why
        }
    };
    DiskDone {
        request: asked.request,
        failure,
        partitions,
        ..DiskDone::default()
    }
}

/// Each of `nodes` with each of `systems`.
fn all_of<'a>(
    systems: &'a [libc::pid_t],
    nodes: &'a [String],
) -> impl Iterator<Item = (libc::pid_t, &'a String)> {
    let with = move |systemd: &libc::pid_t| {
        let systemd = *systemd;
        nodes.iter().map(move |node| (systemd, node))
    };
    systems.iter().flat_map(with)
}

fn attached(asked: &AttachDisk, systems: &[libc::pid_t], is_new: bool) -> Result<(), String> {
    if is_new {
        disks::attach(&asked.disk, &asked.folder, asked.only_read)
            .map_err(|why| format!("the disk is not opened: {why}"))?;
        for (systemd, node) in all_of(systems, &nodes_of(&asked.disk)) {
            make_node(systemd, node).map_err(|why| format!("/dev/{node}: {why}"))?;
        }
    }
    if asked.bare {
        return Ok(());
    }
    let node = chosen(&partitions(&asked.disk), asked.partition, &asked.disk)?;
    let source = Path::new("/dev").join(&node);
    let kind = match asked.kind.as_str() {
        "" => found(&source)?,
        kind => kind.to_owned(),
    };
    let (mut bits, own) = file_systems::options(&asked.options);
    if asked.only_read {
        bits |= READ_ONLY;
    }
    let at = Path::new(DISKS).join(&asked.name);
    fs::create_dir_all(&at).map_err(|why| why.to_string())?;
    let done = sys::mount(
        &source.to_string_lossy(),
        &at,
        &kind,
        bits as libc::c_ulong,
        &own,
    );
    let done = done.map_err(|why| match why.raw_os_error() {
        _ if !knows(&kind) => format!("DSL's kernel has no file system {kind}"),
        _ => format!("{node} is not mounted as {kind}: {}", said(&why)),
    });
    let shown = done.and_then(|()| {
        let place = place_of(&asked.name);
        let one = |systemd: &libc::pid_t| show(*systemd, &at, &place);
        let shown = systems
            .iter()
            .try_for_each(one)
            .map_err(|why| format!("{place}: {why}"));
        shown.inspect_err(|_| {
            for systemd in systems {
                let _ = unshow(*systemd, &at, &place);
            }
            let _ = unmount(&at);
        })
    });
    shown.inspect_err(|_| drop(fs::remove_dir(&at)))
}

/// Why the kernel did not do it, without what was tried.
fn said(why: &io::Error) -> String {
    let text = why.to_string();
    match text.rsplit_once(": ") {
        Some((_, why)) => why.to_owned(),
        None => text,
    }
}

fn knows(kind: &str) -> bool {
    let all = fs::read_to_string("/proc/filesystems").unwrap_or_default();
    all.lines()
        .any(|line| line.trim_start_matches("nodev").trim() == kind)
}

/// What of `disk` is mounted, which has the partitions `parts`, when partition `wanted` was named, or none (0).
fn chosen(parts: &[(u32, String)], wanted: u32, disk: &str) -> Result<String, String> {
    let list = || {
        let all: Vec<String> = parts.iter().map(|(number, _)| number.to_string()).collect();
        all.join(", ")
    };
    match (wanted, parts) {
        (0, []) => Ok(disk.to_owned()),
        // Nobody else could be meant.
        (0, [(_, only)]) => Ok(only.clone()),
        (0, _) => Err(format!(
            "it has the partitions {}; name one with --partition",
            list()
        )),
        (wanted, _) => match parts.iter().find(|(number, _)| *number == wanted) {
            Some((_, name)) => Ok(name.clone()),
            None if parts.is_empty() => Err("it has no partitions".to_owned()),
            None => Err(format!("it has no partition {wanted}, but {}", list())),
        },
    }
}

/// The file system that is at `source`.
fn found(source: &Path) -> Result<String, String> {
    let read = || {
        let mut first = Vec::new();
        File::open(source)?
            .take(LOOKED_AT as u64)
            .read_to_end(&mut first)?;
        io::Result::Ok(first)
    };
    let first = read().map_err(|why| format!("{}: {why}", source.display()))?;
    match file_systems::kind(&first) {
        Some(Found::FileSystem(kind)) => Ok(kind.to_owned()),
        Some(Found::Other(what)) => Err(what.to_owned()),
        None => Err(
            "it has no file system that is known here; name one with --type, or use --bare"
                .to_owned(),
        ),
    }
}

/// Unmounts what is at `at` here. An error is of the kind [`io::ErrorKind::ResourceBusy`] while it is used.
fn unmount(at: &Path) -> io::Result<()> {
    // SAFETY: a NUL-terminated path.
    match unsafe { libc::umount2(sys::c_path(at).as_ptr(), libc::UMOUNT_NOFOLLOW) } {
        0 => {
            let _ = fs::remove_dir(at);
            Ok(())
        }
        _ => Err(io::Error::last_os_error()),
    }
}

/// Returns once all that was written to the file system at `at` is on its disk.
fn sync(at: &Path) -> io::Result<()> {
    let open = File::open(at)?;
    // SAFETY: an open folder.
    match unsafe { libc::syncfs(open.as_raw_fd()) } {
        0 => Ok(()),
        _ => Err(io::Error::last_os_error()),
    }
}

fn detach(asked: &DetachDisk, systems: &[libc::pid_t]) -> DiskDone {
    let mut answer = DiskDone {
        request: asked.request,
        left: asked.names.clone(),
        ..DiskDone::default()
    };
    let busy = |what: &str, why: io::Error| match why.kind() {
        io::ErrorKind::ResourceBusy => {
            format!("a program of the distribution still uses {what}")
        }
        _ => format!("{what}: {why}"),
    };
    for name in &asked.names {
        let (at, place) = (Path::new(DISKS).join(name), place_of(name));
        if let Err(why) = sync(&at) {
            answer.warning = format!("not all that was written last is on the disk: {why}");
        }
        for (count, systemd) in systems.iter().enumerate() {
            if let Err(why) = unshow(*systemd, &at, &place) {
                answer.failure = busy(&place, why);
                // It is as before in the systems that did not have it any more.
                for systemd in &systems[..count] {
                    report(name, show(*systemd, &at, &place));
                }
                return answer;
            }
        }
        if let Err(why) = unmount(&at) {
            for systemd in systems {
                report(name, show(*systemd, &at, &place));
            }
            answer.failure = busy(&place, why);
            return answer;
        }
        answer.left.retain(|left| left != name);
    }
    let nodes = nodes_of(&asked.disk);
    match disks::detach(&asked.disk) {
        // It is gone, as is asked.
        Err(why) if why.kind() != io::ErrorKind::NotFound => {
            answer.failure = busy(&format!("/dev/{}", asked.disk), why);
        }
        _ => {
            for (systemd, node) in all_of(systems, &nodes) {
                let _ = remove_node(systemd, node);
            }
        }
    }
    answer
}

/// In a new system's namespace of mounts, which began as a copy of the first one: what is mounted there is
/// not kept by it.
pub fn forget() {
    for entry in fs::read_dir(DISKS).into_iter().flatten().flatten() {
        sys::unmount(&entry.path());
    }
}

/// Nothing runs any more: every disk has what was written to it, and the host has it back.
pub fn end() {
    for entry in fs::read_dir(DISKS).into_iter().flatten().flatten() {
        if let Err(why) = unmount(&entry.path()) {
            eprintln!("dsl-init: {}: {why}", entry.path().display());
        }
    }
    for disk in all_disks() {
        let Err(why) = disks::detach(&disk) else {
            continue;
        };
        eprintln!("dsl-init: {disk} is still in use: {why}");
        // What it was given is on it all the same.
        let synced = File::open(Path::new("/dev").join(&disk)).and_then(|disk| disk.sync_all());
        if let Err(why) = synced {
            eprintln!("dsl-init: {disk}: {why}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn l_fr16_the_only_partition_is_meant_when_none_is_named() {
        let parts = |numbers: &[u32]| -> Vec<(u32, String)> {
            numbers
                .iter()
                .map(|one| (*one, format!("sda{one}")))
                .collect()
        };
        assert_eq!(chosen(&[], 0, "sda").unwrap(), "sda");
        assert_eq!(chosen(&parts(&[1]), 0, "sda").unwrap(), "sda1");
        assert_eq!(chosen(&parts(&[1, 2]), 2, "sda").unwrap(), "sda2");
        let why = chosen(&parts(&[1, 5]), 0, "sda").unwrap_err();
        assert!(why.contains("1, 5") && why.contains("--partition"), "{why}");
        assert!(chosen(&parts(&[1]), 3, "sda")
            .unwrap_err()
            .contains("no partition 3"));
        assert!(chosen(&[], 1, "sda").unwrap_err().contains("no partitions"));
    }

    #[test]
    fn l_fr16_a_partition_that_comes_later_is_heard_of() {
        let part = b"add@/devices/platform/hosted/block/sda/sda1\0ACTION=add\0SUBSYSTEM=block\0\
                     DEVNAME=sda1\0DEVTYPE=partition\0";
        assert!(tells_of_partition(part));
        let disk = b"change@/x\0ACTION=change\0DEVNAME=sda\0DEVTYPE=disk\0";
        assert!(!tells_of_partition(disk));
        assert!(!tells_of_partition(
            b"add@/x\0DEVNAME=loop0p1\0DEVTYPE=partition\0"
        ));
        assert!(!tells_of_partition(b""));
    }

    #[test]
    fn l_fr16_nothing_is_taken_away_while_a_system_starts() {
        let mut tasks = Tasks::default();
        tasks.add(Task::Detach(DetachDisk::default()));
        assert!(tasks.go_on(&[], true).is_empty());
        assert!(tasks.working.is_none());
        assert_eq!(tasks.waiting.len(), 1);
        // A system that came up is shown nothing while there was never a disk.
        tasks.add(Task::Show(1));
        assert_eq!(tasks.waiting.len(), 1);
    }

    #[test]
    fn l_fr16_a_disk_that_nobody_could_take_away_is_mounted_as_before() {
        let asked = DetachDisk {
            request: 3,
            disk: "sda".into(),
            names: vec!["a".into(), "b".into()],
        };
        let answer = failed(&Task::Detach(asked), "no process".into()).unwrap();
        assert_eq!((answer.request, answer.left.len()), (3, 2));
        assert_eq!(answer.failure, "no process");
        assert_eq!(failed(&Task::Show(1), "x".into()), None);
    }
}
