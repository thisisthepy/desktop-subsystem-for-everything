//! The first process of DSL's guest: one loop that waits for the distributions and for the host.
//!
//! The host says which distribution starts and which one ends, and that the guest powers off when
//! none is left. A guest without that host starts every distribution it has, and powers off with
//! the last one.

use std::collections::BTreeMap;
use std::io;
use std::os::fd::{AsRawFd, OwnedFd};
use std::os::unix::net::UnixDatagram;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use dsl_base_protocol::settings::host_name_of;
use dsl_base_protocol::types::{
    DisksRemoved, DistributionEnded, DistributionUp, MemoryUse, Settings, SettingsRead,
    ShellNotOpened, StartDistribution,
};
use dsl_base_protocol::{decode, local_hello, send, Body, LINK};
use dsl_integration::watch;
use dsx_transport::{host_link, Connection, TransportError};

use crate::attached::{self, Task, Tasks};
use crate::disks;
use crate::distribution::{self, Distribution, Mounting};
use crate::jobs;
use crate::programs::{self, Programs};
use crate::proxy;
use crate::services;
use crate::settings;
use crate::shell;
use crate::sys::{self, fail};
use crate::units;

/// The signal at which systemd, as the first process of a container, powers off: `SIGRTMIN+4` as
/// the distribution's C library counts (glibc, whose first is 34). The one this program is linked
/// with counts from 35, where the same words would ask for a reboot.
const SYSTEMD_POWER_OFF: libc::c_int = 34 + 4;

/// The words of the kernel's command line that DSL reads.
#[derive(Default)]
struct CommandLine {
    /// What a guest without a host starts.
    distributions: Vec<String>,
    /// Whether to say what runs in a distribution once it is up (`dsl.report`), for tests.
    report: bool,
}

impl CommandLine {
    fn read() -> Self {
        let mut line = CommandLine::default();
        let text = std::fs::read_to_string("/proc/cmdline").unwrap_or_default();
        for word in text.split_whitespace() {
            if let Some(ids) = word.strip_prefix("dsl.distros=") {
                line.distributions = ids
                    .split(',')
                    .filter(|id| !id.is_empty() && !id.contains('/') && *id != "." && *id != "..")
                    .map(str::to_owned)
                    .collect();
            } else if word == "dsl.report" {
                line.report = true;
            }
        }
        line
    }
}

/// A distribution that runs.
struct Running {
    id: String,
    /// Where its systemd says that it is up.
    notify: UnixDatagram,
    up: bool,
    /// Where it asks for programs of the host's.
    programs: Option<Programs>,
    /// Whether it has the host's time zone.
    follows_time_zone: bool,
    /// Whether it goes by the host's proxy, also when that comes or goes.
    follows_proxy: bool,
    /// Its settings when it is called as the host is.
    follows_host_name: Option<Settings>,
    /// Whether it was asked to end.
    asked: bool,
}

impl Running {
    /// Has the distribution whose systemd is `systemd` shut down.
    fn end(&mut self, systemd: libc::pid_t, force: bool) {
        self.asked = true;
        let signal = if force {
            libc::SIGKILL
        } else {
            SYSTEMD_POWER_OFF
        };
        // SAFETY: a signal to a child of this process that was not waited for yet.
        unsafe { libc::kill(systemd, signal) };
    }
}

/// A distribution that starts as soon as its disks are mounted, or whose tarball is written.
struct Beginning {
    start: StartDistribution,
    mounting: Mounting,
    /// Whether it was asked to end meanwhile.
    asked: bool,
}

/// DSL's service on the host, as long as it listens.
struct Host(Option<(Box<dyn Connection>, OwnedFd)>);

impl Host {
    /// Tells the service that the guest runs. Without it the distributions run all the same.
    fn reach() -> Host {
        let link = host_link::link(LINK).and_then(|link| {
            link.map(|link| {
                let waits = link.try_clone()?;
                Ok((host_link::framed(link), waits))
            })
            .transpose()
        });
        let mut host = Host(link.unwrap_or_else(|error| {
            eprintln!("dsl-init: the host's service: {error}");
            None
        }));
        let build = concat!("dsl-init ", env!("CARGO_PKG_VERSION"));
        host.tell(Body::Hello(local_hello(build)));
        host
    }

