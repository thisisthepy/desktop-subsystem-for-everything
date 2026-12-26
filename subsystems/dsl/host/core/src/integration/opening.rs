//! The service's end of the two connections of `integration.proto`: the guest, which says which
//! apps there are and opens what it is asked to, and the entries of the host's start menu, which
//! ask for an app. An entry waits until the guest has started and its app was opened; it is told
//! the reason when it was not. The `dsl` command asks where they do, for a folder of the host's to
//! be shared or not, for one distribution to start or end, for its files to be let go of or written to a
//! tarball and for a shell, and hears there how each distribution is.

use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use std::sync::mpsc;
use std::sync::{Arc, Condvar, Mutex, PoisonError};

use dsl_integration_protocol::{
    answer, decode, encode, send, Body, ChangeShares, DistributionMemory, MemoryUse, OpenApp,
    OpenShell, Opened, ServeFiles, ShareFolder, TellApps, UseDefaultUser,
};
use dsx_api::answers::{Answers, Owed};
use dsx_transport::{Connection, FrameSender};

use super::menu::Menu;
use super::shares::Sharing;
use super::{lock, say, BUILD};
use crate::power::Power;
use crate::session::{NoStart, Session};
use crate::shells;

#[derive(Default)]
struct Guest {
    /// The connection to the guest, while there is one, and its number.
    sender: Option<(u64, Box<dyn FrameSender>)>,
    connections: u64,
    requests: u64,
    waiting: HashMap<u64, mpsc::Sender<String>>,
    /// The guest is gone for good.
    over: bool,
}

pub struct Opening {
    menu: Mutex<Menu>,
    shares: Arc<Sharing>,
    session: Arc<Session>,
    power: Arc<Power>,
    answers: Arc<Answers>,
    guest: Mutex<Guest>,
    came: Condvar,
    /// What lets go of a distribution's file server, which serves as one user.
    file_servers: Mutex<BTreeMap<String, LetGo>>,
}

pub type LetGo = Box<dyn Fn() + Send + Sync>;

impl Opening {
    pub fn new(
        menu: Menu,
        shares: Arc<Sharing>,
        session: Arc<Session>,
        power: Arc<Power>,
        answers: Arc<Answers>,
    ) -> Opening {
        Opening {
            menu: Mutex::new(menu),
            shares,
            session,
            power,
            answers,
            guest: Mutex::default(),
            came: Condvar::new(),
            file_servers: Mutex::default(),
        }
    }

    /// `let_go` is called when the distribution gets another user while it runs: what is opened of
    /// its files from then on is that user's.
    pub fn on_new_user(&self, distribution: &str, let_go: LetGo) {
        lock(&self.file_servers).insert(distribution.to_owned(), let_go);
    }

    /// The guest's first program, until it goes away.
    pub fn serve_guest(&self, mut connection: Box<dyn Connection>) {
        if let Err(why) = answer(&mut *connection, BUILD) {
            return say(&format!("the guest is turned away: {why}"));
        }
        let Some(sender) = connection.try_clone_sender() else {
            return say("the guest's connection is of one way");
        };
        let number = {
            let mut guest = lock(&self.guest);
            guest.connections += 1;
            let number = guest.connections;
            guest.sender = Some((number, sender));
            number
        };
        self.came.notify_all();
        while let Ok(frame) = connection.recv(None) {
            match decode(&frame) {
                Ok(Some(Body::Apps(apps))) => lock(&self.menu).take(apps),
                Ok(Some(Body::Opened(opened))) => {
                    let asked = lock(&self.guest).waiting.remove(&opened.request);
                    if let Some(asked) = asked {
                        let _ = asked.send(opened.error);
                    }
                }
                Ok(_) => {}
                Err(why) => {
                    say(&format!("the guest is not understood: {why}"));
                    break;
                }
            }
        }
        let mut guest = lock(&self.guest);
        if guest.sender.as_ref().is_some_and(|(own, _)| *own == number) {
            guest.sender = None;
            // Whoever waits hears that no answer comes.
            guest.waiting.clear();
        }
    }

