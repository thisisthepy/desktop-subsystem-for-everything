//! One distribution: its file systems, its namespaces and the start of its systemd.
//!
//! Its root is made of layers, the first of which that has a file wins:
//!
//! 1. what the user and the distribution's own tools wrote, in files of the host's
//!    ([`crate::user_files`]);
//! 2. the files DSL adds, in memory and made anew at each start;
//! 3. the publisher's user space, on a disk nobody writes (EROFS). Its files are read as the
//!    host's own pages, so every distribution shares the host's one cache.
//!
//! So a file the publisher shipped keeps its bytes for good, and everything that changes is with
//! the user's files.

use std::ffi::OsString;
use std::fs;
use std::io::{self, Read, Write};
use std::os::fd::{AsFd, AsRawFd, OwnedFd};
use std::os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt};
use std::os::unix::net::{UnixDatagram, UnixStream};
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};

use dsl_base_protocol::files::STORES;
use dsl_base_protocol::settings::{effective, host_name_of, is_desktop, with_name_of, ROOT};
use dsl_base_protocol::types::{DistributionMemory, Settings, WindowsPrograms};
use dsl_integration::browser;
use dsl_integration::door::{Door, DOOR};
use dsl_integration::root::Root;
use dsl_integration::session::prepare::make_folders;
use dsl_integration::shares::Shares;
use dsl_integration::tree::Tree;
use dsl_integration::user::{self, User};
use dsl_integration_protocol::shares::Seen;
use dsl_integration_protocol::{FILES_LINK, LINK};

use crate::devices;
use crate::disks;
use crate::formats;
use crate::jobs::Place;
use crate::programs::Programs;
use crate::services::{self, Layers};
use crate::settings;
use crate::sys::{self, c_path, fail, mount};
use crate::units::{self, Entry};
use crate::user_files;

/// Where each distribution's file systems are, in the first namespace.
const DISTRIBUTIONS: &str = "/distros";

/// Where the kernel has the groups of processes, one of which is each distribution's.
const GROUPS: &str = "/sys/fs/cgroup";

/// The programs of DSL's parts, in the guest's first files.
const PARTS: &str = "/dsl";

/// The file systems of a distribution, by the names of their folders, the one its programs see
/// first.
const FILE_SYSTEMS: [&str; 4] = ["root", "added", "data", "system"];

/// The word with which this program is run once more to mount a distribution's disks.
pub const MOUNT: &str = "mount-disks";

/// Beside the folder of what the distribution's programs write, for the kernel's use. The first start
/// makes it.
const WORK: &str = "work";

pub struct Distribution<'a> {
    pub id: &'a str,
    /// What the user chose for it on the host.
    pub chosen: &'a Settings,
    /// Whether the guest and the host are the same system.
    pub sandbox: bool,
    /// Whether its system comes to the host in pieces.
    pub in_pieces: bool,
    /// What it sees of the host's folders, as words.
    pub shares: &'a [String],
    /// What it needs to run programs of the host's, from one that has them for it.
    pub programs: Option<&'a WindowsPrograms>,
    /// The host's time zone, by each of its names.
    pub time_zone: &'a [String],
    /// The host's name, empty without one.
    pub host_name: &'a str,
    /// Whether the host has a proxy.
    pub has_proxy: bool,
    /// The name that was set for the distribution of a desktop with files of its own.
    pub distribution_host_name: Option<&'a str>,
    /// The distributions that run already, or whose disks are being mounted.
    pub others: &'a [String],
    /// Whether its systemd says on the console what it starts.
    pub shown: bool,
}

/// A distribution that was started.
pub struct Started {
    /// Its systemd, which is the first process of a namespace of process numbers of its own.
    pub systemd: libc::pid_t,
    /// Where that says it is up.
    pub notify: UnixDatagram,
    /// What it sees of the host's.
    pub shares: Shares,
    /// Where it asks for programs of the host's, on one that has them for it.
    pub programs: Option<Programs>,
    /// What its own file says of its settings.
    pub first: Settings,
    /// Whether it has the host's time zone, also when that changes.
    pub follows_time_zone: bool,
    /// Whether it goes by the host's proxy, also when that comes or goes.
    pub follows_proxy: bool,
    /// Its settings when it is called as the host is, also when that changes.
    pub follows_host_name: Option<Settings>,
    /// Its default user as it starts.
    pub user: String,
    /// Where its programs ask the host.
    pub asks: Door,
}

/// A process that mounts the disks of a distribution, which is not started before it ended.
pub struct Mounting {
    pub pid: libc::pid_t,
    /// Where it says why it could not.
    said: UnixStream,
}

impl Mounting {
    /// Begins to mount the disks of the distribution `id`. The first start makes a file system for
    /// what the user will write, which takes a while, so a process of its own does it: its end is
    /// a child's end as any other, and nobody waits for it here. It is this program once more and
    /// no copy of this process, whose other threads may hold locks that a copy would wait for.
    pub fn begin(id: &str) -> io::Result<Mounting> {
        Mounting::run(MOUNT, id)
    }

    /// Begins to write the distribution `id` to a tarball ([`crate::export`]), for which its disks are
    /// mounted as for a start.
    pub fn begin_export(id: &str) -> io::Result<Mounting> {
        Mounting::run(crate::export::EXPORT, id)
    }

    fn run(what: &str, id: &str) -> io::Result<Mounting> {
        let (said, says) = UnixStream::pair()?;
        said.set_nonblocking(true)?;
        let child = Command::new(std::env::current_exe()?)
            .args([what, id])
            .stdin(Stdio::from(OwnedFd::from(says)))
            .spawn()?;
        Ok(Mounting {
            pid: child.id() as libc::pid_t,
            said,
        })
    }

    /// One of a process `pid` that said `why`.
    #[cfg(test)]
    pub fn of(pid: libc::pid_t, why: &str) -> Mounting {
        let (said, mut says) = UnixStream::pair().unwrap();
        says.write_all(why.as_bytes()).unwrap();
        Mounting { pid, said }
    }