    fn tell(&mut self, body: Body) {
        let Some((connection, _)) = &mut self.0 else {
            return;
        };
        if let Err(error) = send(&mut **connection, body) {
            eprintln!("dsl-init: the host's service: {error}");
            self.0 = None;
        }
    }

    /// What is waited for until the service says something.
    fn fd(&self) -> libc::c_int {
        self.0.as_ref().map_or(-1, |(_, waits)| waits.as_raw_fd())
    }

    /// What the service said since it was asked last.
    fn asked(&mut self) -> Vec<Body> {
        let mut asked = Vec::new();
        while let Some((connection, _)) = &mut self.0 {
            match connection.recv(Some(Duration::ZERO)) {
                Ok(frame) => match decode(&frame) {
                    Ok(body) => asked.push(body),
                    Err(error) => eprintln!("dsl-init: the host's service: {error}"),
                },
                Err(TransportError::Timeout) => break,
                // It is gone. The distributions run until the power button.
                Err(_) => self.0 = None,
            }
        }
        asked
    }

    fn listens(&self) -> bool {
        self.0.is_some()
    }

    fn no_shell(&mut self, shell: u64, failure: String) {
        self.tell(Body::ShellNotOpened(ShellNotOpened { shell, failure }));
    }

    /// The distribution `id` ended, with `failure` when it was not asked to.
    fn ended(&mut self, id: &str, failure: String) {
        if !failure.is_empty() {
            eprintln!("dsl-init: {id} {failure}");
        }
        let id = id.to_owned();
        self.tell(Body::DistributionEnded(DistributionEnded { id, failure }));
    }
}

/// Asks for the jobs whose time has come and passed by `late` in every distribution that runs, and
/// gives when the next one's has.
fn ask_for_jobs(running: &BTreeMap<libc::pid_t, Running>, late: Duration) -> Option<Instant> {
    let places: Vec<_> = (running.values())
        .map(|one| Distribution::jobs(&one.id))
        .collect();
    jobs::ask(&places, SystemTime::now(), late).map(|left| Instant::now() + left)
}

/// What the kernel runs as `/sbin/poweroff` when the host presses the power button: the first
/// process is told, and stops the distributions.
pub fn power_off() -> ! {
    // SAFETY: a signal to the guest's first process, which waits for it.
    let sent = unsafe { libc::kill(1, libc::SIGTERM) };
    std::process::exit(i32::from(sent != 0));
}

pub fn main() -> ! {
    if std::process::id() != 1 {
        eprintln!("dsl-init is the guest's first process, and runs only as that");
        std::process::exit(1);
    }
    let end = run();
    if let Err(error) = &end {
        eprintln!("dsl-init: {error}");
    }
    attached::end();
    // SAFETY: nothing of the guest runs any more, or nothing can.
    unsafe {
        libc::sync();
        libc::reboot(libc::RB_POWER_OFF);
    }
    std::process::exit(1);
}

fn run() -> io::Result<()> {
    let quiet = libc::MS_NOSUID | libc::MS_NODEV | libc::MS_NOEXEC;
    sys::mount("proc", Path::new("/proc"), "proc", quiet, "")?;
    sys::mount("sysfs", Path::new("/sys"), "sysfs", quiet, "")?;
    sys::mount(
        "devtmpfs",
        Path::new("/dev"),
        "devtmpfs",
        libc::MS_NOSUID,
        "",
    )?;
    let cgroups = Path::new("/sys/fs/cgroup");
    sys::mount("cgroup2", cgroups, "cgroup2", quiet, "nsdelegate")?;
    distribution::share_controllers(cgroups)?;

    let line = CommandLine::read();
    let mut guest = Guest {
        host: Host::reach(),
        line,
        // Blocked before the first child, so none of its ends is missed.
        signals: sys::Signals::block(&[libc::SIGCHLD, libc::SIGTERM])?,
        // Tells the host the apps, and has the host's folders come and go.
        watch: watch::start()
            .inspect_err(|why| eprintln!("dsl-init: the host is not told of any app: {why}"))
            .ok(),
        beginning: BTreeMap::new(),
        running: BTreeMap::new(),
        shells: BTreeMap::new(),
        leaving: Vec::new(),
        disks: Tasks::default(),
        is_idle: false,
        time_zone: Vec::new(),
        host_name: String::new(),
        has_proxy: false,
        next_job: None,
        is_ending: false,
    };
    if crate::parts::host_has_programs() {
        programs::register();
    }
    if !guest.host.listens() {
        for id in guest.line.distributions.clone() {
            guest.begin(StartDistribution {
                id,
                ..StartDistribution::default()
            });
        }
    }
    // A distribution that nobody asked to end may end too: each one's systemd stops as at the
    // power button.
    while guest.has_any() || (guest.host.listens() && !guest.is_ending) {
        guest.wait()?;
    }
    Ok(())
}