    /// An entry of the start menu, or the `dsl` command. What it asks for is answered before the service
    /// ends. Its connection closes without an answer only when nothing was done for it because the service
    /// ends, or when the distribution it needs off is off with all of the guest: it asks the next service
    /// then, or goes on without one.
    pub fn serve_entry(&self, mut connection: Box<dyn Connection>) {
        if let Err(why) = answer(&mut *connection, BUILD) {
            return say(&format!("an entry is turned away: {why}"));
        }
        let Ok(frame) = connection.recv(None) else {
            return;
        };
        let Some(owed) = self.answers.take() else {
            return;
        };
        let (request, done) = match decode(&frame) {
            Ok(Some(Body::OpenApp(asked))) => (asked.request, self.open(asked)),
            Ok(Some(Body::ShareFolder(asked))) => {
                (asked.request, self.share(asked).map_err(NoStart::from))
            }
            Ok(Some(Body::StartDistribution(asked))) => {
                let done = self.power.start_and_wait(&asked.distribution);
                (asked.request, done)
            }
            Ok(Some(Body::UseDefaultUser(asked))) => {
                let done = self.use_default_user(asked.distribution);
                (asked.request, done.map_err(NoStart::from))
            }
            Ok(Some(Body::StopDistribution(asked))) => {
                self.power.stop(&asked.distribution, asked.force);
                (asked.request, Ok(()))
            }
            Ok(Some(Body::ReleaseDistribution(asked))) => {
                return self.release(connection, owed, asked.request, &asked.distribution);
            }
            Ok(Some(Body::ReadInstalled(asked))) => {
                let done = self.power.read_installed();
                (asked.request, done.map_err(NoStart::from))
            }
            Ok(Some(Body::ExportDistribution(asked))) => {
                let request = asked.request;
                self.power
                    .export(&asked.distribution, connection, owed, |to, how| {
                        let error = how.err().unwrap_or_default();
                        let _ = send(to, Body::Opened(Opened { request, error }));
                    });
                return;
            }
            Ok(Some(Body::OpenShell(asked))) => return self.shell(connection, owed, asked),
            Ok(Some(Body::AskMemory(asked))) => match self.memory(asked.request) {
                Ok(used) => {
                    let _ = send(&mut *connection, Body::MemoryUse(used));
                    return;
                }
                Err(why) => (asked.request, Err(why.into())),
            },
            Ok(Some(Body::WatchDistributions(_))) => {
                return self.tell_distributions(connection, owed);
            }
            Ok(_) => return,
            Err(why) => return say(&format!("an entry is not understood: {why}")),
        };
        let error = match done {
            Ok(()) => String::new(),
            // The next service starts it, once this one is gone.
            Err(NoStart::Ends(_)) => return self.session.wait_until_stopped(),
            Err(NoStart::Refused(why)) => why,
        };
        let _ = send(&mut *connection, Body::Opened(Opened { request, error }));
    }

    /// Ends a distribution and lets go of its files, until the program at the other end says that it is
    /// done with them, or leaves. When the guest goes with that distribution, that program hears it by the
    /// end of the connection, once nothing runs.
    fn release(&self, mut connection: Box<dyn Connection>, owed: Owed, request: u64, id: &str) {
        let error = match self.power.release(id) {
            Ok(true) => String::new(),
            Ok(false) => return self.session.wait_until_stopped(),
            Err(why) => why,
        };
        let is_released = error.is_empty();
        let told = send(&mut *connection, Body::Opened(Opened { request, error }));
        drop(owed);
        if !is_released {
            return;
        }
        let asked = told.ok().and_then(|()| connection.recv(None).ok());
        let owed = self.answers.take();
        // It may have left in the middle, after the list was another.
        let done = self.power.read_installed();
        self.session.let_start(id);
        if owed.is_none() {
            // The next service reads the list as it starts.
            return;
        }
        if let Some(Ok(Some(Body::ReadInstalled(asked)))) = asked.map(|frame| decode(&frame)) {
            let opened = Opened {
                request: asked.request,
                error: done.err().unwrap_or_default(),
            };
            let _ = send(&mut *connection, Body::Opened(opened));
        } else if let Err(why) = done {
            say(&why);
        }
    }