    /// How it went, once the process ended with `status`.
    pub fn end(mut self, status: libc::c_int) -> Result<(), String> {
        if status == 0 {
            return Ok(());
        }
        let mut why = Vec::new();
        // All it said is there: it has ended. What is still open says nothing more.
        let _ = self.said.read_to_end(&mut why);
        match String::from_utf8_lossy(&why).trim() {
            "" => Err(format!("its disks were not mounted ({status:#x})")),
            why => Err(why.to_owned()),
        }
    }
}

/// The whole of the process that [`Mounting::begin`] makes. It is in the namespaces of the guest's
/// first program, which has what is mounted here.
pub fn mount_main(id: &str) -> ! {
    let done = mount_disks(id, &Path::new(DISTRIBUTIONS).join(id));
    if let Err(why) = &done {
        let said = io::stdin().as_fd().try_clone_to_owned();
        let _ = said.and_then(|said| fs::File::from(said).write_all(why.to_string().as_bytes()));
    }
    std::process::exit(i32::from(done.is_err()));
}

/// Mounts the publisher's user space and the user's files, below `place`.
fn mount_disks(id: &str, place: &Path) -> io::Result<()> {
    let [_, _, data, system] = FILE_SYSTEMS.map(|name| place.join(name));
    mount_system(id, &system)?;
    user_files::mount_at(&data, id, place)?;
    make_user_folder(id, place, &data, &system)?;
    fs::create_dir_all(data.join(WORK))
}

fn set_host_name(name: &str) -> io::Result<()> {
    // SAFETY: a name of this length.
    match unsafe { libc::sethostname(name.as_ptr().cast(), name.len()) } {
        0 => Ok(()),
        _ => Err(fail("naming the distribution")),
    }
}

/// Has the distribution that runs, whose first process is `systemd`, be called `name`. What already
/// read the name before keeps it.
pub fn rename(systemd: libc::pid_t, name: &str) -> io::Result<()> {
    let process = sys::open_process(systemd)?;
    let name = name.to_owned();
    // A thread has its namespace of names for itself, and this one ends here.
    let run = move || {
        // SAFETY: an open descriptor of a process, whose namespace of names this thread enters.
        if unsafe { libc::setns(process.as_raw_fd(), libc::CLONE_NEWUTS) } != 0 {
            return Err(fail("entering the distribution's names"));
        }
        set_host_name(&name)
    };
    let thread = std::thread::Builder::new().spawn(run)?;
    thread
        .join()
        .unwrap_or_else(|_| Err(io::Error::other("its thread ended")))
}

/// Takes all that is mounted for the distribution `id` out of this namespace.
fn unmount_all(id: &str) {
    let place = Path::new(DISTRIBUTIONS).join(id);
    for folder in fs::read_dir(place).into_iter().flatten().flatten() {
        sys::unmount(&folder.path());
    }
}

