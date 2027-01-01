//! Which distributions run: one starts and ends while the others go on.
//!
//! Each runs on a kernel of its own ([`crate::kernels`]), whose process starts with the first system that
//! is asked for on it and has the folders of that distribution ([`crate::held`]). The first program of its
//! guest starts a system when this service says so ([`Power::start`]). Whoever needs a distribution has it
//! started: a shell, an app of the start menu, and a program of the host that opens its files. Once
//! nothing runs on a kernel its guest powers off, and with the last kernel this service ends.
//!
//! One can be moved, removed or exported while the others go on: it is ended, starts for nobody
//! meanwhile, and no kernel has its files open ([`Power::release`]).

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use dsl_base_protocol::types::{
    AskMemory, DisksRemoved, DistributionMemory, HostIdle, HostProxy, MemoryUse, OpenShell,
    PowerOff, RemoveDisks, SettingsRead, StartDistribution, StopDistribution,
};
use dsl_base_protocol::Body;
use dsx_api::answers::Owed;
use dsx_transport::Connection;

use crate::disks::Disks;
use crate::exports::Exports;
use crate::held::Pieces;
use crate::integration::is_sandbox;
use crate::kernels::{Guest, Kernels, Starts};
use crate::looking::{Looking, Looks};
use crate::programs::Programs;
use crate::session::{KeptOff, KernelEnd, Left, NoStart, Session};
use crate::shells::Shells;
use crate::systems::kernel_of;
use crate::{install, layout, own_settings, system_pieces};

/// Gives what a distribution sees of the host's folders, as words for the guest.
type SharesOf = dyn Fn(&str) -> Vec<String> + Send + Sync;

/// Takes the installed distributions as they are from now on.
type Installed = dyn Fn(&[String]) + Send + Sync;

/// What the integration has to do with a distribution's start.
pub struct Joined {
    pub shares: Box<SharesOf>,
    /// Its own file was read, which may turn the host's drives off. Called on a thread that may
    /// wait.
    pub settings_read: Arc<dyn Fn(&str) + Send + Sync>,
    pub installed: Box<Installed>,
}

/// Hears how the first kernel's start went.
type Came = Box<dyn FnOnce(Result<(), String>) + Send>;

pub struct Power {
    pub(crate) state: PathBuf,
    pub(crate) session: Arc<Session>,
    pub(crate) shells: Arc<Shells>,
    looking: Arc<Looking>,
    joined: OnceLock<Joined>,
    pub(crate) kernels: Arc<Kernels>,
    pub(crate) disks: Disks,
    starts: OnceLock<Box<dyn Starts>>,
    pieces: Arc<Pieces>,
    exports: Arc<Exports>,
    programs: Arc<Programs>,
    first: Mutex<Option<Came>>,
    /// Why the last kernel that ended did.
    last_why: Mutex<Option<String>>,
    /// Whether nobody uses the host.
    is_idle: Mutex<bool>,
    /// Whether the host's user goes through a proxy.
    has_proxy: Mutex<bool>,
}

impl Power {
    pub fn new(
        state: &Path,
        session: Arc<Session>,
        shells: Arc<Shells>,
        looking: Arc<Looking>,
        kernels: Arc<Kernels>,
    ) -> Power {
        Power {
            state: state.to_owned(),
            session,
            shells,
            looking,
            joined: OnceLock::new(),
            kernels,
            disks: Disks::default(),
            starts: OnceLock::new(),
            pieces: Arc::new(Pieces::new(state)),
            exports: Arc::default(),
            programs: Arc::new(Programs::new(state)),
            first: Mutex::default(),
            last_why: Mutex::default(),
            is_idle: Mutex::default(),
            has_proxy: Mutex::default(),
        }
    }

    /// Joins the integration with every start from here on. Once, before the first.
    pub fn join(&self, joined: Joined) {
        let _ = self.joined.set(joined);
    }

    /// The kernels are started by `starts` from here on. Once, before the first.
    pub fn start_with(&self, starts: Box<dyn Starts>) {
        let _ = self.starts.set(starts);
    }

    /// Starts what is asked for already. `came` is called once, when the first program of the first kernel
    /// is there, or with why it is not.
    pub fn begin_first(&self, came: impl FnOnce(Result<(), String>) + Send + 'static) {
        *self.first.lock().unwrap_or_else(PoisonError::into_inner) = Some(Box::new(came));
        for id in self.session.on() {
            self.begin(&id, false);
        }
    }

    fn came(&self, how: impl FnOnce() -> Result<(), String>) {
        let came = (self.first.lock().unwrap_or_else(PoisonError::into_inner)).take();
        if let Some(came) = came {
            came(how());
        }
    }

    /// Why the last kernel ended; `None` when none ran.
    pub fn last_why(&self) -> Option<String> {
        (self.last_why.lock().unwrap_or_else(PoisonError::into_inner)).clone()
    }

    /// The kernel of `id`, which runs.
    #[cfg(test)]
    pub fn kernel(&self, id: &str) -> Arc<Guest> {
        self.kernels.of(id).expect("its kernel does not run")
    }