    /// `names` are the installed distributions, with the name that each one's entries have in the start
    /// menu where there are several.
    pub fn set_installed(&self, names: BTreeMap<String, Option<String>>) {
        let renamed = lock(&self.menu).set_installed(names);
        for distribution in renamed {
            if !self.session.is_on(&distribution) {
                // All of its apps are told as it starts.
                continue;
            }
            // So they are when the guest comes.
            if let Some((_, sender)) = &mut lock(&self.guest).sender {
                let _ = sender.send(&encode(Body::TellApps(TellApps { distribution })));
            }
        }
    }

    /// Opens a shell, which has the connection for itself from then on.
    fn shell(&self, mut connection: Box<dyn Connection>, owed: Owed, asked: OpenShell) {
        let request = asked.request;
        let opened = self.power.shell(dsl_base_protocol::types::OpenShell {
            distribution: asked.distribution,
            user: asked.user,
            command: asked.command,
            rows: asked.rows,
            cols: asked.cols,
            pty: asked.pty,
            folder: asked.folder,
            folder_or_home: asked.folder_or_home,
            ..Default::default()
        });
        let (shell, error) = match opened {
            Ok(shell) => (Some(shell), String::new()),
            Err(NoStart::Ends(_)) => return self.session.wait_until_stopped(),
            Err(NoStart::Refused(why)) => (None, why),
        };
        let told = send(&mut *connection, Body::Opened(Opened { request, error }));
        drop(owed);
        if let (Some((shell, _looks)), Ok(())) = (shell, told) {
            // Either side may leave at any time.
            let _ = shells::pass(connection, shell);
        }
    }

    fn memory(&self, request: u64) -> Result<MemoryUse, String> {
        let used = self.power.memory()?.into_iter();
        let distributions = used.map(|one| DistributionMemory {
            id: one.id,
            private_kb: one.private_kb,
            shared_kb: one.shared_kb,
            anonymous_kb: one.anonymous_kb,
            file_kb: one.file_kb,
        });
        Ok(MemoryUse {
            request,
            distributions: distributions.collect(),
        })
    }

    /// Tells the program at the other end how each distribution is until it leaves.
    fn tell_distributions(&self, mut connection: Box<dyn Connection>, owed: Owed) {
        let Some(sender) = connection.try_clone_sender() else {
            return say("whoever watches the distributions cannot be told");
        };
        let watched = self.session.watch_distributions(sender);
        drop(owed);
        if let Ok(number) = watched {
            // It says nothing more: this ends when it leaves.
            while connection.recv(None).is_ok() {}
            self.session.unwatch_distributions(number);
        }
    }

    fn open(&self, mut asked: OpenApp) -> Result<(), NoStart> {
        if !self.shares.has(&asked.distribution) {
            return Err(format!("{} is not installed", asked.distribution).into());
        }
        for file in &mut asked.files {
            if is_url(file) {
                continue;
            }
            let told = self.shares.told(&asked.distribution, Path::new(file));
            *file = told.ok_or_else(|| {
                format!(
                    "{} does not see {file}; `dsl share` shares its folder",
                    asked.distribution
                )
            })?;
        }
        self.start(&asked.distribution)?;
        asked.user = self.power.default_user(&asked.distribution);
        Ok(self.ask_and_wait(|request| {
            asked.request = request;
            Body::OpenApp(asked)
        })?)
    }

    /// Has a distribution run, for the guest to be asked for something of it. It may still be
    /// starting then: the guest does what it is asked as soon as it can.
    fn start(&self, distribution: &str) -> Result<(), NoStart> {
        self.power.start(distribution)?;
        Ok(self.session.wait_until_there(distribution)?)
    }

    /// Something on the host opens a file of a distribution, whose file server is to connect.
    pub fn serve_files(&self, distribution: String) -> Result<(), String> {
        self.start(&distribution)?;
        let user = self.power.default_user(&distribution);
        let asked = ServeFiles { distribution, user };
        self.ask(|_| (Body::ServeFiles(asked), None))
    }