impl Distribution<'_> {
    /// The settings it runs with, of what the user chose and what its own file says.
    fn settings(&self, first: &Settings) -> Settings {
        let own = effective(self.chosen, first, self.sandbox);
        with_name_of(own, self.distribution_host_name)
    }

    /// What it is called with these settings.
    fn name(&self, settings: &Settings) -> String {
        host_name_of(self.id, settings, Some(self.host_name))
    }

    /// Starts it, once its disks are mounted.
    pub fn start(&self, signals: &sys::Signals) -> io::Result<Started> {
        let place = Path::new(DISTRIBUTIONS).join(self.id);
        let (root, first) = match self.make_root(&place) {
            Ok(made) => made,
            Err(why) => {
                // It may be started again.
                Self::clear(self.id);
                return Err(why);
            }
        };
        let started = self.start_in(&root, first, signals);
        if started.is_err() {
            Self::clear(self.id);
        }
        started
    }

    fn start_in(
        &self,
        root: &Path,
        first: Settings,
        signals: &sys::Signals,
    ) -> io::Result<Started> {
        let settings = self.settings(&first);
        let run = root.join("run");
        fs::create_dir_all(run.join("dsl"))?;
        let notify = UnixDatagram::bind(run.join("dsl/notify"))?;
        notify.set_nonblocking(true)?;
        let asks = Door::make(&below(root, DOOR)?)?;
        let programs = (self.programs)
            .map(|said| Programs::make(root, self.id, said, &settings))
            .transpose()?;
        let group = Path::new(GROUPS).join(self.id);
        // Whatever the last end left would keep it from being divided again.
        let _ = remove_groups(&group);
        fs::create_dir_all(&group)?;
        let flags =
            libc::CLONE_NEWNS | libc::CLONE_NEWUTS | libc::CLONE_NEWIPC | libc::CLONE_NEWPID;
        // The host's folders and drives that the user shares with it. Its own file may do without
        // the drives.
        let (id, drives) = (self.id.to_owned(), settings.drives != Some(false));
        let hidden = Seen::Drives { distribution: id }.word();
        let words = self.shares.iter().map(String::as_str);
        let words: Vec<&str> = words.filter(|word| drives || *word != hidden).collect();
        let user = settings.default_user.as_deref().unwrap_or(ROOT);
        let shares = Shares::make(root, self.id, user, &words);
        let plain = Self::plain(self.id);
        // The child's end closes when it runs systemd.
        let (entered, entering) = UnixStream::pair()?;
        let pid = sys::fork_in(flags)?;
        if pid != 0 {
            shares.entering(OwnedFd::from(entered).into());
            return Ok(Started {
                systemd: pid,
                notify,
                shares,
                programs,
                first,
                follows_time_zone: settings.time_zone != Some(false),
                follows_proxy: settings.proxy != Some(false),
                follows_host_name: settings.host_name.is_none().then(|| settings.clone()),
                user: user.to_owned(),
                asks,
            });
        }
        drop(entered);
        let error = match self.enter(root, &group, &shares, &settings, &plain) {
            Ok(()) => {
                signals.restore();
                let mut arguments = units::systemd_arguments(self.shown);
                arguments.push(settings::host_name_word(&self.name(&settings)));
                sys::exec(
                    &arguments,
                    &[
                        // systemd runs as in a container: it leaves the hardware to the host.
                        "container=dsl",
                        "NOTIFY_SOCKET=/run/dsl/notify",
                        "PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin",
                    ],
                )
            }
            Err(error) => error,
        };
        sys::say(&format!("dsl-init: {} cannot start: {error}", self.id));
        drop(entering);
        sys::end(1);
    }

    /// Takes away what a start of `id` made and its end leaves, once nothing of it runs: another
    /// start makes it anew, and its disk is whole on the host.
    pub fn clear(id: &str) {
        // The mounts go once nobody has them any more, which may be after this. A start before that
        // would find the files as they are on the disk, so all that was written is there first.
        let data = Path::new(DISTRIBUTIONS).join(id).join(FILE_SYSTEMS[2]);
        if data.exists() {
            if let Err(why) = user_files::sync(&data) {
                eprintln!("dsl-init: {id} ended with files that are not on the disk: {why}");
            }
        }
        unmount_all(id);
        if user_files::is_in_use(id) {
            println!("dsl-init: somebody has the files of {id} still, as it ended");
        }
        let group = Path::new(GROUPS).join(id);
        if let Err(why) = remove_groups(&group) {
            eprintln!("dsl-init: {} is left: {why}", group.display());
        }
    }

    /// Mounts the layers of the distribution `id`, for a program that reads its files and starts nothing.
    pub fn layers_alone(id: &str) -> io::Result<Alone> {
        let place = Path::new(DISTRIBUTIONS).join(id);
        let [root, _, data, system] = FILE_SYSTEMS.map(|name| place.join(name));
        mount_disks(id, &place)?;
        let user = data.join(user_files::FILES);
        let layers = format!("lowerdir={}:{}", user.display(), system.display());
        mount("overlay", &root, "overlay", libc::MS_RDONLY, &layers)?;
        // The layers of containers in them would be taken for this one's: a file that a container
        // deleted is a device there.
        for (store, _) in STORES {
            let kept = user.join(store);
            if kept.is_dir() && is_on_disk_alone(&root, &system, store) {
                let from = kept.to_string_lossy();
                mount(&from, &root.join(store), "", libc::MS_BIND, "")?;
            }
        }
        Ok(Alone { root, user })
    }

    /// Puts the layers together, and what every start makes anew over them.
    fn make_root(&self, place: &Path) -> io::Result<(PathBuf, Settings)> {
        let [root, added, data, system] = FILE_SYSTEMS.map(|name| place.join(name));
        let user = data.join(user_files::FILES);
        mount("tmpfs", &added, "tmpfs", libc::MS_NODEV, "mode=0755")?;
        let mut additions = crate::parts::additions();
        if self.in_pieces {
            additions.extend(crate::parts::in_pieces());
        }
        if !self.sandbox {
            // One that the user took away stays away.
            let has = |files: &Path| {
                fs::symlink_metadata(files.join(browser::XDG_OPEN_PLACE.trim_start_matches('/')))
                    .is_ok()
            };
            additions.extend(crate::parts::web_links(has(&user) || has(&system)));
        }
        additions.extend(crate::cuda::list_anew(&additions, &user, &system));
        additions.extend(crate::cuda::sessions(&additions, &user, &system));
        let layers = Layers {
            user: &user,
            image: &system,
        };
        let turned_on = services::turned_on(layers);
        let later = services::later(layers);
        additions.extend(services::before(&later, &turned_on));
        let started = turned_on
            .iter()
            .map(String::as_str)
            .chain(later.iter().copied());
        additions.extend(units::services(started));
        let first = settings::read(self.id, layers);
        let settings = self.settings(&first);
        let name = self.name(&settings);
        additions.extend(settings::additions(self.id, &settings, &name));
        if settings.proxy != Some(false) {
            let has_sudo = [&user, &system]
                .iter()
                .any(|files| files.join("etc/sudoers.d").is_dir());
            additions.extend(crate::proxy::additions(self.has_proxy, has_sudo));
        }
        let users = users_of(layers, &settings);
        for (user, is_main) in &users {
            additions.extend(crate::parts::of_user(user.uid, *is_main));
        }
        // The host says which DNS servers it has once the guest runs.
        let mut entries = units::entries(&[], &additions);
        settings::leave_out(&mut entries, &settings);
        entries.extend(services::kept_down(layers));
        entries.extend(services::generators_without_input(
            layers,
            &words_for_systemd(),
        ));
        entries.extend(services::moved(&user));
        entries.extend(services::passed_over(&later));
        entries.extend(services::without_work(layers));
        if is_desktop(self.id) {
            entries.extend(services::kernel_settings(&system));
        }
        entries.extend(services::links_of_a_vm(&system));
        for entry in &entries {
            match entry {
                Entry::Overlaid { path, text, mode } => add(&added, &system, path, text, *mode)?,
                Entry::OverlaidLink { path, target } => {
                    link(&place_of(&added, &system, path)?, target)?
                }
                Entry::Hidden { path } => hide(&place_of(&added, &system, path)?)?,
                _ => {}
            }
        }
        say_updated(&added, &system)?;
        keep_times(&added, &system)?;
        mount(
            "overlay",
            &root,
            "overlay",
            0,
            &format!(
                "lowerdir={}:{},upperdir={},workdir={}",
                added.display(),
                system.display(),
                user.display(),
                data.join(WORK).display()
            ),
        )?;
        for (store, mode) in STORES {
            if !is_on_disk_alone(&root, &system, store) {
                continue;
            }
            if let Err(error) = show_from_disk(&root, &user, store, mode) {
                eprintln!("dsl-init: {} keeps /{store} in layers: {error}", self.id);
            }
        }

        settings::write_files(self.id, &root, &settings, &name);
        if settings.time_zone != Some(false) {
            settings::follow_time_zone(self.id, &root, self.time_zone);
        }

        let run = root.join("run");
        let memory = libc::MS_NOSUID | libc::MS_NODEV;
        mount("tmpfs", &run, "tmpfs", memory, "mode=0755")?;
        make_devices(&root.join("dev"))?;
        if Path::new(PARTS).is_dir() {
            let parts = run.join("dsl/parts");
            mount(PARTS, &parts, "", libc::MS_BIND | libc::MS_REC, "")?;
            let fixed = libc::MS_BIND | libc::MS_REMOUNT | libc::MS_RDONLY;
            mount("none", &parts, "", fixed, "")?;
        }
        for entry in &entries {
            match entry {
                Entry::File { path, text } => fs::write(below(&root, path)?, text)?,
                Entry::Mask { path } => link(&below(&root, path)?, "/dev/null")?,
                Entry::Link { path, target } => link(&below(&root, path)?, target)?,
                Entry::Overlaid { .. } | Entry::OverlaidLink { .. } | Entry::Hidden { .. } => {}
            }
        }
        // What DSL adds to the lines about devices is there by now.
        let units = services::of_devices(layers);
        if !units.is_empty() {
            let settled = devices::release()
                .map_err(|why| why.to_string())
                .and_then(|release| devices::settle(&root, &release));
            match settled {
                Ok(()) => pass_over(&root, &units)?,
                Err(why) => println!("dsl-init: systemd of {} sees to /dev: {why}", self.id),
            }
        }
        for (user, is_main) in &users {
            // The distribution starts without it, and its shells open.
            if let Err(why) = make_folders(&root, user, *is_main) {
                eprintln!(
                    "dsl-init: {} in {} has no session: {why}",
                    user.name, self.id
                );
            }
        }
        Ok((root, first))
    }

    /// In the new process: what only its own namespaces can have, then the distribution's root
    /// as its own.
    fn enter(
        &self,
        root: &Path,
        group: &Path,
        shares: &Shares,
        settings: &Settings,
        plain: &[&str],
    ) -> io::Result<()> {
        mount(
            "none",
            Path::new("/"),
            "",
            libc::MS_REC | libc::MS_PRIVATE,
            "",
        )?;
        // Its own group of processes is the root of the groups it sees.
        fs::write(group.join("cgroup.procs"), "0")?;
        // SAFETY: changes this process's own namespace.
        if unsafe { libc::unshare(libc::CLONE_NEWCGROUP) } != 0 {
            return Err(fail("a namespace of cgroups"));
        }
        let quiet = libc::MS_NOSUID | libc::MS_NODEV | libc::MS_NOEXEC;
        mount("proc", &root.join("proc"), "proc", quiet, "")?;
        // Read only, which tells systemd that the devices are not its to set up: it then waits
        // for none of the disks that the image's fstab names.
        let sys = root.join("sys");
        mount("sysfs", &sys, "sysfs", quiet | libc::MS_RDONLY, "")?;
        mount("cgroup2", &sys.join("fs/cgroup"), "cgroup2", quiet, "")?;
        // systemd finds these mounted, and starts no program for each. One that cannot be mounted is left to it.
        let kernels = services::OF_THE_KERNEL.iter();
        let mut formats = false;
        for one in kernels.filter(|one| plain.contains(&one.unit)) {
            let done = mount(one.kind, &root.join(one.place), one.kind, quiet, "");
            formats |= one.unit == services::FORMATS_MOUNT && done.is_ok();
        }
        if formats {
            pass_over(root, &[services::FORMATS_MOUNT])?;
        }
        set_host_name(&self.name(settings))?;
        for other in self.others {
            unmount_all(other);
        }
        crate::attached::forget();
        shares.place();
        // Elsewhere systemd takes the formats back as the distribution ends, and so it tells them too.
        let programs = crate::parts::host_has_programs();
        sys::enter(root)?;
        if formats && programs && plain.contains(&services::FORMATS) {
            match formats::tell() {
                Ok(true) => pass_over(Path::new("/"), &[services::FORMATS])?,
                Ok(false) => {}
                Err(why) => sys::say(&format!(
                    "dsl-init: systemd of {} sees to its formats: {why}",
                    self.id
                )),
            }
        }
        // A mount made in the distribution shows in its services and containers that ask for that,
        // as on a computer. systemd leaves this to whoever starts it in a container.
        mount(
            "none",
            Path::new("/"),
            "",
            libc::MS_REC | libc::MS_SHARED,
            "",
        )?;
        crate::live::settle()
    }

    /// The units of a start that the guest's first program may do the work of, as far as the distribution `id` has
    /// them as its publisher made them.
    fn plain(id: &str) -> Vec<&'static str> {
        let [_, _, data, system] =
            FILE_SYSTEMS.map(|name| Path::new(DISTRIBUTIONS).join(id).join(name));
        let layers = Layers {
            user: &data.join(user_files::FILES),
            image: &system,
        };
        let units = services::OF_THE_KERNEL.iter().map(|one| one.unit);
        let units = units.chain([services::FORMATS]);
        units.filter(|unit| layers.has_plain(unit)).collect()
    }

    /// Where its jobs are asked for, and when each last started.
    pub fn jobs(id: &str) -> Place {
        let [root, _, data, _] =
            FILE_SYSTEMS.map(|name| Path::new(DISTRIBUTIONS).join(id).join(name));
        Place {
            root,
            started: data.join("jobs"),
        }
    }

    /// Where the distribution's files are, for the guest's first program.
    pub fn root(id: &str) -> PathBuf {
        Path::new(DISTRIBUTIONS).join(id).join(FILE_SYSTEMS[0])
    }
}