/// How many places the loop waits at beside those of the systems.
const FIXED: usize = 4;

/// All that the loop has.
struct Guest {
    host: Host,
    line: CommandLine,
    signals: sys::Signals,
    watch: Option<watch::Watch>,
    /// The distributions that do not run yet, each by the process that mounts its disks.
    beginning: BTreeMap<libc::pid_t, Beginning>,
    /// The distributions, each by its systemd.
    running: BTreeMap<libc::pid_t, Running>,
    /// The processes that open a shell, until each is in its distribution.
    shells: BTreeMap<libc::pid_t, u64>,
    /// The distributions whose disks the host waits for, which something still had when it asked.
    leaving: Vec<String>,
    /// What is done with the disks that the user gave the distribution.
    disks: Tasks,
    /// Whether nobody uses the host.
    is_idle: bool,
    /// The host's time zone, by each of its names. None is known without that host.
    time_zone: Vec<String>,
    /// The host's name, as it last said; empty without one.
    host_name: String,
    has_proxy: bool,
    /// When the next job of a distribution is due, while the host is idle.
    next_job: Option<Instant>,
    /// Whether the guest powers off, so nothing starts any more.
    is_ending: bool,
}

impl Guest {
    /// Whether a distribution runs, or is about to.
    fn has_any(&self) -> bool {
        !self.running.is_empty() || !self.beginning.is_empty()
    }