    /// What brings the pieces of the systems.
    pub fn pieces(&self) -> &Arc<Pieces> {
        &self.pieces
    }

    /// A distribution is up.
    pub fn is_up(&self, id: &str) {
        if self.pieces.has_started(id) {
            self.session.lacks(id);
        }
    }

    /// A start of a distribution may run these files.
    pub fn may_start(&self, starts: &dsl_integration_protocol::Starts) -> Result<(), String> {
        self.pieces.may_start(starts)
    }

    /// Passes the tarballs on that the guest writes.
    pub fn exports(&self) -> &Arc<Exports> {
        &self.exports
    }

    /// Knows which distribution asks for a program of the host's.
    pub fn programs(&self) -> &Arc<Programs> {
        &self.programs
    }

    /// Goes by the list of the installed distributions as it is now.
    pub fn read_installed(&self) -> Result<(), String> {
        let installed = install::installed_now(&self.state)?;
        self.session.set_all(installed.ids());
        if let Some(joined) = self.joined.get() {
            (joined.installed)(installed.ids());
        }
        Ok(())
    }

    /// Has the distribution `id` run, and does not wait until it does.
    pub fn start(&self, id: &str) -> Result<(), NoStart> {
        if !self.session.has(id) {
            // Whoever installed it may have ended before it could say so.
            self.read_installed()?;
        }
        if !self.session.begin(id)? {
            return Ok(());
        }
        self.begin(id, false);
        Ok(())
    }

    /// Has the distribution `id`, which is awaited, start or its tarball written: at once when its kernel
    /// is there, and else as soon as it is. A kernel that does not run is started.
    fn begin(&self, id: &str, export: bool) {
        let kernel = kernel_of(id);
        let (guest, is_new) = {
            // With this held no kernel goes, nor does another begin the same one.
            let mut kernels = self.kernels.now();
            let guest = kernels.get(kernel);
            if self.session.is_over() || !self.session.is_awaited(id) {
                if guest.is_none() {
                    // It is not to come any more.
                    let why = "DSL is shutting down".to_owned();
                    let (failed, again) = (false, false);
                    let end = KernelEnd { why, failed, again };
                    self.session.kernel_ended(kernel, &end);
                }
                drop(kernels);
                if let Some(exported) = self.exports.ended(id, "DSL is shutting down") {
                    exported.say();
                }
                return;
            }
            let is_new = guest.is_none();
            (guest.unwrap_or_else(|| kernels.add(kernel)), is_new)
        };
        if guest.wants(id, export) {
            return self.tell_start(id, export);
        }
        if !is_new {
            return;
        }
        let started = match self.starts.get() {
            Some(starts) => starts.start(&guest),
            None => Err("DSL is not ready to start a kernel yet".to_owned()),
        };
        if let Err(why) = started {
            eprintln!("dsl-hostd: {kernel}: {why}");
            let (failed, again) = (true, false);
            self.kernel_is_gone(&guest, &KernelEnd { why, failed, again });
        }
    }

    /// The process of a kernel is gone, or did not start. Says whether that was the last, with which this
    /// service ends.
    pub fn kernel_is_gone(&self, guest: &Guest, end: &KernelEnd) -> bool {
        self.came(|| Err(end.why.clone()));
        *self.last_why.lock().unwrap_or_else(PoisonError::into_inner) = Some(end.why.clone());
        guest.is_gone();
        if let Some(held) = guest.held() {
            held.over();
        }
        self.disks_are_gone(&guest.kernel);
        self.shells.guest_is_gone(&guest.kernel);
        let (left, written) = {
            let mut kernels = self.kernels.now();
            kernels.remove(guest);
            // Before anybody can ask for the next one.
            let written = self.exports.over(&guest.kernel);
            (self.session.kernel_ended(&guest.kernel, end), written)
        };
        written.into_iter().for_each(|last| last.say());
        match left {
            Left::Again(ids) => {
                for id in ids {
                    self.begin(&id, false);
                }
                false
            }
            Left::Others => false,
            Left::Nothing => true,
        }
    }

    fn tell_start(&self, id: &str, export: bool) {
        let given = self.kernels.of(id);
        let given = given.as_ref().and_then(|guest| guest.held());
        if let Some(Err(why)) = given.map(|held| held.give(id)) {
            return self.ended(id, &format!("cannot start: {why}"));
        }
        let shares = self.joined.get().map(|joined| (joined.shares)(id));
        // An export runs nothing.
        let programs = if export {
            Ok(None)
        } else {
            self.programs.starts(id)
        };
        let windows_programs = programs.unwrap_or_else(|why| {
            eprintln!("dsl-hostd: {id} runs no programs of Windows: {why}");
            None
        });
        let start = StartDistribution {
            id: id.to_owned(),
            chosen: Some(own_settings::chosen(&self.state, id)),
            distribution_host_name: own_settings::distribution_host_name(&self.state, id),
            sandbox: is_sandbox(),
            shares: shares.unwrap_or_default(),
            export,
            windows_programs,
            in_pieces: system_pieces::is_in_pieces(&layout::system(&self.state, id)),
        };
        self.shells
            .tell_guest(kernel_of(id), Body::StartDistribution(start));
        // Only by force one ends that did not come up. What was said of it before this, or before there was
        // anybody to hear it, was of nothing that the guest knows.
        if self.session.is_ending(id) {
            self.tell_stop(id, true);
        }
    }