/// Has the systemd of the distribution at `root`, which did not start yet, pass over `units`.
fn pass_over(root: &Path, units: &[&str]) -> io::Result<()> {
    for entry in services::passed_over(units) {
        if let Entry::Mask { path } = entry {
            link(&below(root, &path)?, "/dev/null")?;
        }
    }
    Ok(())
}

/// All that a distribution's systemd is told by words: the kernel's, and those it is started with.
fn words_for_systemd() -> String {
    let kernels = fs::read_to_string("/proc/cmdline").unwrap_or_default();
    format!("{kernels} {}", units::systemd_arguments(false).join(" "))
}

/// The users whose sessions are there from the start, with whether the host opens that user's apps: the
/// default user first, and root.
fn users_of(layers: Layers, settings: &Settings) -> Vec<(User, bool)> {
    let default = settings.default_user.as_deref().unwrap_or(ROOT);
    let users = [layers.user, layers.image].into_iter().find_map(|layer| {
        let layer = Root::open(layer).ok()?;
        layer.text("/etc/passwd", user::MOST)
    });
    let users = users.unwrap_or_default();
    let default = user::or_root(&users, default);
    let root = user::or_root(&users, ROOT);
    let mut all = vec![(default, true)];
    if all[0].0.uid != root.uid {
        all.push((root, false));
    }
    all
}