    /// Turns something of the host's on or off for a distribution, which has it so when this
    /// returns.
    fn share(&self, asked: ShareFolder) -> Result<(), String> {
        let id = &asked.distribution;
        (self.shares).switch(id, &asked.what, asked.on, |removed, added| {
            self.change_shares(id, removed, added)
        })
    }

    /// A distribution that starts said what its own file has: it may turn the drives off.
    pub fn settings_read(&self, id: &str) {
        let done =
            (self.shares).read_again(id, |removed, added| self.change_shares(id, removed, added));
        if let Err(why) = done {
            say(&format!("{id} does not see what it is set to: {why}"));
        }
    }

    /// Has the guest show a distribution what changed. One that is off sees it as it starts.
    fn change_shares(
        &self,
        distribution: &str,
        removed: Vec<String>,
        added: Vec<String>,
    ) -> Result<(), String> {
        self.tell_running(distribution, |request| {
            Body::ChangeShares(ChangeShares {
                request,
                distribution: distribution.to_owned(),
                removed,
                added,
            })
        })
    }

    /// The first default user of a distribution was set up. One that is off has it as it starts.
    fn use_default_user(&self, distribution: String) -> Result<(), String> {
        let user = self.power.default_user(&distribution);
        if let Some(let_go) = lock(&self.file_servers).get(&distribution) {
            let_go();
        }
        self.tell_running(&distribution.clone(), |request| {
            Body::UseDefaultUser(UseDefaultUser {
                request,
                distribution,
                user,
            })
        })
    }

    /// Asks the guest for something in a distribution, and waits until it is done, unless that one
    /// is off: it starts with things as they are then.
    fn tell_running(
        &self,
        distribution: &str,
        body: impl FnOnce(u64) -> Body,
    ) -> Result<(), String> {
        if self.session.wait_until_there(distribution).is_err() {
            return Ok(());
        }
        let done = self.ask_and_wait(body);
        // It may have been shut down meanwhile, with all it saw.
        done.or_else(|why| match self.session.is_on(distribution) {
            true => Err(why),
            false => Ok(()),
        })
    }

    /// Asks the guest for something, and waits until it is done.
    fn ask_and_wait(&self, body: impl FnOnce(u64) -> Body) -> Result<(), String> {
        let (tells, told) = mpsc::channel();
        self.ask(|request| (body(request), Some(tells)))?;
        match told.recv() {
            Ok(error) if error.is_empty() => Ok(()),
            Ok(error) => Err(error),
            Err(_) => Err("the guest stopped before it was done".into()),
        }
    }

    /// Sends the guest a message, once it is there to take it.
    fn ask(
        &self,
        body: impl FnOnce(u64) -> (Body, Option<mpsc::Sender<String>>),
    ) -> Result<(), String> {
        let mut guest = lock(&self.guest);
        while guest.sender.is_none() && !guest.over {
            guest = (self.came.wait(guest)).unwrap_or_else(PoisonError::into_inner);
        }
        guest.requests += 1;
        let request = guest.requests;
        let (body, waits) = body(request);
        let over = guest.over;
        let sent = match &mut guest.sender {
            Some((_, sender)) if !over => sender.send(&encode(body)),
            _ => return Err("DSL stops".into()),
        };
        sent.map_err(|why| format!("the guest cannot be asked: {why}"))?;
        if let Some(waits) = waits {
            guest.waiting.insert(request, waits);
        }
        Ok(())
    }

    /// The guest is gone: nobody waits for it any more.
    pub fn over(&self) {
        let mut guest = lock(&self.guest);
        guest.over = true;
        guest.sender = None;
        guest.waiting.clear();
        self.came.notify_all();
    }
}