    /// Waits until something happens, and does what is to be done then.
    fn wait(&mut self) -> io::Result<()> {
        // A place that is no descriptor is not waited for.
        let let_go = self.watch.as_ref().map_or(-1, watch::Watch::let_go);
        let mut waits = vec![
            wait_for(self.signals.fd()),
            wait_for(self.host.fd()),
            wait_for(let_go),
            wait_for(self.disks.fd()),
        ];
        waits.extend((self.running.values()).map(|one| wait_for(one.notify.as_raw_fd())));
        let asks = |one: &Running| one.programs.as_ref().map_or(-1, Programs::fd);
        waits.extend((self.running.values()).map(|one| wait_for(asks(one))));
        // A job that is further away than a wait can be long is looked at once more on the way. The
        // milliseconds are rounded up, or the last one would be spent awake.
        let wait = self.next_job.map_or(-1, |due| {
            let left = due.saturating_duration_since(Instant::now());
            let left = left.as_nanos().div_ceil(1_000_000);
            libc::c_int::try_from(left).unwrap_or(libc::c_int::MAX)
        });
        // SAFETY: a list of this length, which outlives the call.
        if unsafe { libc::poll(waits.as_mut_ptr(), waits.len() as libc::nfds_t, wait) } < 0 {
            if io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                return Ok(());
            }
            return Err(fail("waiting"));
        }
        for ((pid, one), wait) in self.running.iter_mut().zip(&waits[FIXED..]) {
            if wait.revents != 0 {
                let was_up = one.up;
                heard(*pid, one, self.line.report, &mut self.host);
                if one.up && !was_up {
                    self.disks.add(Task::Show(*pid));
                }
            }
        }
        for (one, wait) in (self.running.values()).zip(&waits[FIXED + self.running.len()..]) {
            let Some(programs) = one.programs.as_ref().filter(|_| wait.revents != 0) else {
                continue;
            };
            if let Err(error) = programs.answer() {
                let id = &one.id;
                eprintln!("dsl-init: {id} runs no program of the host's: {error}");
            }
        }
        if let Some(watch) = self.watch.as_ref().filter(|_| waits[2].revents != 0) {
            watch.heard();
        }
        self.remove_disks();
        if waits[1].revents != 0 {
            for asked in self.host.asked() {
                self.asked(asked);
            }
        }
        if waits[3].revents != 0 {
            let systems = self.up();
            self.disks.heard(&systems);
        }
        self.go_on_with_disks();
        if self.next_job.is_some_and(|due| due <= Instant::now()) {
            self.next_job = ask_for_jobs(&self.running, Duration::ZERO);
        }
        if waits[0].revents == 0 {
            return Ok(());
        }
        while let Some(signal) = self.signals.next()? {
            if signal == libc::SIGTERM {
                self.is_ending = true;
                for (pid, one) in &mut self.running {
                    one.end(*pid, false);
                }
                for one in self.beginning.values_mut() {
                    one.asked = true;
                }
            }
        }
        // One signal may stand for the ends of several children.
        while let Some((pid, status)) = sys::ended_child() {
            self.ended(pid, status);
        }
        self.remove_disks();
        self.go_on_with_disks();
        Ok(())
    }

    /// Whether a system has not its own mounts alone yet.
    fn one_starts(&self) -> bool {
        !self.beginning.is_empty() || self.running.values().any(|one| !one.up)
    }

    /// The first processes of the systems that are up.
    fn up(&self) -> Vec<libc::pid_t> {
        let up = self.running.iter().filter(|(_, one)| one.up);
        up.map(|(systemd, _)| *systemd).collect()
    }

    /// Does the next thing with the user's disks, unless one is done now.
    fn go_on_with_disks(&mut self) {
        let systems = self.up();
        for done in self.disks.go_on(&systems, self.one_starts()) {
            self.host.tell(Body::DiskDone(done));
        }
    }

    /// Closes the disks that the host waits for. A distribution that starts has what is mounted of the
    /// others for a moment, until its systemd runs with its own alone, and the thread that told the
    /// host of the apps closes the files it looked at. So a disk that is in use meanwhile is looked at
    /// again when either is over, which wakes this program. At any other time a program has it, and
    /// the host is told so.
    fn remove_disks(&mut self) {
        for id in std::mem::take(&mut self.leaving) {
            let one_starts = self.one_starts();
            let watched = (self.watch.as_ref()).is_some_and(|watch| watch.holds(&id));
            let failure = match disks::remove(&id) {
                Err(why)
                    if why.kind() == io::ErrorKind::ResourceBusy && (one_starts || watched) =>
                {
                    self.leaving.push(id);
                    continue;
                }
                Err(why) if why.kind() == io::ErrorKind::ResourceBusy => {
                    format!("a program still uses its files ({why})")
                }
                Err(why) => why.to_string(),
                Ok(()) => String::new(),
            };
            (self.host).tell(Body::DisksRemoved(DisksRemoved { id, failure }));
        }
    }

    /// Does what the host asks for.
    fn asked(&mut self, asked: Body) {
        match asked {
            Body::StartDistribution(start) => self.begin(start),
            Body::StopDistribution(stop) => {
                // One that ended meanwhile was said already.
                let one = self.running.iter_mut().find(|(_, one)| one.id == stop.id);
                if let Some((systemd, one)) = one {
                    one.end(*systemd, stop.force);
                }
                // The process that mounts its disks is left to finish: a file system that is made
                // halfway could never be used again. Nothing starts after it.
                for one in self.beginning.values_mut() {
                    one.asked |= one.start.id == stop.id;
                }
            }
            Body::OpenShell(asked) => {
                let up = |one: &Running| one.up && one.id == asked.distribution;
                let opened = match self.running.iter().find(|(_, one)| up(one)) {
                    Some((systemd, _)) => shell::open(&asked, *systemd, &self.signals),
                    None => Err(io::Error::other(format!(
                        "{} is not up",
                        asked.distribution
                    ))),
                };
                match opened {
                    Ok(pid) => drop(self.shells.insert(pid, asked.shell)),
                    Err(error) => self.host.no_shell(asked.shell, error.to_string()),
                }
            }
            Body::HostIdle(host) => {
                self.is_idle = host.idle;
                self.next_job = if host.idle {
                    ask_for_jobs(&self.running, Duration::ZERO)
                } else {
                    None
                };
            }
            Body::HostTimeZone(host) => {
                self.time_zone = host.names;
                for one in self.running.values().filter(|one| one.follows_time_zone) {
                    let root = Distribution::root(&one.id);
                    settings::follow_time_zone(&one.id, &root, &self.time_zone);
                }
            }
            Body::HostProxy(host) => {
                self.has_proxy = host.is_there;
                for one in self.running.values().filter(|one| one.follows_proxy) {
                    proxy::follow(&one.id, &Distribution::root(&one.id), self.has_proxy);
                }
            }
            Body::HostName(host) => {
                self.host_name = host.name;
                for (systemd, one) in &self.running {
                    let Some(settings) = &one.follows_host_name else {
                        continue;
                    };
                    let name = host_name_of(&one.id, settings, Some(&self.host_name));
                    let root = Distribution::root(&one.id);
                    let done = distribution::rename(*systemd, &name)
                        .and_then(|()| settings::write_name(&one.id, &root, settings, &name));
                    if let Err(why) = done {
                        eprintln!("dsl-init: {} does not have the host's name: {why}", one.id);
                    }
                }
            }
            Body::AskMemory(asked) => {
                let distributions = (self.running.iter())
                    .map(|(systemd, one)| distribution::memory(&one.id, *systemd))
                    .collect();
                self.host.tell(Body::MemoryUse(MemoryUse {
                    request: asked.request,
                    distributions,
                }));
            }
            // Whoever asks has ended it before.
            Body::RemoveDisks(asked) if self.ids().any(|one| *one == asked.id) => {
                let (id, failure) = (asked.id, "it still runs".to_owned());
                (self.host).tell(Body::DisksRemoved(DisksRemoved { id, failure }));
            }
            Body::RemoveDisks(asked) => {
                self.leaving.push(asked.id);
                self.remove_disks();
            }
            Body::AttachDisk(asked) => self.disks.add(Task::Attach(asked)),
            Body::DetachDisk(asked) => self.disks.add(Task::Detach(asked)),
            // With nothing left that runs, the loop is over.
            Body::PowerOff(_) => self.is_ending = true,
            _ => {}
        }
    }

    /// The distributions that run or are about to.
    fn ids(&self) -> impl Iterator<Item = &String> {
        let running = self.running.values().map(|one| &one.id);
        running.chain(self.beginning.values().map(|one| &one.start.id))
    }

    /// Begins the start of a distribution, whichever others run: its disks are mounted.
    fn begin(&mut self, start: StartDistribution) {
        let id = &start.id;
        if self.ids().any(|one| one == id) {
            return;
        }
        if self.is_ending {
            let why = "cannot start: the guest powers off";
            return self.host.ended(id, why.to_owned());
        }
        let mounting = match start.export {
            true => Mounting::begin_export(id),
            false => Mounting::begin(id),
        };
        match mounting {
            Ok(mounting) => {
                let one = Beginning {
                    start,
                    mounting,
                    asked: false,
                };
                self.beginning.insert(one.mounting.pid, one);
            }
            Err(error) => self.host.ended(id, format!("cannot start: {error}")),
        }
    }

    /// The process that mounts a distribution's disks ended with `status`.
    fn mounted(&mut self, one: Beginning, status: libc::c_int) {
        let done = one.mounting.end(status);
        let failure = match done {
            // The host heard over the tarball's link how that went.
            _ if one.start.export => String::new(),
            Ok(()) if !one.asked => return self.start(one.start),
            Ok(()) => String::new(),
            Err(_) if one.asked => String::new(),
            Err(why) => format!("cannot start: {why}"),
        };
        Distribution::clear(&one.start.id);
        self.host.ended(&one.start.id, failure);
    }

    /// Starts a distribution whose disks are mounted.
    fn start(&mut self, start: StartDistribution) {
        let id = &start.id;
        let others: Vec<String> = self.ids().cloned().collect();
        let started = Distribution {
            id,
            chosen: &start.chosen.clone().unwrap_or_default(),
            sandbox: start.sandbox,
            in_pieces: start.in_pieces,
            shares: &start.shares,
            programs: start.windows_programs.as_ref(),
            time_zone: &self.time_zone,
            host_name: &self.host_name,
            has_proxy: self.has_proxy,
            distribution_host_name: start.distribution_host_name.as_deref(),
            others: &others,
            shown: self.line.report,
        }
        .start(&self.signals);
        let started = match started {
            Ok(started) => started,
            Err(error) => return self.host.ended(id, format!("cannot start: {error}")),
        };
        if let Some(watch) = &self.watch {
            watch.add(watch::Distribution {
                id: id.clone(),
                root: Distribution::root(id),
                systemd: started.systemd,
                user: started.user,
                shares: Arc::new(started.shares),
                asks: Some(Arc::new(started.asks)),
            });
        }
        let one = Running {
            id: id.clone(),
            notify: started.notify,
            up: false,
            programs: started.programs,
            follows_time_zone: started.follows_time_zone,
            follows_proxy: started.follows_proxy,
            follows_host_name: started.follows_host_name,
            asked: false,
        };
        // A job that waited too long for the host to be idle starts now.
        jobs::ask(&[Distribution::jobs(id)], SystemTime::now(), jobs::TOO_LATE);
        self.running.insert(started.systemd, one);
        if self.is_idle {
            self.next_job = ask_for_jobs(&self.running, Duration::ZERO);
        }
        // From here on the host's folders can change in it.
        self.host.tell(Body::SettingsRead(SettingsRead {
            id: id.clone(),
            first: Some(started.first),
        }));
    }

    /// The child `pid` of this process ended.
    fn ended(&mut self, pid: libc::pid_t, status: libc::c_int) {
        if let Some(shell) = self.shells.remove(&pid) {
            if status != 0 {
                let why = "the guest could not open a shell".to_owned();
                self.host.no_shell(shell, why);
            }
            return;
        }
        if let Some(one) = self.beginning.remove(&pid) {
            return self.mounted(one, status);
        }
        if let Some(done) = self.disks.ended(pid) {
            if let Some(done) = done {
                self.host.tell(Body::DiskDone(done));
            }
            return;
        }
        let Some(one) = self.running.remove(&pid) else {
            return;
        };
        if let Some(watch) = &self.watch {
            watch.remove(&one.id);
        }
        Distribution::clear(&one.id);
        // A distribution that powered itself off ends as if by an interrupt.
        let off = libc::WIFSIGNALED(status) && libc::WTERMSIG(status) == libc::SIGINT;
        if off {
            println!("dsl-init: {} powered off", one.id);
        }
        let failure = if off || one.asked {
            String::new()
        } else {
            format!("ended by itself ({status:#x})")
        };
        self.host.ended(&one.id, failure);
    }
}