/// The files of a distribution that does not run.
pub struct Alone {
    /// As its programs see them.
    pub root: PathBuf,
    /// Those that its programs and its user wrote.
    pub user: PathBuf,
}

/// Makes the folder of what the distribution's programs write, with what an import says of it before the
/// first start.
fn make_user_folder(id: &str, place: &Path, data: &Path, system: &Path) -> io::Result<PathBuf> {
    let user = data.join(user_files::FILES);
    fs::create_dir_all(&user)?;
    if !data.join(WORK).exists() {
        user_files::turn_on(id, place, |path| place_of(&user, system, path))?;
    }
    Ok(user)
}

/// Mounts the publisher's files of the distribution `id`.
fn mount_system(id: &str, system: &Path) -> io::Result<()> {
    if !disks::SYSTEM.add(id)? {
        return Err(io::Error::other("its publisher's files are not there"));
    }
    let fixed = libc::MS_RDONLY | libc::MS_NODEV;
    let disk = disks::SYSTEM.path(id);
    mount(
        &disk.to_string_lossy(),
        system,
        "erofs",
        fixed,
        "dax=always",
    )
}

/// Removes the group of processes at `group` and those in it. None of them has a process any more.
fn remove_groups(group: &Path) -> io::Result<()> {
    let inside = match fs::read_dir(group) {
        Err(why) if why.kind() == io::ErrorKind::NotFound => return Ok(()),
        inside => inside?,
    };
    for entry in inside {
        let entry = entry?;
        if entry.file_type()?.is_dir() {
            remove_groups(&entry.path())?;
        }
    }
    fs::remove_dir(group)
}

/// Lets every distribution's group of processes have limits of every kind.
pub fn share_controllers(cgroups: &Path) -> io::Result<()> {
    let kinds = fs::read_to_string(cgroups.join("cgroup.controllers"))?;
    for kind in kinds.split_whitespace() {
        fs::write(cgroups.join("cgroup.subtree_control"), format!("+{kind}"))?;
    }
    Ok(())
}

/// The processes that run in the namespace whose first process is `first`: each one's number
/// there and its name.
///
/// The first process is systemd, which leaves small jobs to helpers of its own, such as closing
/// a file. A helper ends once it is done, so this waits for each it finds to end and looks
/// again: what it gives has none.
pub fn processes(first: libc::pid_t) -> io::Result<Vec<(u32, String)>> {
    loop {
        let (helpers, others): (Vec<_>, Vec<_>) = running(first)
            .into_iter()
            .partition(|process| process.helper);
        if helpers.is_empty() {
            return Ok(others
                .into_iter()
                .map(|process| (process.number, process.name))
                .collect());
        }
        for helper in helpers {
            println!(
                "dsl-init: {} {} is a helper of systemd, and ends first",
                helper.number, helper.name
            );
            sys::wait_for_end(helper.pid)?;
        }
    }
}

/// A process of a distribution.
struct Process {
    /// Its number here, and in the distribution.
    pid: libc::pid_t,
    number: u32,
    name: String,
    /// Whether it is a helper of the distribution's systemd: in its control group, and named as
    /// systemd names them. A service that systemd is starting may be in that group for a moment,
    /// under the service's own name.
    helper: bool,
}

/// The processes in the namespace whose first process is `first`, by their numbers there.
fn running(first: libc::pid_t) -> Vec<Process> {
    let namespace = |process: &Path| fs::read_link(process.join("ns/pid")).ok();
    let group = |process: &Path| fs::read_to_string(process.join("cgroup")).ok();
    let systemd = PathBuf::from(format!("/proc/{first}"));
    let (own, own_group) = (namespace(&systemd), group(&systemd));
    let mut found: Vec<Process> = fs::read_dir("/proc")
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .filter(|process| own.is_some() && namespace(process) == own)
        .filter_map(|process| {
            let status = fs::read_to_string(process.join("status")).ok()?;
            if has_ended(&status) {
                return None;
            }
            let numbers = status
                .lines()
                .find_map(|line| line.strip_prefix("NSpid:"))?;
            let name = fs::read_to_string(process.join("comm")).ok()?;
            let name = name.trim().to_owned();
            let number = numbers.split_whitespace().last()?.parse().ok()?;
            Some(Process {
                pid: process.file_name()?.to_str()?.parse().ok()?,
                number,
                helper: name.starts_with("(sd-") && group(&process) == own_group,
                name,
            })
        })
        .collect();
    found.sort_by_key(|process| process.number);
    found
}

/// The memory the programs of the distribution `id` use, whose first process is `first`, as the
/// kernel counts it: a page that several processes have is a part of each.
pub fn memory(id: &str, first: libc::pid_t) -> DistributionMemory {
    let mut all = DistributionMemory {
        id: id.to_owned(),
        ..DistributionMemory::default()
    };
    let namespace = |process: &Path| fs::read_link(process.join("ns/pid")).ok();
    let own = namespace(&PathBuf::from(format!("/proc/{first}")));
    let processes = fs::read_dir("/proc").into_iter().flatten().flatten();
    for process in processes.map(|entry| entry.path()) {
        if own.is_none() || namespace(&process) != own {
            continue;
        }
        // One that has ended meanwhile has none.
        if let Ok(counted) = fs::read_to_string(process.join("smaps_rollup")) {
            count(&counted, &mut all);
        }
    }
    all
}

/// Adds what a process's `smaps_rollup` says to `all`.
fn count(rollup: &str, all: &mut DistributionMemory) {
    let kb = |name: &str| -> u64 {
        let line = rollup.lines().find_map(|line| line.strip_prefix(name));
        let number = line.and_then(|line| line.strip_prefix(':')?.trim().strip_suffix("kB"));
        number.map_or(0, |number| number.trim().parse().unwrap_or(0))
    };
    let (whole, anonymous) = (kb("Pss"), kb("Pss_Anon"));
    let private = kb("Private_Clean") + kb("Private_Dirty");
    all.private_kb += private;
    all.shared_kb += whole.saturating_sub(private);
    all.anonymous_kb += anonymous;
    all.file_kb += whole.saturating_sub(anonymous);
}