    fn tell_stop(&self, id: &str, force: bool) {
        let kernel = kernel_of(id);
        let id = id.to_owned();
        self.shells.tell_guest(
            kernel,
            Body::StopDistribution(StopDistribution { id, force }),
        );
    }

    /// The user of a distribution installed something there.
    pub fn user_installed(
        &self,
        installed: &dsl_integration_protocol::Installed,
    ) -> Result<(), String> {
        self.pieces.user_installed(installed)
    }

    /// Changes the features of a distribution, whether it runs or not.
    pub fn change_features(
        &self,
        asked: &dsl_integration_protocol::ChangeFeatures,
    ) -> Result<(), String> {
        self.pieces.change_features(asked)
    }

    /// Has the distribution `id` run, and waits until it is up.
    pub fn start_and_wait(&self, id: &str) -> Result<(), NoStart> {
        self.start(id)?;
        Ok(self.session.wait_until_up(id)?)
    }

    /// Ends the distribution `id`, and waits until it is off. The others go on.
    pub fn stop(&self, id: &str, force: bool) {
        let end = self.session.begin_end(id, force);
        if end.begins {
            self.tell_stop(id, force);
        }
        self.session.wait_until_off(&end);
    }

    /// Ends the distribution `id`, and has whatever kernel has them let go of all of its files. It starts for
    /// nobody before [`Session::let_start`], unless this failed. False when this service ends instead, as
    /// it does with the last kernel.
    pub fn release(&self, id: &str) -> Result<bool, String> {
        if let Err(why) = self.session.keep_off(id, KeptOff::Released) {
            // Whoever had it released when the service ended leaves it kept off.
            return match self.session.is_over() {
                true => Ok(false),
                false => Err(why),
            };
        }
        self.stop(id, false);
        // Its own kernel went with it, unless another system runs there.
        let done = self.kernels.of(id).map_or(Ok(()), |guest| {
            let closed = self.close_disks(&guest, id)?;
            match guest.held().filter(|_| closed) {
                Some(held) => held
                    .take_back(id)
                    .map_err(|why| format!("{id} is still in use: {why}")),
                None => Ok(()),
            }
        });
        if done.is_err() {
            self.session.let_start(id);
        }
        done.map(|()| !self.session.is_over())
    }

    /// Has the guest close the disks of `id`, which is off. False when its kernel is gone.
    fn close_disks(&self, guest: &Guest, id: &str) -> Result<bool, String> {
        let asked = guest.ask_to_close(id, || {
            let id = id.to_owned();
            let remove = Body::RemoveDisks(RemoveDisks { id });
            self.shells.tell_guest(&guest.kernel, remove);
        });
        match asked.map(|answer| answer.recv()) {
            Some(Ok(failure)) if failure.is_empty() => Ok(true),
            Some(Ok(failure)) => Err(format!("{id} is still in use: {failure}")),
            Some(Err(_)) | None => Ok(false),
        }
    }

    /// Ends the distribution `id`, and has the guest write its tarball to `to`, which hears when it
    /// ends too. `ready` is called with `to` first, once the tarball is what comes next, or with why
    /// none does. When DSL stops before that, `to` is closed once nothing runs.
    pub fn export(
        &self,
        id: &str,
        mut to: Box<dyn Connection>,
        owed: Owed,
        ready: impl FnOnce(&mut dyn Connection, Result<(), String>),
    ) {
        if !self.session.has(id) {
            // As for a start.
            let _ = self.read_installed();
        }
        let kept = match self.session.has(id) {
            true => self.session.keep_off(id, KeptOff::ToExport),
            false => Err(format!("{id} is not installed")),
        };
        if let Err(why) = kept {
            return ready(&mut *to, Err(why));
        }
        self.stop(id, false);
        if !self.session.begin_export(id) {
            self.session.let_start(id);
            return self.session.wait_until_stopped();
        }
        ready(&mut *to, Ok(()));
        self.exports.wait(id, to, owed);
        self.begin(id, true);
    }

    /// Has the service end when no distribution runs, nor is to.
    pub fn end_if_unused(&self) {
        self.session.end_if_unused();
    }

    /// Opens the shell that is asked for, in a distribution that starts for it when it is off. No
    /// user is the distribution's default user. Whoever asked keeps what counts it as open until it
    /// ends.
    pub fn shell(&self, mut asked: OpenShell) -> Result<(Box<dyn Connection>, Looks), NoStart> {
        // From before it opens: one that ends meanwhile was not the last.
        let looks = self.looking.shell(&asked.distribution);
        self.start_and_wait(&asked.distribution)?;
        if asked.user.is_empty() {
            asked.user = self.default_user(&asked.distribution);
            // A user that is gone locks nobody out of the distribution.
            asked.user_or_root = true;
        }
        Ok((self.shells.open(asked)?, looks))
    }