fn wait_for(fd: i32) -> libc::pollfd {
    libc::pollfd {
        fd,
        events: libc::POLLIN,
        revents: 0,
    }
}

/// What a distribution's systemd said: `READY=1` once everything it was told to start is up.
fn heard(pid: libc::pid_t, one: &mut Running, report: bool, host: &mut Host) {
    let mut bytes = [0; 4096];
    while let Ok(length) = one.notify.recv(&mut bytes) {
        let text = String::from_utf8_lossy(&bytes[..length]);
        if one.up || !text.lines().any(|line| line == "READY=1") {
            continue;
        }
        one.up = true;
        let root = Distribution::root(&one.id);
        services::generators_again(&root);
        services::let_users_in(&root);
        if one.asked {
            // It may have been asked before it could hear it.
            one.end(pid, false);
        }
        println!("dsl-init: {} is up", one.id);
        let id = one.id.clone();
        host.tell(Body::DistributionUp(DistributionUp { id }));
        if report {
            match distribution::processes(pid) {
                Ok(processes) => {
                    for (number, name) in processes {
                        println!("dsl-init: {} runs {number} {name}", one.id);
                    }
                    println!("dsl-init: {} said all it runs", one.id);
                }
                Err(error) => eprintln!("dsl-init: {} did not say what it runs: {error}", one.id),
            }
        }
        // What the user turned on starts now.
        let place = root.join(units::UP.trim_start_matches('/'));
        if let Err(error) = std::fs::write(place, "") {
            eprintln!("dsl-init: {}'s services do not start: {error}", one.id);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dsl_base_protocol::types::{AskMemory, RemoveDisks, StopDistribution};
    use dsx_transport::memory::{connection_pair, MemoryConnection};

    /// A guest whose distribution `a` has its disks mounted still, by a process that is not there.
    fn guest() -> (Guest, MemoryConnection) {
        let (ours, theirs) = connection_pair();
        let waits = std::os::unix::net::UnixStream::pair().unwrap().0;
        let start = StartDistribution {
            id: "a".into(),
            ..StartDistribution::default()
        };
        let one = Beginning {
            start,
            mounting: Mounting::of(1, "no room"),
            asked: false,
        };
        let guest = Guest {
            host: Host(Some((Box::new(theirs), waits.into()))),
            line: CommandLine {
                distributions: vec!["a".into(), "b".into()],
                report: false,
            },
            signals: sys::Signals::block(&[]).unwrap(),
            watch: None,
            beginning: BTreeMap::from([(1, one)]),
            running: BTreeMap::new(),
            shells: BTreeMap::new(),
            leaving: Vec::new(),
            disks: Tasks::default(),
            is_idle: false,
            time_zone: Vec::new(),
            host_name: String::new(),
            has_proxy: false,
            next_job: None,
            is_ending: false,
        };
        (guest, ours)
    }

    fn told(host: &mut MemoryConnection) -> Body {
        decode(&host.recv(None).unwrap()).unwrap()
    }

    fn ended(host: &mut MemoryConnection) -> (String, String) {
        match told(host) {
            Body::DistributionEnded(ended) => (ended.id, ended.failure),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn l_fr13_the_host_is_answered_while_the_disks_of_a_distribution_are_mounted() {
        let (mut guest, mut host) = guest();
        guest.asked(Body::AskMemory(AskMemory { request: 7 }));
        match told(&mut host) {
            Body::MemoryUse(used) => assert_eq!((used.request, used.distributions.len()), (7, 0)),
            other => panic!("{other:?}"),
        }
        // Asked for twice, it is begun once.
        guest.begin(guest.beginning[&1].start.clone());
        assert_eq!(guest.beginning.len(), 1);
        guest.asked(Body::StopDistribution(StopDistribution {
            id: "a".into(),
            force: false,
        }));
        // It is off once its disks are nobody's any more, and was not started for that.
        assert!(guest.has_any());
        guest.ended(1, 0);
        assert_eq!(ended(&mut host), ("a".into(), String::new()));
        assert!(!guest.has_any());
    }

    #[test]
    fn l_fr13_a_distribution_whose_disks_cannot_be_mounted_says_why() {
        let (mut guest, mut host) = guest();
        guest.ended(1, 1 << 8);
        let (id, failure) = ended(&mut host);
        assert_eq!(
            (id.as_str(), failure.as_str()),
            ("a", "cannot start: no room")
        );
        assert!(!guest.has_any());
    }

    #[test]
    fn l_fr14_an_export_that_failed_is_no_failed_start() {
        let (mut guest, mut host) = guest();
        guest.beginning.get_mut(&1).unwrap().start.export = true;
        guest.ended(1, 1 << 8);
        assert_eq!(ended(&mut host), ("a".into(), String::new()));
        assert!(!guest.has_any());
    }

    #[test]
    fn l_fr15_the_disks_of_a_distribution_stay_while_it_starts() {
        let (mut guest, mut host) = guest();
        let ask = |id: &str| Body::RemoveDisks(RemoveDisks { id: id.into() });
        let mut asked = |guest: &mut Guest, id: &str| {
            guest.asked(ask(id));
            match told(&mut host) {
                Body::DisksRemoved(said) => (said.id, said.failure.is_empty()),
                other => panic!("{other:?}"),
            }
        };
        assert_eq!(asked(&mut guest, "a"), ("a".into(), false));
        // One that never started here has none.
        assert_eq!(asked(&mut guest, "b"), ("b".into(), true));
        assert!(guest.leaving.is_empty());
    }
}
