//! Which distributions run: one starts and ends while the others go on.
//!
//! The kernel process has the folders of every installed distribution ([`crate::held`]), and the
//! guest's first program starts one when this service says so ([`Power::start`]). Whoever needs a
//! distribution has it started: a shell, an app of the start menu, and a program of the host that opens
//! its files. Once none runs, the guest powers off, and with it the kernel process and this service.
//!
//! One can be moved, removed or exported while the others go on: it is ended, starts for nobody
//! meanwhile, and nothing of the guest or its kernel has its files open ([`Power::release`]).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Sender};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, PoisonError};

use dsl_base_protocol::types::{
    AskMemory, DisksRemoved, DistributionMemory, MemoryUse, OpenShell, PowerOff, RemoveDisks,
    SettingsRead, StartDistribution, StopDistribution,
};
use dsl_base_protocol::Body;
use dsx_api::answers::Owed;
use dsx_transport::Connection;

use crate::exports::Exports;
use crate::held::Held;
use crate::integration::is_sandbox;
use crate::looking::{Looking, Looks};
use crate::programs::Programs;
use crate::session::{KeptOff, NoStart, Session};
use crate::shells::Shells;
use crate::{install, own_settings};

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

#[derive(Default)]
struct Now {
    /// The guest's first program takes messages.
    there: bool,
    /// The distributions to start once it does, and those to write a tarball of.
    wanted: Vec<(String, bool)>,
    /// The number of the last question about memory, and who waits for each answer.
    last: u64,
    asked: BTreeMap<u64, Sender<Vec<DistributionMemory>>>,
    /// Who waits for the disks of each distribution to be closed.
    leaving: BTreeMap<String, Sender<String>>,
}

pub struct Power {
    state: PathBuf,
    session: Arc<Session>,
    shells: Arc<Shells>,
    looking: Arc<Looking>,
    joined: OnceLock<Joined>,
    held: OnceLock<Held>,
    exports: Arc<Exports>,
    programs: Arc<Programs>,
    now: Mutex<Now>,
    /// The guest came or went.
    changed: Condvar,
}

impl Power {
    /// `first` start as soon as the guest is there.
    pub fn new(
        state: &Path,
        session: Arc<Session>,
        shells: Arc<Shells>,
        looking: Arc<Looking>,
        first: &[String],
    ) -> Power {
        Power {
            state: state.to_owned(),
            session,
            shells,
            looking,
            joined: OnceLock::new(),
            held: OnceLock::new(),
            exports: Arc::default(),
            programs: Arc::new(Programs::new(state)),
            now: Mutex::new(Now {
                wanted: first.iter().map(|id| (id.clone(), false)).collect(),
                ..Now::default()
            }),
            changed: Condvar::new(),
        }
    }

    /// Joins the integration with every start from here on. Once, before the guest starts.
    pub fn join(&self, joined: Joined) {
        let _ = self.joined.set(joined);
    }