/// Whether `text` is a URL of a scheme an app is opened with, and no path: a scheme has two
/// letters or more, and a drive one.
pub(super) fn is_url(text: &str) -> bool {
    text.split_once(':').is_some_and(|(scheme, _)| {
        scheme.len() > 1
            && scheme.starts_with(|c: char| c.is_ascii_alphabetic())
            && scheme
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"+-.".contains(&byte))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::integration::shares::{Chosen, ALL_DRIVES};
    use crate::looking::Looking;
    use dsl_integration_protocol::greet;
    use dsx_transport::memory::connection_pair;

    /// A service of its own state, in which `ubuntu` sees nothing of the host's.
    fn opening(name: &str) -> (Arc<Opening>, std::path::PathBuf) {
        let state = std::env::temp_dir().join(format!("dsl-opening-{}-{name}", std::process::id()));
        let mut chosen = Chosen::default();
        for what in std::iter::once(ALL_DRIVES).chain(dsx_files::file_share::FOLDERS) {
            chosen.set(what, false).unwrap();
        }
        chosen.write(&state, "ubuntu").unwrap();
        let installed = ["ubuntu".to_owned()];
        let shares = Arc::new(Sharing::new(&state, &installed));
        let session = Arc::new(Session::new(&installed, &installed));
        session.there("ubuntu");
        let shells = Arc::new(shells::Shells::new(Arc::clone(&session)));
        let looking = Arc::new(Looking::new(|| ()));
        let power = Power::new(&state, Arc::clone(&session), shells, looking, &installed);
        let power = Arc::new(power);
        (
            Arc::new(Opening::new(
                Menu::nowhere(),
                shares,
                session,
                power,
                Arc::default(),
            )),
            state,
        )
    }

    /// Asks as an entry does, and gives the answer.
    fn entry(opening: &Arc<Opening>, asked: Body) -> std::thread::JoinHandle<String> {
        let (mut ours, theirs) = connection_pair();
        let opening = Arc::clone(opening);
        std::thread::spawn(move || {
            let serving = std::thread::spawn(move || opening.serve_entry(Box::new(theirs)));
            greet(&mut ours, "entry").unwrap();
            send(&mut ours, asked).unwrap();
            let answer = decode(&ours.recv(None).unwrap()).unwrap();
            serving.join().unwrap();
            match answer {
                Some(Body::Opened(opened)) if opened.request == 7 => opened.error,
                other => panic!("{other:?}"),
            }
        })
    }

    fn asked(files: &[&str]) -> Body {
        Body::OpenApp(OpenApp {
            request: 7,
            distribution: "ubuntu".into(),
            app: "org.x.desktop".into(),
            action: String::new(),
            files: files.iter().map(|file| (*file).to_owned()).collect(),
            user: String::new(),
        })
    }

    #[test]
    fn lfr5_an_entry_waits_for_the_guest_and_hears_how_it_went() {
        let (opening, state) = opening("waits");
        // Nobody runs yet: the entry waits for the guest to come.
        let waits = entry(&opening, asked(&["https://example.org/a b"]));
        let (mut guest, theirs) = connection_pair();
        let serving = {
            let opening = Arc::clone(&opening);
            std::thread::spawn(move || opening.serve_guest(Box::new(theirs)))
        };
        greet(&mut guest, "guest").unwrap();
        let Some(Body::OpenApp(open)) = decode(&guest.recv(None).unwrap()).unwrap() else {
            panic!("the guest was not asked");
        };
        assert_eq!(open.files, ["https://example.org/a b"]);
        assert_eq!(open.user, "root");
        let opened = Opened {
            request: open.request,
            error: "no".into(),
        };
        send(&mut guest, Body::Opened(opened)).unwrap();
        assert_eq!(waits.join().unwrap(), "no");

        // The guest goes away before it answers.
        let waits = entry(&opening, asked(&[]));
        guest.recv(None).unwrap();
        drop(guest);
        assert!(!waits.join().unwrap().is_empty());
        serving.join().unwrap();
        std::fs::remove_dir_all(state).unwrap();
    }

    #[test]
    fn l_fr11_apps_and_files_are_the_default_users_from_the_next_one_on() {
        let (opening, state) = opening("users");
        let (mut guest, theirs) = connection_pair();
        let serving = {
            let opening = Arc::clone(&opening);
            std::thread::spawn(move || opening.serve_guest(Box::new(theirs)))
        };
        greet(&mut guest, "guest").unwrap();
        for (chosen, wanted) in [(None, "root"), (Some("ana"), "ana")] {
            let setting = crate::own_settings::Setting::DefaultUser;
            crate::own_settings::choose(&state, "ubuntu", setting, chosen).unwrap();
            opening.serve_files("ubuntu".into()).unwrap();
            match decode(&guest.recv(None).unwrap()).unwrap() {
                Some(Body::ServeFiles(asked)) => assert_eq!(asked.user, wanted),
                other => panic!("{other:?}"),
            }
            // Whoever an entry names: it is the service that says who the user is.
            let Body::OpenApp(mut open) = asked(&[]) else {
                unreachable!()
            };
            open.user = "bo".into();
            let waits = entry(&opening, Body::OpenApp(open));
            let Some(Body::OpenApp(open)) = decode(&guest.recv(None).unwrap()).unwrap() else {
                panic!("the guest was not asked");
            };
            assert_eq!(open.user, wanted);
            let opened = Opened {
                request: open.request,
                error: String::new(),
            };
            send(&mut guest, Body::Opened(opened)).unwrap();
            assert_eq!(waits.join().unwrap(), "");
        }
        // The first user has the shared folders and the list of apps too, while it runs.
        let body = Body::UseDefaultUser(UseDefaultUser {
            request: 7,
            distribution: "ubuntu".into(),
            user: "bo".into(),
        });
        let (tells, let_go) = mpsc::channel();
        opening.on_new_user("ubuntu", Box::new(move || tells.send(()).unwrap()));
        let waits = entry(&opening, body);
        let Some(Body::UseDefaultUser(told)) = decode(&guest.recv(None).unwrap()).unwrap() else {
            panic!("the guest was not told");
        };
        assert_eq!(
            (told.distribution.as_str(), told.user.as_str()),
            ("ubuntu", "ana")
        );
        let_go
            .try_recv()
            .expect("the files are still the user's of before");
        let opened = Opened {
            request: told.request,
            error: String::new(),
        };
        send(&mut guest, Body::Opened(opened)).unwrap();
        assert_eq!(waits.join().unwrap(), "");
        drop(guest);
        serving.join().unwrap();
        std::fs::remove_dir_all(state).unwrap();
    }

    #[test]
    fn x_fr21_a_folder_is_shared_and_taken_back_while_dsl_runs() {
        let (opening, state) = opening("shares");
        let (mut guest, theirs) = connection_pair();
        let serving = {
            let opening = Arc::clone(&opening);
            std::thread::spawn(move || opening.serve_guest(Box::new(theirs)))
        };
        greet(&mut guest, "guest").unwrap();
        let mut switched = |on| {
            let waits = entry(
                &opening,
                Body::ShareFolder(ShareFolder {
                    request: 7,
                    distribution: "ubuntu".into(),
                    what: state.to_str().unwrap().to_owned(),
                    on,
                }),
            );
            let Some(Body::ChangeShares(change)) = decode(&guest.recv(None).unwrap()).unwrap()
            else {
                panic!("the guest was not asked");
            };
            let opened = Opened {
                request: change.request,
                error: String::new(),
            };
            send(&mut guest, Body::Opened(opened)).unwrap();
            assert_eq!(waits.join().unwrap(), "");
            (change.removed, change.added)
        };
        let (removed, added) = switched(true);
        assert_eq!((removed.len(), added.len()), (0, 1));
        assert_eq!(switched(false), (added, Vec::new()));
        drop(guest);
        serving.join().unwrap();
        std::fs::remove_dir_all(state).unwrap();
    }

    #[test]
    fn x_fr20_a_program_hears_how_the_distributions_are_until_it_leaves() {
        let (opening, state) = opening("watched");
        let (mut ours, theirs) = connection_pair();
        let serving = {
            let opening = Arc::clone(&opening);
            std::thread::spawn(move || opening.serve_entry(Box::new(theirs)))
        };
        greet(&mut ours, "dsl").unwrap();
        let watch = dsl_integration_protocol::WatchDistributions {};
        send(&mut ours, Body::WatchDistributions(watch)).unwrap();
        let mut running = || match decode(&ours.recv(None).unwrap()).unwrap() {
            Some(Body::Distributions(told)) => {
                let one = &told.distributions[0];
                assert_eq!(one.id, "ubuntu");
                one.state() == dsl_integration_protocol::DistributionState::Running
            }
            other => panic!("{other:?}"),
        };
        assert!(!running());
        opening.session.up("ubuntu");
        assert!(running());
        drop(ours);
        serving.join().unwrap();
        std::fs::remove_dir_all(state).unwrap();
    }

    #[test]
    fn l_fr13_a_folder_is_chosen_for_a_distribution_that_is_off_without_starting_it() {
        let (opening, state) = opening("off");
        opening.session.up("ubuntu");
        opening.session.ended("ubuntu", "");
        let share = Body::ShareFolder(ShareFolder {
            request: 7,
            distribution: "ubuntu".into(),
            what: state.to_str().unwrap().to_owned(),
            on: true,
        });
        // There is no guest that could answer.
        assert_eq!(entry(&opening, share).join().unwrap(), "");
        assert!(!opening.session.is_on("ubuntu"));
        assert_eq!(Chosen::read(&state, "ubuntu").folders.len(), 1);
        std::fs::remove_dir_all(state).unwrap();
    }

    #[test]
    fn l_fr13_one_distribution_is_ended_for_whoever_asks() {
        let (opening, state) = opening("ended");
        opening.session.up("ubuntu");
        let stop = Body::StopDistribution(dsl_integration_protocol::StopDistribution {
            request: 7,
            distribution: "ubuntu".into(),
            force: false,
        });
        let waits = entry(&opening, stop);
        opening.power.ended("ubuntu", "");
        assert_eq!(waits.join().unwrap(), "");
        std::fs::remove_dir_all(state).unwrap();
    }

    /// Asks as an entry does, and keeps the connection.
    fn asking(
        opening: &Arc<Opening>,
        asked: Body,
    ) -> (
        dsx_transport::memory::MemoryConnection,
        std::thread::JoinHandle<()>,
    ) {
        let (mut ours, theirs) = connection_pair();
        let opening = Arc::clone(opening);
        let serving = std::thread::spawn(move || opening.serve_entry(Box::new(theirs)));
        greet(&mut ours, "dsl").unwrap();
        send(&mut ours, asked).unwrap();
        (ours, serving)
    }

    fn start_of(distribution: &str) -> Body {
        Body::StartDistribution(dsl_integration_protocol::StartDistribution {
            request: 7,
            distribution: distribution.into(),
        })
    }

    /// The service once told these that the distribution is shut down or being moved, although the next
    /// service can do what they ask for.
    #[test]
    fn l_fr13_what_is_asked_for_as_the_guest_goes_is_left_to_the_next_service() {
        let (opening, state) = opening("goes");
        opening.session.up("ubuntu");
        // Its files are let go of, and it was the last one, so the guest goes.
        let release = || {
            Body::ReleaseDistribution(dsl_integration_protocol::ReleaseDistribution {
                request: 7,
                distribution: "ubuntu".into(),
            })
        };
        let (moves, moving) = asking(&opening, release());
        opening.power.ended("ubuntu", "");
        assert!(opening.session.is_over());
        let shell = Body::OpenShell(OpenShell {
            request: 7,
            distribution: "ubuntu".into(),
            ..OpenShell::default()
        });
        let late = [release(), start_of("ubuntu"), asked(&[]), shell];
        let mut late = Vec::from(late.map(|body| asking(&opening, body)));
        late.push((moves, moving));
        // They hear nothing before the guest is gone, or they would find it here still.
        for (ours, _) in &mut late {
            let said = ours.recv(Some(std::time::Duration::from_millis(20)));
            assert_eq!(said, Err(dsx_transport::TransportError::Timeout));
        }
        opening.session.stopped("every distribution shut down");
        for (mut ours, serving) in late {
            assert_eq!(ours.recv(None), Err(dsx_transport::TransportError::Closed));
            serving.join().unwrap();
        }
        std::fs::remove_dir_all(state).unwrap();
    }

    #[test]
    fn l_fr13_the_service_ends_after_the_answer_to_whoever_it_took_a_request_of() {
        let (opening, state) = opening("answers");
        let both = ["ubuntu".to_owned(), "other".to_owned()];
        opening.session.set_all(&both);
        let (mut ours, serving) = asking(&opening, start_of("other"));
        while !opening.session.is_on("other") {
            std::thread::yield_now();
        }
        // It was asked for as the guest ran, so the reason that it did not start is its answer.
        opening.session.stopped("the kernel crashed");
        opening.answers.end();
        let said = ours.recv(Some(std::time::Duration::ZERO)).unwrap();
        assert!(matches!(
            decode(&said).unwrap(),
            Some(Body::Opened(opened)) if opened.error == "the kernel crashed"
        ));
        serving.join().unwrap();

        // It greets whoever comes now, and does nothing for them.
        let (mut ours, serving) = asking(&opening, start_of("other"));
        assert_eq!(ours.recv(None), Err(dsx_transport::TransportError::Closed));
        serving.join().unwrap();
        std::fs::remove_dir_all(state).unwrap();
    }

    #[test]
    fn l_fr15_a_distribution_that_is_let_go_of_starts_again_once_that_is_done_or_given_up() {
        let (opening, state) = opening("released");
        std::fs::create_dir_all(&state).unwrap();
        std::fs::write(crate::layout::installed(&state), "ubuntu\nother\n").unwrap();
        opening.power.read_installed().unwrap();
        opening.session.up("ubuntu");
        opening.power.guest_is_there();
        for is_done in [true, false] {
            let (mut ours, theirs) = connection_pair();
            let serving = {
                let opening = Arc::clone(&opening);
                std::thread::spawn(move || opening.serve_entry(Box::new(theirs)))
            };
            greet(&mut ours, "dsl").unwrap();
            let release = dsl_integration_protocol::ReleaseDistribution {
                request: 7,
                distribution: "other".into(),
            };
            send(&mut ours, Body::ReleaseDistribution(release)).unwrap();
            // What the guest's first program says, as soon as it is asked.
            while !opening.power.is_let_go_of("other") {
                std::thread::yield_now();
            }
            opening
                .power
                .disks_removed(dsl_base_protocol::types::DisksRemoved {
                    id: "other".into(),
                    failure: String::new(),
                });
            assert!(matches!(
                decode(&ours.recv(None).unwrap()).unwrap(),
                Some(Body::Opened(opened)) if opened.error.is_empty()
            ));
            assert!(opening.session.begin("other").is_err());
            if is_done {
                let read = dsl_integration_protocol::ReadInstalled { request: 8 };
                send(&mut ours, Body::ReadInstalled(read)).unwrap();
                assert!(matches!(
                    decode(&ours.recv(None).unwrap()).unwrap(),
                    Some(Body::Opened(opened)) if opened.request == 8 && opened.error.is_empty()
                ));
            } else {
                drop(ours);
                serving.join().unwrap();
            }
            assert_eq!(opening.session.begin("other"), Ok(true));
            opening.session.ended("other", "");
        }
        std::fs::remove_dir_all(state).unwrap();
    }

    #[test]
    fn x_fr21_a_file_the_distribution_does_not_see_is_not_opened() {
        let (opening, state) = opening("unseen");
        let why = entry(&opening, asked(&["/secret/a.txt"])).join().unwrap();
        assert!(why.contains("does not see"), "{why}");
        std::fs::remove_dir_all(state).unwrap();
    }

    #[test]
    fn lfr5_a_path_with_a_drive_is_no_url() {
        assert!(is_url("mailto:a@b"));
        assert!(is_url("https://x"));
        for path in [r"C:\a", "/a:b", "a b:c"] {
            assert!(!is_url(path), "{path}");
        }
    }
}