    /// Whose the shells, the apps and the files of the distribution `id` are that the host opens
    /// without naming anybody.
    pub fn default_user(&self, id: &str) -> String {
        own_settings::default_user(&self.state, id)
    }

    /// How much memory the programs of each distribution that runs use, as each guest counts it now.
    pub fn memory(&self) -> Vec<DistributionMemory> {
        let ask = |guest: Arc<Guest>| {
            guest.ask_memory(|request| {
                let ask = Body::AskMemory(AskMemory { request });
                self.shells.tell_guest(&guest.kernel, ask);
            })
        };
        // All of them count at once.
        let answers: Vec<_> = self.kernels.all().into_iter().filter_map(ask).collect();
        // One that went meanwhile gives no answer, and uses none.
        let used = answers.into_iter().filter_map(|answer| answer.recv().ok());
        used.flatten().collect()
    }

    /// The first program of a kernel's guest takes messages.
    pub fn guest_is_there(&self, guest: &Guest) {
        {
            let is_idle = self.is_idle.lock().unwrap_or_else(PoisonError::into_inner);
            let has_proxy = self
                .has_proxy
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            let wanted = guest.is_there();
            if *is_idle {
                self.tell_idle(guest, true);
            }
            // Before it is told to start anything, whose services read it once.
            if *has_proxy {
                self.tell_proxy(guest, true);
            }
            drop((is_idle, has_proxy));
            for (id, export) in wanted {
                self.tell_start(&id, export);
            }
        }
        self.came(|| Ok(()));
    }

    /// The user opened an app of the distribution `id`, which runs.
    pub fn app_opens(&self, id: &str) {
        if let Some(guest) = self.kernels.of(id) {
            guest.orders.app_opens();
        }
    }

    /// Nobody uses the host any more, or somebody does again: the distributions' own jobs start in
    /// between.
    pub fn host_is_idle(&self, idle: bool) {
        let mut is_idle = self.is_idle.lock().unwrap_or_else(PoisonError::into_inner);
        *is_idle = idle;
        // One that only starts hears it once it is there.
        for guest in self.kernels.all() {
            self.tell_idle(&guest, idle);
        }
    }

    /// The host's user goes through a proxy from now on, or through none.
    pub fn host_has_proxy(&self, is_there: bool) {
        let mut has_proxy = self
            .has_proxy
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        *has_proxy = is_there;
        // One that only starts hears it once it is there.
        for guest in self.kernels.all() {
            self.tell_proxy(&guest, is_there);
        }
    }

    fn tell_proxy(&self, guest: &Guest, is_there: bool) {
        self.shells
            .tell_guest(&guest.kernel, Body::HostProxy(HostProxy { is_there }));
    }

    fn tell_idle(&self, guest: &Guest, idle: bool) {
        self.shells
            .tell_guest(&guest.kernel, Body::HostIdle(HostIdle { idle }));
    }

    /// A guest closed the disks of a distribution, or says why not.
    pub fn disks_removed(&self, guest: &Guest, removed: DisksRemoved) {
        guest.disks_closed(&removed.id, removed.failure);
    }

    /// A guest counted the memory.
    pub fn memory_use(&self, guest: &Guest, used: MemoryUse) {
        guest.memory_use(used.request, used.distributions);
    }

    /// The file systems of a distribution are there, and its own settings were read.
    pub fn settings_read(&self, read: SettingsRead) {
        let SettingsRead { id, first } = read;
        // The guest names it: only what was asked for is a folder of the state.
        if !self.session.is_on(&id) {
            return;
        }
        let first = first.unwrap_or_default();
        if let Err(why) = own_settings::keep_first(&self.state, &id, &first) {
            eprintln!("dsl-hostd: what {id} sets itself is not kept: {why}");
        }
        self.session.there(&id);
        if let Some(joined) = self.joined.get() {
            let settings_read = Arc::clone(&joined.settings_read);
            let run = move || settings_read(&id);
            let done = std::thread::Builder::new()
                .name("dsl-settings".into())
                .spawn(run);
            if let Err(why) = done {
                eprintln!("dsl-hostd: what a distribution sets itself is not heard: {why}");
            }
        }
    }