/// Whether the process with this `/proc/<pid>/status` has ended, and is there only until its maker
/// takes its exit code. One whose first thread has ended while others run has more threads.
fn has_ended(status: &str) -> bool {
    let said = |name: &str| {
        let line = status.lines().find_map(|line| line.strip_prefix(name));
        line.unwrap_or_default().trim()
    };
    said("State:").starts_with('Z') && matches!(said("Threads:"), "" | "0" | "1")
}

/// Whether the folder `store` of [`STORES`] is shown as it is on the user's disk, and not through the
/// layers of `root`. No publisher's image has files there: one that did would keep its folder in layers.
/// And the user may have put a link to somewhere else there.
fn is_on_disk_alone(root: &Path, system: &Path, store: &str) -> bool {
    let place = fs::symlink_metadata(root.join(store));
    !system.join(store).exists() && place.map_or(true, |it| it.is_dir())
}

/// Shows the folder `store` of `root` as it is on the user's disk, whose files the layers take from
/// `user`. It is made through the layers when it is not there, so that the folders it is in look as
/// the publisher's do.
fn show_from_disk(root: &Path, user: &Path, store: &str, mode: u32) -> io::Result<()> {
    let shown = root.join(store);
    if !shown.exists() {
        fs::create_dir_all(&shown)?;
        fs::set_permissions(&shown, fs::Permissions::from_mode(mode))?;
    }
    let kept = user.join(store);
    mount(&kept.to_string_lossy(), &shown, "", libc::MS_BIND, "")?;
    // A volume may hold a device, as the rest of the distribution's files may. The disk's own mount
    // lets nobody open one.
    let flags = libc::MS_BIND | libc::MS_REMOUNT | libc::MS_NOATIME;
    mount("none", &shown, "", flags, "")
}

/// The `/dev` of a distribution: the kernel's character devices, and terminals of its own. The
/// disks, its own and those of the others, are not in it.
fn make_devices(dev: &Path) -> io::Result<()> {
    mount("tmpfs", dev, "tmpfs", libc::MS_NOSUID, "mode=0755")?;
    copy_devices(Path::new("/dev"), dev)?;
    make_own_disks(dev)?;
    let options = "newinstance,ptmxmode=0666,mode=0620,gid=5";
    let flags = libc::MS_NOSUID | libc::MS_NOEXEC;
    mount("devpts", &dev.join("pts"), "devpts", flags, options)?;
    let shared = dev.join("shm");
    let memory = libc::MS_NOSUID | libc::MS_NODEV;
    mount("tmpfs", &shared, "tmpfs", memory, "mode=1777")?;
    for (name, target) in [
        ("ptmx", "pts/ptmx"),
        ("fd", "/proc/self/fd"),
        ("stdin", "/proc/self/fd/0"),
        ("stdout", "/proc/self/fd/1"),
        ("stderr", "/proc/self/fd/2"),
    ] {
        link(&dev.join(name), target)?;
    }
    Ok(())
}

/// Makes the names of the disks that a distribution's programs make themselves: of files (`mount -o
/// loop`, snaps) and of other disks (`cryptsetup`, LVM). The kernel gives such a disk a name when one is
/// asked for, but only in its own `/dev`, and the program that asked opens it at once.
fn make_own_disks(dev: &Path) -> io::Result<()> {
    // The first is Linux's fixed number, and the other one is given at the kernel's start.
    let kinds = fs::read_to_string("/proc/devices")?;
    let mapped = number_of(&kinds, "device-mapper");
    let loops = (0..64).map(|minor| (format!("loop{minor}"), 7, minor));
    let mapped = (0..16).filter_map(|minor| Some((format!("dm-{minor}"), mapped?, minor)));
    for (name, major, minor) in loops.chain(mapped) {
        let path = dev.join(name);
        // SAFETY: a NUL-terminated path.
        let made = unsafe {
            libc::mknod(
                c_path(&path).as_ptr(),
                libc::S_IFBLK | 0o600,
                libc::makedev(major, minor),
            )
        };
        if made != 0 {
            return Err(fail(&format!("making {}", path.display())));
        }
    }
    Ok(())
}

/// The number that `/proc/devices` gives the disks of the driver `name`.
fn number_of(kinds: &str, name: &str) -> Option<u32> {
    let (_, disks) = kinds.split_once("Block devices:")?;
    disks.lines().find_map(|line| {
        let (number, of) = line.trim().split_once(' ')?;
        (of == name).then(|| number.parse().ok())?
    })
}

/// Whether a device leads to what the host serves to the guest's first program, whom a
/// distribution's programs could otherwise pass themselves off as. That one names distributions there,
/// whose files the host's programs would then find to be another's.
fn is_for_the_first_program(device: &str) -> bool {
    device.strip_prefix("host-").is_some_and(|name| {
        [
            dsl_base_protocol::LINK,
            dsl_base_protocol::SHELL_LINK,
            dsl_base_protocol::files::LIMIT_LINK,
            dsl_base_protocol::files::EXPORT_LINK,
            dsl_run_protocol::LINK,
            LINK,
            FILES_LINK,
        ]
        .contains(&name)
    })
}

fn copy_devices(from: &Path, to: &Path) -> io::Result<()> {
    for entry in fs::read_dir(from)? {
        let entry = entry?;
        let name = entry.file_name();
        if name.to_str().is_some_and(is_for_the_first_program) {
            continue;
        }
        let target = to.join(entry.file_name());
        let about = entry.metadata()?;
        if about.is_dir() {
            fs::create_dir_all(&target)?;
            copy_devices(&entry.path(), &target)?;
        } else if about.file_type().is_char_device() {
            // SAFETY: a NUL-terminated path.
            let made = unsafe {
                libc::mknod(
                    c_path(&target).as_ptr(),
                    about.mode() as libc::mode_t,
                    about.rdev() as libc::dev_t,
                )
            };
            if made != 0 {
                return Err(fail(&format!("making {}", target.display())));
            }
            std::os::unix::fs::chown(&target, Some(about.uid()), Some(about.gid()))?;
            fs::set_permissions(&target, about.permissions())?;
        }
    }
    Ok(())
}