    /// Gives the kernel the folders of each distribution that starts from here on. Once, before the
    /// guest starts.
    pub fn hold(&self, held: Held) {
        let _ = self.held.set(held);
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

    fn now(&self) -> MutexGuard<'_, Now> {
        self.now.lock().unwrap_or_else(PoisonError::into_inner)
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

    /// Has the guest start the distribution `id`, or write its tarball, once it is there.
    fn begin(&self, id: &str, export: bool) {
        {
            let mut now = self.now();
            if !now.there {
                return now.wanted.push((id.to_owned(), export));
            }
        }
        self.tell_start(id, export);
    }

    fn tell_start(&self, id: &str, export: bool) {
        if let Some(Err(why)) = self.held.get().map(|held| held.give(id)) {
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
            sandbox: is_sandbox(),
            shares: shares.unwrap_or_default(),
            export,
            windows_programs,
        };
        self.shells.tell_guest(Body::StartDistribution(start));
    }

    /// Has the distribution `id` run, and waits until it is up.
    pub fn start_and_wait(&self, id: &str) -> Result<(), NoStart> {
        self.start(id)?;
        Ok(self.session.wait_until_up(id)?)
    }

    /// Ends the distribution `id`, and waits until it is off. The others go on.
    pub fn stop(&self, id: &str, force: bool) {
        if self.session.begin_end(id, force) {
            let id = id.to_owned();
            (self.shells).tell_guest(Body::StopDistribution(StopDistribution { id, force }));
        }
        self.session.wait_until_off(id);
    }

    /// Ends the distribution `id`, and has the guest and its kernel let go of all of its files. It
    /// starts for nobody before [`Session::let_start`], unless this failed. False when the guest goes
    /// instead, as it does with its last distribution.
    pub fn release(&self, id: &str) -> Result<bool, String> {
        if let Err(why) = self.session.keep_off(id, KeptOff::Released) {
            // Whoever had it released when the guest went leaves it kept off.
            return match self.session.is_over() {
                true => Ok(false),
                false => Err(why),
            };
        }
        self.stop(id, false);
        let done = self.close_disks(id).and_then(|closed| {
            if let Some(held) = self.held.get().filter(|_| closed) {
                held.take_back(id)
                    .map_err(|why| format!("{id} is still in use: {why}"))?;
            }
            Ok(closed)
        });
        if done.is_err() {
            self.session.let_start(id);
        }
        done
    }

    /// Has the guest close the disks of `id`, which is off. False when it is gone.
    fn close_disks(&self, id: &str) -> Result<bool, String> {
        let answer = {
            let comes = |now: &mut Now| !now.there && !self.session.is_over();
            let mut now = (self.changed.wait_while(self.now(), comes))
                .unwrap_or_else(PoisonError::into_inner);
            if !now.there || self.session.is_over() {
                return Ok(false);
            }
            let (answers, answer) = channel();
            now.leaving.insert(id.to_owned(), answers);
            let id = id.to_owned();
            self.shells
                .tell_guest(Body::RemoveDisks(RemoveDisks { id }));
            answer
        };
        match answer.recv() {
            Ok(failure) if failure.is_empty() => Ok(true),
            Ok(failure) => Err(format!("{id} is still in use: {failure}")),
            Err(_) => Ok(false),
        }
    }

    /// Ends the distribution `id`, and has the guest write its tarball to `to`, which hears when it
    /// ends too. `ready` is called with `to` first, once the tarball is what comes next, or with why
    /// none does. When the guest stops before that, `to` is closed once it is gone.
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

    /// Has the guest go when no distribution runs in it, nor is to.
    pub fn end_if_unused(&self) {
        self.ended("", "");
    }

    /// Whether the guest is asked to close the disks of `id`.
    #[cfg(test)]
    pub fn is_let_go_of(&self, id: &str) -> bool {
        self.now().leaving.contains_key(id)
    }

    /// Opens the shell that is asked for, in a distribution that starts for it when it is off. No
    /// user is the distribution's default user. Whoever asked keeps what counts it as open until it
    /// ends.
    pub fn shell(&self, mut asked: OpenShell) -> Result<(Box<dyn Connection>, Looks), NoStart> {
        // From before it opens: one that ends meanwhile was not the last.
        let looks = self.looking.shell();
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

    /// How much memory the programs of each distribution that runs use, as the guest counts it
    /// now.
    pub fn memory(&self) -> Result<Vec<DistributionMemory>, String> {
        let gone = "DSL is shutting down";
        let answer = {
            let mut now = self.now();
            if !now.there {
                // Nothing of the guest's runs yet.
                return Ok(Vec::new());
            }
            now.last += 1;
            let request = now.last;
            let (answers, answer) = channel();
            now.asked.insert(request, answers);
            (self.shells).tell_guest(Body::AskMemory(AskMemory { request }));
            answer
        };
        answer.recv().map_err(|_| gone.to_owned())
    }

    /// The guest's first program takes messages.
    pub fn guest_is_there(&self) {
        let wanted = {
            let mut now = self.now();
            now.there = true;
            std::mem::take(&mut now.wanted)
        };
        self.changed.notify_all();
        for (id, export) in wanted {
            self.tell_start(&id, export);
        }
    }

    /// It is gone, and answers nothing more.
    pub fn guest_is_gone(&self) {
        let mut now = self.now();
        now.there = false;
        now.asked.clear();
        now.leaving.clear();
        drop(now);
        self.changed.notify_all();
        self.exports.over();
    }

    /// The guest closed the disks of a distribution, or says why not.
    pub fn disks_removed(&self, removed: DisksRemoved) {
        if let Some(waits) = self.now().leaving.remove(&removed.id) {
            let _ = waits.send(removed.failure);
        }
    }

    /// The guest counted the memory.
    pub fn memory_use(&self, used: MemoryUse) {
        if let Some(waits) = self.now().asked.remove(&used.request) {
            let _ = waits.send(used.distributions);
        }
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

    /// A distribution ended. With the last one the guest powers off, and nobody has to press its
    /// power button.
    pub fn ended(&self, id: &str, failure: &str) {
        let exported = self.exports.ended(id, failure);
        let is_last = self.session.ended(id, failure);
        // Whoever exported it may ask for its start next, which it can have only now.
        if let Some(exported) = exported {
            exported.say();
        }
        if is_last {
            self.shells.tell_guest(Body::PowerOff(PowerOff {}));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::looking::tests::counting;
    use crate::own_settings::Setting;
    use dsl_base_protocol::decode;
    use dsl_base_protocol::types::Settings;
    use dsx_api::answers::Answers;
    use dsx_transport::memory::{connection_pair, MemoryConnection};
    use std::sync::atomic::Ordering;

    /// A service with the distributions `a` and `b`, of which `a` starts first, and its guest.
    fn power(name: &str) -> (Arc<Power>, MemoryConnection, PathBuf) {
        looked_at(name, Arc::new(Looking::new(|| ())))
    }

    fn looked_at(name: &str, looking: Arc<Looking>) -> (Arc<Power>, MemoryConnection, PathBuf) {
        let state = std::env::temp_dir().join(format!("dsl-power-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&state);
        std::fs::create_dir_all(&state).unwrap();
        let first = ["a".to_owned()];
        let session = Arc::new(Session::new(&["a".into(), "b".into()], &first));
        let shells = Arc::new(Shells::new(Arc::clone(&session)));
        let (service, guest) = connection_pair();
        shells.guest_is_there(service.try_clone_sender());
        let power = Arc::new(Power::new(&state, session, shells, looking, &first));
        (power, guest, state)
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
        let (power, mut guest, state) = power("starts");
        own_settings::choose(&state, "b", Setting::HostName, Some("work")).unwrap();
        power.guest_is_there();
        assert_eq!(started(&mut guest).id, "a");
        power.session.up("a");
        // Asked for again it is there already.
        power.start_and_wait("a").unwrap();
        power.start("b").unwrap();
        let start = started(&mut guest);
        assert_eq!(start.id, "b");
        // With what the user chose for that one.
        assert_eq!(start.chosen.unwrap().host_name.as_deref(), Some("work"));
        assert!(power.start("c").is_err());
        std::fs::remove_dir_all(state).unwrap();
    }

    #[test]
    fn l_fr18_each_start_has_a_key_of_its_own_for_programs_of_windows() {
        let (power, mut guest, state) = power("programs");
        power.guest_is_there();
        power.start("b").unwrap();
        let [a, b] = [started(&mut guest), started(&mut guest)].map(|start| start.windows_programs);
        assert_eq!((a.is_some(), b.is_some()), (cfg!(windows), cfg!(windows)));
        if let (Some(a), Some(b)) = (a, b) {
            assert_ne!(a.key, b.key);
        }
        std::fs::remove_dir_all(state).unwrap();
    }

    #[test]
    fn l_fr13_the_guest_powers_off_with_its_last_distribution_alone() {
        let (power, mut guest, state) = power("ends");
        power.guest_is_there();
        started(&mut guest);
        power.session.up("a");
        power.start("b").unwrap();
        started(&mut guest);
        power.session.up("b");
        let stopping = {
            let power = Arc::clone(&power);
            std::thread::spawn(move || power.stop("b", false))
        };
        let Body::StopDistribution(stop) = told(&mut guest) else {
            panic!("the guest was told something else");
        };
        assert_eq!((stop.id.as_str(), stop.force), ("b", false));
        power.ended("b", "");
        stopping.join().unwrap();
        assert!(power.session.is_on("a"));
        // One that is off is not asked to end, so the next word is of `a`.
        power.stop("b", true);
        power.ended("a", "");
        assert!(matches!(told(&mut guest), Body::PowerOff(_)));
        assert!(power.start("a").is_err());
        std::fs::remove_dir_all(state).unwrap();
    }

    #[test]
    fn l_fr15_a_distribution_is_let_go_of_while_the_other_goes_on() {
        let (power, mut guest, state) = power("releases");
        power.guest_is_there();
        started(&mut guest);
        power.session.up("a");
        power.start("b").unwrap();
        started(&mut guest);
        power.session.up("b");
        let releasing = |power: &Arc<Power>, guest: &mut MemoryConnection, failure: &str| {
            let releasing = {
                let power = Arc::clone(power);
                std::thread::spawn(move || power.release("b"))
            };
            if power.session.is_on("b") {
                assert!(matches!(told(guest), Body::StopDistribution(_)));
                power.ended("b", "");
            }
            let Body::RemoveDisks(asked) = told(guest) else {
                panic!("the guest was told something else");
            };
            // Nobody starts it meanwhile.
            assert!(power.start("b").is_err());
            power.disks_removed(DisksRemoved {
                id: asked.id,
                failure: failure.into(),
            });
            releasing.join().unwrap()
        };
        let why = releasing(&power, &mut guest, "a program has it").unwrap_err();
        assert!(why.contains("a program has it"), "{why}");
        // It was let go of by nobody, so it can start.
        power.start("b").unwrap();
        started(&mut guest);
        power.session.up("b");
        assert_eq!(releasing(&power, &mut guest, ""), Ok(true));
        assert!(power.start("b").is_err());
        assert!(power.session.is_on("a"));
        power.session.let_start("b");
        power.start("b").unwrap();
        started(&mut guest);
        power.ended("b", "");
        // With the last one the guest goes, and has nothing open then.
        let releasing = {
            let power = Arc::clone(&power);
            std::thread::spawn(move || power.release("a"))
        };
        assert!(matches!(told(&mut guest), Body::StopDistribution(_)));
        power.ended("a", "");
        assert_eq!(releasing.join().unwrap(), Ok(false));
        std::fs::remove_dir_all(state).unwrap();
    }

    #[test]
    fn l_fr14_the_only_distribution_is_exported_by_the_guest_that_ran_it() {
        let (power, mut guest, state) = power("exports");
        power.guest_is_there();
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
        exporting.join().unwrap();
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
        let (power, mut guest, state) = power("installed");
        power.guest_is_there();
        started(&mut guest);
        std::fs::write(crate::layout::installed(&state), "a\nb\nc\n").unwrap();
        power.start("c").unwrap();
        assert_eq!(started(&mut guest).id, "c");
        std::fs::remove_dir_all(state).unwrap();
    }

    #[test]
    fn l_fr11_a_shell_is_the_default_users_unless_another_is_named() {
        let (power, mut guest, state) = power("users");
        power.guest_is_there();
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
            opening.join().unwrap();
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
        let (power, mut guest, state) = looked_at("looks", looking);
        power.guest_is_there();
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
        let first = opening.join().unwrap().unwrap();
        assert_eq!(asked.load(Ordering::SeqCst), 0, "a shell is open");

        // The first ends while another opens.
        let (number, opening) = ask();
        drop(first);
        assert_eq!(asked.load(Ordering::SeqCst), 0, "a shell opens");
        // One that did not open is over as well.
        power.shells.opened(number, Err("no room".into()));
        assert!(opening.join().unwrap().is_err());
        assert_eq!(asked.load(Ordering::SeqCst), 1);
        std::fs::remove_dir_all(state).unwrap();
    }

    #[test]
    fn l_fr19_what_a_distribution_says_of_itself_is_kept_for_that_one_alone() {
        let (power, _guest, state) = power("says");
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
        let (power, mut guest, state) = power("memory");
        assert_eq!(power.memory(), Ok(Vec::new()));
        power.guest_is_there();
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
        power.memory_use(MemoryUse {
            request: ask.request,
            distributions: distributions.clone(),
        });
        assert_eq!(answer.join().unwrap(), Ok(distributions));
        let answer = asking(&power);
        told(&mut guest);
        power.guest_is_gone();
        assert!(answer.join().unwrap().is_err());
        std::fs::remove_dir_all(state).unwrap();
    }
}