    /// A distribution ended. With the last one on its kernel that powers off, and nobody has to press its
    /// power button.
    pub fn ended(&self, id: &str, failure: &str) {
        let exported = self.exports.ended(id, failure);
        let lacks = self.pieces.has_started(id);
        let failure = match lacks && !failure.is_empty() {
            true => format!(
                "it could not start without the internet, as some of its parts are not on this computer yet. \
                 They come once there is a connection ({failure})"
            ),
            false => failure.to_owned(),
        };
        let is_last = self.session.ended(id, &failure);
        self.pieces.look_for_unused(id);
        // Whoever exported it may ask for its start next, which it can have only now.
        if let Some(exported) = exported {
            exported.say();
        }
        if is_last {
            self.shells
                .tell_guest(kernel_of(id), Body::PowerOff(PowerOff {}));
        }
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use crate::looking::tests::counting;
    use crate::own_settings::Setting;
    use crate::session::tests::ends;
    use dsl_base_protocol::decode;
    use dsl_base_protocol::types::Settings;
    use dsx_api::answers::Answers;
    use dsx_transport::memory::{connection_pair, MemoryConnection};
    use dsx_transport::{FrameSender, TransportError};
    use std::sync::atomic::Ordering;
    use std::sync::mpsc::{channel, Receiver, Sender};
    use std::time::Duration;

    /// Gives each kernel that starts to the test, with the first program's end of its connection.
    pub struct Started(pub Mutex<Sender<Process>>, pub Arc<Shells>);

    pub type Process = (Arc<Guest>, MemoryConnection);

    impl Starts for Started {
        fn start(&self, guest: &Arc<Guest>) -> Result<(), String> {
            let (service, first) = connection_pair();
            self.1
                .guest_is_there(&guest.kernel, service.try_clone_sender());
            let to = self.0.lock().unwrap();
            // Not every test looks at them.
            let _ = to.send((Arc::clone(guest), first));
            Ok(())
        }
    }

    /// A service with the distributions `a` and `b`, of which `a` starts first, and the kernels it starts.
    fn power(name: &str) -> (Arc<Power>, Receiver<Process>, PathBuf) {
        looked_at(name, Arc::new(Looking::new(|_| ())))
    }

    fn looked_at(name: &str, looking: Arc<Looking>) -> (Arc<Power>, Receiver<Process>, PathBuf) {
        let state = std::env::temp_dir().join(format!("dsl-power-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&state);
        std::fs::create_dir_all(&state).unwrap();
        let session = Session::new(&["a".into(), "b".into()], &["a".into()]);
        let session = Arc::new(session);
        let shells = Arc::new(Shells::new(Arc::clone(&session)));
        let kernels = Arc::default();
        let power = Power::new(&state, session, Arc::clone(&shells), looking, kernels);
        let (starts, started) = channel();
        power.start_with(Box::new(Started(Mutex::new(starts), shells)));
        power.begin_first(|_| ());
        (Arc::new(power), started, state)
    }

    /// The next kernel that starts, whose first program is there at once.
    fn there(power: &Power, kernels: &Receiver<Process>) -> Process {
        let process = kernels.recv().unwrap();
        power.guest_is_there(&process.0);
        process
    }

    /// The process of the kernel ends as it was told to.
    pub fn off(power: &Power, guest: &Guest) -> bool {
        let end = KernelEnd {
            why: "every distribution shut down".into(),
            failed: false,
            again: false,
        };
        power.kernel_is_gone(guest, &end)
    }

    fn told(guest: &mut MemoryConnection) -> Body {
        decode(&guest.recv(None).unwrap()).unwrap()
    }

    fn started(guest: &mut MemoryConnection) -> StartDistribution {
        match told(guest) {
            Body::StartDistribution(start) => start,
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn l_fr13_only_the_distribution_that_is_asked_for_starts() {
        let (power, kernels, state) = power("starts");
        own_settings::choose(&state, "b", Setting::HostName, Some("work")).unwrap();
        let (_a, mut guest) = there(&power, &kernels);
        assert_eq!(started(&mut guest).id, "a");
        power.session.up("a");
        // Asked for again it is there already.
        power.start_and_wait("a").unwrap();
        power.start("b").unwrap();
        // On a kernel of its own.
        let (b, mut other) = there(&power, &kernels);
        assert_eq!(b.kernel, "b");
        let start = started(&mut other);
        assert_eq!(start.id, "b");
        // With what the user chose for that one.
        assert_eq!(start.chosen.unwrap().host_name.as_deref(), Some("work"));
        assert!(power.start("c").is_err());
        assert!(kernels.try_recv().is_err());
        std::fs::remove_dir_all(state).unwrap();
    }

    #[test]
    fn l_fr18_each_start_has_a_key_of_its_own_for_programs_of_windows() {
        let (power, kernels, state) = power("programs");
        power.start("b").unwrap();
        let start = || started(&mut there(&power, &kernels).1);
        let [a, b] = [start(), start()].map(|start| start.windows_programs);
        assert_eq!((a.is_some(), b.is_some()), (cfg!(windows), cfg!(windows)));
        if let (Some(a), Some(b)) = (a, b) {
            assert_ne!(a.key, b.key);
        }
        std::fs::remove_dir_all(state).unwrap();
    }

    #[test]
    fn l_fr13_a_kernel_powers_off_with_its_distribution_and_no_other_does() {
        let (power, kernels, state) = power("ends");
        let (a, mut guest) = there(&power, &kernels);
        started(&mut guest);
        power.session.up("a");
        power.start("b").unwrap();
        let (b, mut other) = there(&power, &kernels);
        assert_ne!(a.number, b.number);
        started(&mut other);
        power.session.up("b");
        let stopping = {
            let power = Arc::clone(&power);
            std::thread::spawn(move || power.stop("b", false))
        };
        let Body::StopDistribution(stop) = told(&mut other) else {
            panic!("the guest was told something else");
        };
        assert_eq!((stop.id.as_str(), stop.force), ("b", false));
        power.ended("b", "");
        assert!(matches!(told(&mut other), Body::PowerOff(_)));
        assert!(!stopping.is_finished(), "its kernel still runs");
        assert!(!off(&power, &b));
        ends("the end of b", stopping);
        assert!(power.session.is_on("a"));
        // One that is off is not asked to end, so the next word is of `a`.
        power.stop("b", true);
        power.ended("a", "");
        assert!(matches!(told(&mut guest), Body::PowerOff(_)));
        assert!(off(&power, &a), "it was the last");
        assert!(power.start("a").is_err());
        std::fs::remove_dir_all(state).unwrap();
    }

    /// The way to a first program, on which something else happens as soon as a distribution is told to end.
    struct Meanwhile<F>(Option<F>);

    impl<F: FnOnce() + Send> FrameSender for Meanwhile<F> {
        fn send(&mut self, frame: &[u8]) -> Result<(), TransportError> {
            if matches!(decode(frame), Ok(Body::StopDistribution(_))) {
                if let Some(happens) = self.0.take() {
                    happens();
                }
            }
            Ok(())
        }
    }

    #[test]
    fn l_fr13_whoever_ends_a_distribution_hears_it_although_another_starts_it_at_once() {
        let (power, kernels, state) = power("crossed");
        let (_a, _guest) = there(&power, &kernels);
        power.session.up("a");
        power.start("b").unwrap();
        let (_b, _other) = there(&power, &kernels);
        power.session.up("b");
        // All of it before the one who ends it begins to wait: it ends, its kernel goes and a shell opens.
        let session = Arc::clone(&power.session);
        let happens = move || {
            session.ended("b", "");
            let (why, failed, again) = (String::new(), false, false);
            session.kernel_ended("b", &KernelEnd { why, failed, again });
            assert_eq!(session.begin("b"), Ok(true));
        };
        let way = Box::new(Meanwhile(Some(happens)));
        power.shells.guest_is_there("b", Some(way));
        let stopping = {
            let power = Arc::clone(&power);
            std::thread::spawn(move || power.stop("b", false))
        };
        ends("the end of b, which is on again", stopping);
        assert!(power.session.is_on("b"), "the other one has it");
        std::fs::remove_dir_all(state).unwrap();
    }

    #[test]
    fn l_fr13_one_that_is_ended_by_force_before_its_kernel_is_there_ends() {
        let (power, kernels, state) = power("forced");
        let (_a, _guest) = there(&power, &kernels);
        power.session.up("a");
        power.start("b").unwrap();
        let (b, mut other) = kernels.recv().unwrap();
        let stopping = {
            let power = Arc::clone(&power);
            std::thread::spawn(move || power.stop("b", true))
        };
        while !power.session.is_ending("b") {
            std::thread::yield_now();
        }
        power.guest_is_there(&b);
        // The guest knows nothing of `b` before it is told to start it.
        let mut starts = false;
        loop {
            let frame = other.recv(Some(Duration::from_secs(20)));
            match decode(&frame.expect("the guest is not told to end what it was told to start")) {
                Ok(Body::StartDistribution(_)) => starts = true,
                Ok(Body::StopDistribution(stop)) if starts => break assert!(stop.force),
                _ => {}
            }
        }
        power.ended("b", "");
        assert!(!off(&power, &b));
        ends("the end of b", stopping);
        // It can be had again.
        power.start("b").unwrap();
        assert_eq!(started(&mut there(&power, &kernels).1).id, "b");
        std::fs::remove_dir_all(state).unwrap();
    }

    #[test]
    fn x_fr39_a_kernel_that_is_cut_comes_again_with_its_distribution_alone() {
        let (power, kernels, state) = power("again");
        let (a, _guest) = there(&power, &kernels);
        power.session.up("a");
        let end = KernelEnd {
            why: "cut".into(),
            failed: true,
            again: true,
        };
        assert!(!power.kernel_is_gone(&a, &end));
        let (again, mut guest) = there(&power, &kernels);
        assert_eq!(started(&mut guest).id, "a");
        assert_ne!(again.number, a.number);
        std::fs::remove_dir_all(state).unwrap();
    }

    #[test]
    fn x_fr39_a_kernel_that_does_not_start_says_why_and_leaves_the_others() {
        let (power, kernels, state) = power("fails");
        let (a, _guest) = there(&power, &kernels);
        power.session.up("a");
        power.start("b").unwrap();
        let (b, _other) = kernels.recv().unwrap();
        let end = KernelEnd {
            why: "no program".into(),
            failed: true,
            again: false,
        };
        power.kernel_is_gone(&b, &end);
        let why = power.session.wait_until_up("b").unwrap_err();
        assert_eq!(why, "b: no program");
        assert!(power.session.is_on("a") && !power.session.is_over());
        // The host's word goes to those that are there, and to the next one as it comes.
        power.host_is_idle(true);
        power.host_has_proxy(true);
        power.start("b").unwrap();
        let (_b, mut other) = there(&power, &kernels);
        assert_eq!(told(&mut other), Body::HostIdle(HostIdle { idle: true }));
        let proxy = Body::HostProxy(HostProxy { is_there: true });
        assert_eq!(told(&mut other), proxy);
        assert_eq!(started(&mut other).id, "b");
        off(&power, &a);
        std::fs::remove_dir_all(state).unwrap();
    }

    /// A service whose distribution `a` has a second system on its kernel.
    fn of_two_systems(name: &str) -> (Arc<Power>, Receiver<Process>, PathBuf) {
        let (power, kernels, state) = power(name);
        power
            .session
            .set_all(&["a".into(), "a+z".into(), "b".into()]);
        (power, kernels, state)
    }

    #[test]
    fn l_fr15_a_system_is_let_go_of_while_the_other_of_its_kernel_goes_on() {
        let (power, kernels, state) = of_two_systems("releases");
        let (_a, mut guest) = there(&power, &kernels);
        started(&mut guest);
        power.session.up("a");
        power.start("a+z").unwrap();
        started(&mut guest);
        power.session.up("a+z");
        let releasing = |power: &Arc<Power>, guest: &mut MemoryConnection, failure: &str| {
            let releasing = {
                let power = Arc::clone(power);
                std::thread::spawn(move || power.release("a+z"))
            };
            assert!(matches!(told(guest), Body::StopDistribution(_)));
            power.ended("a+z", "");
            let Body::RemoveDisks(asked) = told(guest) else {
                panic!("the guest was told something else");
            };
            // Nobody starts it meanwhile.
            assert!(power.start("a+z").is_err());
            let removed = DisksRemoved {
                id: asked.id,
                failure: failure.into(),
            };
            power.disks_removed(&power.kernels.of("a").unwrap(), removed);
            ends("that its files are let go of", releasing)
        };
        let why = releasing(&power, &mut guest, "a program has it").unwrap_err();
        assert!(why.contains("a program has it"), "{why}");
        // It was let go of by nobody, so it can start.
        power.start("a+z").unwrap();
        started(&mut guest);
        power.session.up("a+z");
        assert_eq!(releasing(&power, &mut guest, ""), Ok(true));
        assert!(power.start("a+z").is_err());
        assert!(power.session.is_on("a"));
        power.session.let_start("a+z");
        power.start("a+z").unwrap();
        assert_eq!(started(&mut guest).id, "a+z");
        std::fs::remove_dir_all(state).unwrap();
    }

    #[test]
    fn l_fr15_a_distribution_is_let_go_of_with_its_kernel_while_the_other_goes_on() {
        let (power, kernels, state) = power("releases-one");
        let (a, mut guest) = there(&power, &kernels);
        started(&mut guest);
        power.session.up("a");
        power.start("b").unwrap();
        let (b, mut other) = there(&power, &kernels);
        started(&mut other);
        power.session.up("b");
        let release = |id: &'static str, guest: &Guest, first: &mut MemoryConnection| {
            let releasing = {
                let power = Arc::clone(&power);
                std::thread::spawn(move || power.release(id))
            };
            assert!(matches!(told(first), Body::StopDistribution(_)));
            power.ended(id, "");
            assert!(matches!(told(first), Body::PowerOff(_)));
            off(&power, guest);
            ends("that its files are let go of", releasing)
        };
        assert_eq!(release("b", &b, &mut other), Ok(true));
        assert!(power.start("b").is_err());
        power.session.let_start("b");
        assert!(power.session.is_on("a"));
        // With the last one the service goes, and nothing is open then.
        assert_eq!(release("a", &a, &mut guest), Ok(false));
        std::fs::remove_dir_all(state).unwrap();
    }

    #[test]
    fn l_fr14_the_only_distribution_is_exported_by_the_guest_that_ran_it() {
        let (power, kernels, state) = power("exports");
        let (_a, mut guest) = there(&power, &kernels);
        started(&mut guest);
        power.session.up("a");
        let (mut command, service) = connection_pair();
        let exporting = {
            let power = Arc::clone(&power);
            std::thread::spawn(move || {
                let owed = Arc::new(Answers::default()).take().unwrap();
                power.export("a", Box::new(service), owed, |to, how| {
                    to.send(how.err().unwrap_or_default().as_bytes()).unwrap();
                })
            })
        };
        assert!(matches!(told(&mut guest), Body::StopDistribution(_)));
        power.ended("a", "");
        let start = started(&mut guest);
        assert!(start.export && start.id == "a");
        ends("that the tarball is what comes next", exporting);
        assert!(command.recv(None).unwrap().is_empty());
        // It ended before it wrote anything, and the guest goes with it.
        power.ended("a", "");
        let last = command.recv(None).unwrap();
        assert_eq!(last[0], dsl_base_protocol::files::EXPORT_FAILED);
        assert!(matches!(told(&mut guest), Body::PowerOff(_)));
        std::fs::remove_dir_all(state).unwrap();
    }

    #[test]
    fn l_fr13_a_distribution_that_is_installed_while_others_run_starts() {
        let (power, kernels, state) = power("installed");
        let (_a, _guest) = there(&power, &kernels);
        std::fs::write(crate::layout::installed(&state), "a\nb\nc\n").unwrap();
        power.start("c").unwrap();
        assert_eq!(started(&mut there(&power, &kernels).1).id, "c");
        std::fs::remove_dir_all(state).unwrap();
    }

    #[test]
    fn l_fr11_a_shell_is_the_default_users_unless_another_is_named() {
        let (power, kernels, state) = power("users");
        let (_a, mut guest) = there(&power, &kernels);
        started(&mut guest);
        power.session.up("a");
        let mut asked = |user: &str| {
            let shell = OpenShell {
                distribution: "a".into(),
                user: user.into(),
                ..OpenShell::default()
            };
            let opening = {
                let power = Arc::clone(&power);
                std::thread::spawn(move || drop(power.shell(shell)))
            };
            let Body::OpenShell(told) = told(&mut guest) else {
                panic!("the guest was asked for something else");
            };
            power.shells.opened(told.shell, Err("no".into()));
            ends("the answer for the shell", opening);
            (told.user, told.user_or_root)
        };
        assert_eq!(asked(""), ("root".into(), true));
        own_settings::choose(&state, "a", Setting::DefaultUser, Some("ana")).unwrap();
        // At once, while it runs, and for that one alone.
        assert_eq!(asked(""), ("ana".into(), true));
        assert_eq!(asked("root"), ("root".into(), false));
        assert_eq!(own_settings::default_user(&state, "b"), "root");
        std::fs::remove_dir_all(state).unwrap();
    }

    #[test]
    fn l_nfr1_a_shell_counts_from_when_it_is_asked_for_until_it_ends() {
        let (looking, asked) = counting();
        let (power, kernels, state) = looked_at("looks", looking);
        let (_a, mut guest) = there(&power, &kernels);
        started(&mut guest);
        power.session.up("a");
        // The shell's number, and whoever waits for it.
        let mut ask = || {
            let power = Arc::clone(&power);
            let shell = OpenShell {
                distribution: "a".into(),
                ..OpenShell::default()
            };
            let opening = std::thread::spawn(move || power.shell(shell));
            let Body::OpenShell(told) = told(&mut guest) else {
                panic!("the guest was asked for something else");
            };
            (told.shell, opening)
        };
        let (number, opening) = ask();
        power
            .shells
            .opened(number, Ok(Box::new(connection_pair().0)));
        let first = ends("the answer for the shell", opening).unwrap();
        assert_eq!(asked.load(Ordering::SeqCst), 0, "a shell is open");

        // The first ends while another opens.
        let (number, opening) = ask();
        drop(first);
        assert_eq!(asked.load(Ordering::SeqCst), 0, "a shell opens");
        // One that did not open is over as well.
        power.shells.opened(number, Err("no room".into()));
        assert!(ends("the answer for the shell", opening).is_err());
        assert_eq!(asked.load(Ordering::SeqCst), 1);
        std::fs::remove_dir_all(state).unwrap();
    }

    #[test]
    fn l_fr19_what_a_distribution_says_of_itself_is_kept_for_that_one_alone() {
        let (power, _kernels, state) = power("says");
        let read = |id: &str| {
            power.settings_read(SettingsRead {
                id: id.into(),
                first: Some(Settings {
                    default_user: Some("ana".into()),
                    ..Settings::default()
                }),
            });
        };
        read("a");
        // One that nobody started, or that is no distribution, says nothing.
        read("b");
        read("../x");
        assert_eq!(own_settings::default_user(&state, "a"), "ana");
        assert_eq!(own_settings::default_user(&state, "b"), "root");
        assert_eq!(std::fs::read_dir(&state).unwrap().count(), 1);
        std::fs::remove_dir_all(state).unwrap();
    }

    #[test]
    fn l_fr13_the_memory_is_what_the_guest_counts_when_it_is_asked() {
        let (power, kernels, state) = power("memory");
        assert_eq!(power.memory(), Vec::new());
        let (a, mut guest) = there(&power, &kernels);
        started(&mut guest);
        let asking = |power: &Arc<Power>| {
            let power = Arc::clone(power);
            std::thread::spawn(move || power.memory())
        };
        let answer = asking(&power);
        let Body::AskMemory(ask) = told(&mut guest) else {
            panic!("the guest was asked for something else");
        };
        let distributions = vec![DistributionMemory {
            id: "a".into(),
            private_kb: 7,
            ..DistributionMemory::default()
        }];
        let used = MemoryUse {
            request: ask.request,
            distributions: distributions.clone(),
        };
        power.memory_use(&a, used);
        assert_eq!(answer.join().unwrap(), distributions);
        let answer = asking(&power);
        told(&mut guest);
        off(&power, &a);
        assert_eq!(answer.join().unwrap(), Vec::new());
        std::fs::remove_dir_all(state).unwrap();
    }
}