/// The place of `path` in `root`, with the folders it is in.
fn below(root: &Path, path: &str) -> io::Result<PathBuf> {
    let path = root.join(path.trim_start_matches('/'));
    fs::create_dir_all(path.parent().expect("a file is in a folder"))?;
    Ok(path)
}

fn link(path: &Path, target: &str) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
        _ => {}
    }
    std::os::unix::fs::symlink(target, path)
}

/// Has the layers above `path`'s show no file there, as the overlay file system says it.
fn hide(path: &Path) -> io::Result<()> {
    // SAFETY: a NUL-terminated path.
    match unsafe { libc::mknod(c_path(path).as_ptr(), libc::S_IFCHR, 0) } {
        0 => Ok(()),
        _ => Err(fail(&format!("hiding {}", path.display()))),
    }
}

/// Puts a file DSL adds into its layer.
fn add(added: &Path, system: &Path, path: &str, bytes: &[u8], mode: u32) -> io::Result<()> {
    let file = place_of(added, system, path)?;
    fs::write(&file, bytes)?;
    fs::set_permissions(&file, fs::Permissions::from_mode(mode))
}

/// Where `path` is in the layer of what DSL adds. The folders it is in look as the publisher's
/// do, since this layer's are what the distribution sees.
fn place_of(added: &Path, system: &Path, path: &str) -> io::Result<PathBuf> {
    let real = follow(system, Path::new(path))?;
    let mut place = added.to_owned();
    let mut shown = system.to_owned();
    for part in real.parent().into_iter().flat_map(Path::components) {
        place.push(part);
        shown.push(part);
        if !place.exists() {
            fs::create_dir(&place)?;
            if let Ok(about) = fs::symlink_metadata(&shown) {
                std::os::unix::fs::chown(&place, Some(about.uid()), Some(about.gid()))?;
                fs::set_permissions(&place, about.permissions())?;
            }
        }
    }
    Ok(added.join(&real))
}

/// What systemd looks at for whether it is to do what follows an update, and what the publisher's image has once that
/// was done for it.
const UPDATED: [(&str, &str); 2] = [
    ("etc/.updated", "etc/ld.so.cache"),
    ("var/.updated", "var/lib/systemd/catalog/database"),
];

/// Says for an image whose publisher did what follows an update that this was done. Without it systemd does all of it
/// again at the first start, and that waits for it: `ldconfig` alone reads some of every library there is. What the
/// user has of these files, as after an update, comes before this.
fn say_updated(added: &Path, system: &Path) -> io::Result<()> {
    let usr = fs::symlink_metadata(system.join("usr"))?.modified()?;
    for (file, made) in UPDATED {
        let is_there = |path: &str| fs::symlink_metadata(system.join(path)).is_ok();
        if !is_there(made) || is_there(file) {
            continue;
        }
        add(added, system, &format!("/{file}"), b"", 0o644)?;
        let times = fs::FileTimes::new().set_modified(usr + std::time::Duration::from_secs(1));
        let file = fs::File::options().write(true).open(added.join(file))?;
        file.set_times(times)?;
    }
    Ok(())
}

/// Gives the folders of what DSL adds, once all of it is there, the times of the publisher's. A start
/// changes nothing of the system for the distribution's programs: systemd takes a newer `/usr` for a
/// system that was updated, and does again what follows an update.
fn keep_times(added: &Path, system: &Path) -> io::Result<()> {
    for entry in fs::read_dir(added)? {
        let entry = entry?;
        if entry.file_type()?.is_dir() {
            keep_times(&entry.path(), &system.join(entry.file_name()))?;
        }
    }
    // A folder that the publisher does not have is as old as this start.
    let Ok(about) = fs::symlink_metadata(system) else {
        return Ok(());
    };
    let times = fs::FileTimes::new().set_modified(about.modified()?);
    fs::File::open(added)?.set_times(times)
}

/// Where `path` is in `system` once the links in it are followed, as a program with `system`
/// as its root finds it, without the first `/`: `/lib/x` is `usr/lib/x` where `/lib` is a link.
pub fn follow(system: &Path, path: &Path) -> io::Result<PathBuf> {
    let parts = |path: &Path| -> Vec<OsString> {
        let parts = path.components().rev();
        parts.map(|part| part.as_os_str().to_owned()).collect()
    };
    let mut left = parts(path);
    let mut real = PathBuf::new();
    let mut links = 0;
    while let Some(part) = left.pop() {
        match Path::new(&part).components().next() {
            Some(Component::Normal(_)) => {}
            Some(Component::ParentDir) => {
                real.pop();
                continue;
            }
            Some(Component::RootDir) => {
                real = PathBuf::new();
                continue;
            }
            _ => continue,
        }
        let next = real.join(&part);
        match fs::read_link(system.join(&next)) {
            // The file itself takes the place of a link of its name.
            Ok(target) if !left.is_empty() => {
                links += 1;
                if links > 40 {
                    return Err(io::Error::other(format!("{} has no end", path.display())));
                }
                left.extend(parts(&target));
            }
            _ => real = next,
        }
    }
    Ok(real)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_number_of_the_mapped_disks_is_that_of_the_disks() {
        let kinds = "Character devices:\n  1 mem\n 10 device-mapper\n\nBlock devices:\n  7 loop\n\
                     254 device-mapper\n259 blkext\n";
        assert_eq!(number_of(kinds, "device-mapper"), Some(254));
        assert_eq!(number_of(kinds, "mem"), None);
    }

    #[test]
    fn l_nfr1_what_runs_is_said_once_systemds_helpers_have_ended() {
        use std::io::{BufRead, BufReader};
        use std::process::{Command, Stdio};

        // As a helper of the process that is asked about: it lives until its input ends.
        let mut helper = Command::new("sh")
            .args([
                "-c",
                "printf '(sd-close)' > /proc/self/comm; echo; read end",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut named = String::new();
        BufReader::new(helper.stdout.take().unwrap())
            .read_line(&mut named)
            .unwrap();
        let own = std::process::id() as libc::pid_t;
        let number = |of: libc::pid_t| {
            let found = running(own).into_iter().find(|process| process.pid == of);
            found.map(|process| (process.number, process.helper))
        };
        let (helpers_number, is_helper) = number(helper.id() as libc::pid_t).unwrap();
        assert!(is_helper);
        let (own_number, is_helper) = number(own).unwrap();
        assert!(!is_helper);

        let input = helper.stdin.take();
        let end = std::thread::spawn(move || drop(input));
        let said = processes(own).unwrap();
        assert!(said.iter().any(|(number, _)| *number == own_number));
        assert!(said.iter().all(|(number, _)| *number != helpers_number));
        assert!(helper.try_wait().unwrap().is_some());
        end.join().unwrap();
    }

    #[test]
    fn l_fr6_a_distribution_has_no_device_that_is_for_somebody_else() {
        for others in [
            "host-dsl-base",
            "host-dsl-shell",
            "host-dsl-integration",
            "host-dsl-limit",
            "host-dsl-export",
            "host-dsl-files",
            "host-dsl-run",
        ] {
            assert!(is_for_the_first_program(others), "{others}");
        }
        for own in ["host-dsl-sound", "null", "dsl-integration"] {
            assert!(!is_for_the_first_program(own), "{own}");
        }
    }

    #[test]
    fn l_fr13_shared_memory_is_counted_once_for_all_who_have_it() {
        let rollup = "5581-7ffd ---p 00000000 00:00 0    [rollup]\n\
            Rss:                3000 kB\nPss:                1200 kB\nPss_Dirty:           800 kB\n\
            Pss_Anon:            700 kB\nPss_File:            400 kB\nPss_Shmem:           100 kB\n\
            Private_Clean:       200 kB\nPrivate_Dirty:       650 kB\n";
        let mut all = DistributionMemory::default();
        count(rollup, &mut all);
        count(rollup, &mut all);
        assert_eq!((all.private_kb, all.shared_kb), (1700, 700));
        assert_eq!((all.anonymous_kb, all.file_kb), (1400, 1000));
        assert_eq!(
            all.private_kb + all.shared_kb,
            all.anonymous_kb + all.file_kb
        );
    }

    #[test]
    fn l_nfr1_a_process_that_has_ended_does_not_run() {
        assert!(has_ended("Name:\tsh\nState:\tZ (zombie)\nThreads:\t1\n"));
        assert!(!has_ended("Name:\tsh\nState:\tS (sleeping)\nThreads:\t1\n"));
        // Its first thread has ended, and two others run.
        assert!(!has_ended("Name:\tsh\nState:\tZ (zombie)\nThreads:\t3\n"));
    }

    #[test]
    fn x_fr36_what_the_publisher_did_after_an_update_is_not_done_again() {
        let base = std::env::temp_dir().join(format!("dsl-updated-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let (added, system) = (base.join("added"), base.join("system"));
        for folder in ["usr", "etc", "var/lib/systemd/catalog"] {
            fs::create_dir_all(system.join(folder)).unwrap();
        }
        fs::create_dir_all(&added).unwrap();
        fs::write(system.join("etc/ld.so.cache"), "").unwrap();
        say_updated(&added, &system).unwrap();
        let time = |path: PathBuf| fs::symlink_metadata(path).unwrap().modified().unwrap();
        assert!(time(added.join("etc/.updated")) > time(system.join("usr")));
        // An image without it has it made at its first start.
        assert!(!added.join("var").exists());
        // The image's own word stands.
        fs::remove_dir_all(added.join("etc")).unwrap();
        fs::write(system.join("etc/.updated"), "").unwrap();
        say_updated(&added, &system).unwrap();
        assert!(!added.join("etc").exists());
        fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn l_fr2_an_added_file_goes_where_the_publishers_links_lead() {
        let base = std::env::temp_dir().join(format!("dsl-init-{}", std::process::id()));
        let (system, added) = (base.join("system"), base.join("added"));
        fs::create_dir_all(system.join("usr/lib/x")).unwrap();
        fs::create_dir_all(&added).unwrap();
        std::os::unix::fs::symlink("usr/lib", system.join("lib")).unwrap();
        std::os::unix::fs::symlink("/usr/lib/x", system.join("usr/y")).unwrap();
        fs::set_permissions(system.join("usr/lib"), fs::Permissions::from_mode(0o711)).unwrap();
        assert_eq!(
            follow(&system, Path::new("/lib/a.so")).unwrap(),
            Path::new("usr/lib/a.so")
        );
        assert_eq!(
            follow(&system, Path::new("/usr/y/../b")).unwrap(),
            Path::new("usr/lib/b")
        );
        add(&added, &system, "/lib/a.so", b"added", 0o755).unwrap();
        assert_eq!(fs::read(added.join("usr/lib/a.so")).unwrap(), b"added");
        assert!(!added.join("lib").exists());
        let mode = fs::metadata(added.join("usr/lib")).unwrap().mode();
        assert_eq!(mode & 0o777, 0o711);
        // As old as the publisher's once everything is there; DSL's own folder is not.
        let old = std::time::UNIX_EPOCH + std::time::Duration::new(1_700_000_000, 5);
        let times = fs::FileTimes::new().set_modified(old);
        for folder in ["usr/lib", "usr"] {
            let folder = fs::File::open(system.join(folder)).unwrap();
            folder.set_times(times).unwrap();
        }
        add(&added, &system, "/usr/own/a", b"added", 0o644).unwrap();
        keep_times(&added, &system).unwrap();
        let of = |path: &str| fs::metadata(added.join(path)).unwrap().modified().unwrap();
        assert_eq!((of("usr"), of("usr/lib")), (old, old));
        assert!(of("usr/own") > old);
        assert!(fs::read_dir(system.join("usr/lib/x"))
            .unwrap()
            .next()
            .is_none());
        fs::remove_dir_all(&base).unwrap();
    }
}
