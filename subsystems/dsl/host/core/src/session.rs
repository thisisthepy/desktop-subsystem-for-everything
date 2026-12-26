//! What the service knows of the user's guest, and tells whoever asks.

use std::collections::BTreeMap;
use std::sync::{Condvar, Mutex, MutexGuard, PoisonError};

use dsl_integration_protocol::{Distribution, DistributionState, Distributions};
use dsx_api::status::state_to_wire;
use dsx_process::orders::code;
use dsx_process::session::SessionState;
use dsx_protocol::host_api::types::{self, envelope::Body, Envelope};
use dsx_transport::{FrameSender, TransportError};

/// The guest as it is now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Status {
    pub state: SessionState,
    /// Why it stopped, in words for the user. Empty while it runs.
    pub reason: String,
    /// What is wrong while it runs, such as a distribution that did not start.
    pub problem: String,
}

/// What the core's client was told of the service.
impl<S> From<dsx_api::status::Status<S>> for Status {
    fn from(told: dsx_api::status::Status<S>) -> Status {
        Status {
            state: told.state,
            reason: told.last_reason.unwrap_or_default(),
            problem: told.problem.unwrap_or_default(),
        }
    }
}

impl Status {
    pub fn to_wire(&self) -> types::Status {
        types::Status {
            state: state_to_wire(self.state) as i32,
            last_reason: self.reason.clone(),
            problem: self.problem.clone(),
            ..Default::default()
        }
    }

    /// Whether the guest stops, or did.
    pub fn is_over(&self) -> bool {
        matches!(self.state, SessionState::Stopping | SessionState::Stopped)
    }

    pub(crate) fn change(&self) -> Vec<u8> {
        dsx_protocol::host_api::encode(&Envelope {
            body: Some(Body::StatusChange(types::StatusChange {
                state: state_to_wire(self.state) as i32,
                last_reason: self.reason.clone(),
                problem: self.problem.clone(),
                ..Default::default()
            })),
        })
    }
}

struct Now {
    status: Status,
    /// Every distribution of the guest.
    all: Vec<String>,
    /// The distributions that are asked for and not up yet, those of them whose file systems are
    /// there, and the ones that are up.
    awaited: Vec<String>,
    there: Vec<String>,
    up: Vec<String>,
    /// The ones that were asked to end, up or not.
    ending: Vec<String>,
    /// The ones that nobody starts for now.
    kept_off: BTreeMap<String, KeptOff>,
    /// Why each one that ended by itself did.
    failures: BTreeMap<String, String>,
    watches: Vec<Box<dyn FrameSender>>,
    /// Who hears how each distribution is, by [`Session::watch_distributions`]'s numbers.
    distribution_watches: BTreeMap<u64, Box<dyn FrameSender>>,
    last_watch: u64,
}

/// Why a distribution is off, and stays so for as long as that takes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeptOff {
    /// It is moved or removed: nothing of DSL has its files.
    Released,
    /// Its tarball is about to be written, for which the guest stays also when no other
    /// distribution runs.
    ToExport,
    /// It is written.
    Exporting,
}

/// Why a distribution that was asked for does not start.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NoStart {
    /// The guest stops, and this service ends with it: the next service can start it. The words are for
    /// whoever cannot ask that one.
    Ends(String),
    Refused(String),
}

impl From<String> for NoStart {
    fn from(why: String) -> NoStart {
        NoStart::Refused(why)
    }
}

impl From<NoStart> for String {
    fn from(why: NoStart) -> String {
        let (NoStart::Ends(why) | NoStart::Refused(why)) = why;
        why
    }
}

impl KeptOff {
    fn why(self, id: &str) -> String {
        let what = match self {
            KeptOff::Released => "moved or removed",
            KeptOff::ToExport | KeptOff::Exporting => "exported",
        };
        format!("{id} is being {what}; it can start after that")
    }
}

/// The guest of this service, from its start until it stopped. The service lives as long.
pub struct Session(Mutex<Now>, Condvar);

impl Session {
    /// A guest that starts, with these distributions, of which `first` start with it.
    pub fn new(distributions: &[String], first: &[String]) -> Session {
        let now = Now {
            status: Status {
                state: SessionState::Starting,
                reason: String::new(),
                problem: String::new(),
            },
            all: distributions.to_vec(),
            awaited: first.to_vec(),
            there: Vec::new(),
            up: Vec::new(),
            ending: Vec::new(),
            kept_off: BTreeMap::new(),
            failures: BTreeMap::new(),
            watches: Vec::new(),
            distribution_watches: BTreeMap::new(),
            last_watch: 0,
        };
        Session(Mutex::new(now), Condvar::new())
    }

    fn now(&self) -> MutexGuard<'_, Now> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Changes the status, and tells each watch when that changed anything. A watch whose program
    /// left is forgotten.
    fn change(&self, change: impl FnOnce(&mut Now)) {
        let mut now = self.now();
        let before = (now.status.clone(), now.distributions());
        change(&mut now);
        if now.status != before.0 {
            let frame = now.status.change();
            now.watches.retain_mut(|watch| watch.send(&frame).is_ok());
        }
        let distributions = now.distributions();
        if distributions != before.1 {
            let frame = told(distributions);
            (now.distribution_watches).retain(|_, watch| watch.send(&frame).is_ok());
        }
        drop(now);
        self.1.notify_all();
    }

    pub fn status(&self) -> Status {
        self.now().status.clone()
    }

    /// Tells `watch` the status now and at every change.
    pub fn watch(&self, mut watch: Box<dyn FrameSender>) -> Result<(), TransportError> {
        let mut now = self.now();
        watch.send(&now.status.change())?;
        now.watches.push(watch);
        Ok(())
    }

    /// Tells `watch` how each distribution is, now and at every change, until
    /// [`Session::unwatch_distributions`] is given the number this returns.
    pub fn watch_distributions(
        &self,
        mut watch: Box<dyn FrameSender>,
    ) -> Result<u64, TransportError> {
        let mut now = self.now();
        watch.send(&told(now.distributions()))?;
        now.last_watch += 1;
        let number = now.last_watch;
        now.distribution_watches.insert(number, watch);
        Ok(number)
    }

    pub fn unwatch_distributions(&self, number: u64) {
        self.now().distribution_watches.remove(&number);
    }

    /// The distribution `id` is up; with the last one, so is the guest.
    pub fn up(&self, id: &str) {
        self.change(|now| {
            now.arrived(id);
            now.up.push(id.to_owned());
        });
    }

    /// These are the distributions of the guest from now on.
    pub fn set_all(&self, distributions: &[String]) {
        self.change(|now| {
            now.all = distributions.to_vec();
            now.failures.retain(|id, _| distributions.contains(id));
            now.status.problem = now.problem();
        });
    }

    pub fn has(&self, id: &str) -> bool {
        self.now().all.iter().any(|one| one == id)
    }

    /// Whether the guest stops, or did.
    pub fn is_over(&self) -> bool {
        self.now().is_over()
    }

    /// The distribution `id` starts for nobody until [`Session::let_start`]. An error says that it is
    /// kept off already. It may still run.
    pub fn keep_off(&self, id: &str, why: KeptOff) -> Result<(), String> {
        let mut now = self.now();
        if let Some(kept) = now.kept_off.get(id) {
            return Err(kept.why(id));
        }
        now.kept_off.insert(id.to_owned(), why);
        Ok(())
    }

    pub fn let_start(&self, id: &str) {
        self.now().kept_off.remove(id);
    }

    /// The tarball of the distribution `id`, which was kept off for that and ended, is written now.
    /// Until it is, the distribution counts as one that starts. False when the guest stops.
    pub fn begin_export(&self, id: &str) -> bool {
        let mut begins = false;
        self.change(|now| {
            begins = !now.is_over();
            if begins {
                now.kept_off.insert(id.to_owned(), KeptOff::Exporting);
                now.awaited.push(id.to_owned());
            }
        });
        begins
    }

    /// Whether the distribution `id` is up, or was asked for.
    pub fn is_on(&self, id: &str) -> bool {
        self.now().is_on(id)
    }

    /// The distributions that are up, or were asked for.
    pub fn on(&self) -> Vec<String> {
        let now = self.now();
        let on = now.all.iter().filter(|id| now.is_on(id));
        on.cloned().collect()
    }

    /// The distribution `id` is asked for. False when it is on already; an error says why it
    /// cannot start. One that is ending is waited for first.
    pub fn begin(&self, id: &str) -> Result<bool, NoStart> {
        let ends = |now: &mut Now| !now.is_over() && now.ending.iter().any(|one| one == id);
        drop(self.1.wait_while(self.now(), ends));
        let mut done = Ok(true);
        self.change(|now| {
            // It may have been asked to end again since the wait.
            if now.is_over() {
                done = Err(NoStart::Ends(now.why_off(id)));
            } else if now.ending.iter().any(|one| one == id) {
                done = Err(now.why_off(id).into());
            } else if !now.all.iter().any(|one| one == id) {
                done = Err(format!("{id} is not installed").into());
            } else if let Some(kept) = now.kept_off.get(id) {
                done = Err(kept.why(id).into());
            } else if now.is_on(id) {
                done = Ok(false);
            } else {
                now.failures.remove(id);
                now.status.problem = now.problem();
                now.awaited.push(id.to_owned());
            }
        });
        done
    }

    /// The distribution `id` is to end. False when it is off or ending already. One that starts is
    /// waited for first, unless it is to end by force: its systemd hears nobody before it is up.
    pub fn begin_end(&self, id: &str, force: bool) -> bool {
        let starts = |now: &mut Now| !force && now.starts(id);
        drop(self.1.wait_while(self.now(), starts));
        let mut begins = false;
        self.change(|now| {
            let ends = now.ending.iter().any(|one| one == id);
            begins = !now.is_over() && now.is_on(id) && (force || !ends);
            if begins && !ends {
                now.ending.push(id.to_owned());
            }
        });
        begins
    }

    /// Sleeps until the distribution `id` is off.
    pub fn wait_until_off(&self, id: &str) {
        let on = |now: &mut Now| now.status.state != SessionState::Stopped && now.is_on(id);
        drop(self.1.wait_while(self.now(), on));
    }

    /// The file systems of the distribution `id` are there, and it starts.
    pub fn there(&self, id: &str) {
        self.change(|now| now.there.push(id.to_owned()));
    }

    /// Sleeps while the file systems of the distribution `id` are put together; an error says why
    /// they are not there.
    pub fn wait_until_there(&self, id: &str) -> Result<(), String> {
        let starts = |now: &mut Now| now.starts(id) && !now.there.iter().any(|one| one == id);
        let now = (self.1.wait_while(self.now(), starts)).unwrap_or_else(PoisonError::into_inner);
        if now.is_on(id) && !now.is_over() {
            Ok(())
        } else {
            Err(now.why_off(id))
        }
    }

    /// The distribution `id` ended, with `failure` when it was not asked to. True when none is
    /// left: from then on none can start, and the guest is to power off.
    pub fn ended(&self, id: &str, failure: &str) -> bool {
        let mut last = false;
        self.change(|now| {
            if !failure.is_empty() {
                now.status.problem = format!("{id}: {failure}");
                now.failures.insert(id.to_owned(), failure.to_owned());
            }
            now.arrived(id);
            for gone in [&mut now.up, &mut now.there, &mut now.ending] {
                gone.retain(|one| one != id);
            }
            if now.kept_off.get(id) == Some(&KeptOff::Exporting) {
                now.kept_off.remove(id);
            }
            let is_needed = now.kept_off.values().any(|why| *why == KeptOff::ToExport);
            if now.awaited.is_empty() && now.up.is_empty() && !is_needed {
                last = !now.is_over();
                now.stop();
            }
        });
        last
    }

    /// Sleeps while the distribution `id` starts; an error says why it is not up.
    pub fn wait_until_up(&self, id: &str) -> Result<(), String> {
        let starts = |now: &mut Now| now.starts(id);
        let now = (self.1.wait_while(self.now(), starts)).unwrap_or_else(PoisonError::into_inner);
        if now.up.iter().any(|up| up == id) {
            Ok(())
        } else {
            Err(now.why_off(id))
        }
    }

    /// The guest was asked to shut down.
    pub fn stopping(&self) {
        self.change(Now::stop);
    }

    /// Sleeps until the guest is gone.
    pub fn wait_until_stopped(&self) {
        let runs = |now: &mut Now| now.status.state != SessionState::Stopped;
        drop(self.1.wait_while(self.now(), runs));
    }

    /// The guest is gone.
    pub fn stopped(&self, reason: &str) {
        self.change(|now| {
            now.status = Status {
                state: SessionState::Stopped,
                reason: reason.to_owned(),
                problem: String::new(),
            };
        });
    }
}

/// The frame that says how each distribution is.
fn told(distributions: Vec<Distribution>) -> Vec<u8> {
    dsl_integration_protocol::encode(dsl_integration_protocol::Body::Distributions(
        Distributions { distributions },
    ))
}

impl Now {
    /// Whether the guest stops, or did.
    fn is_over(&self) -> bool {
        self.status.is_over()
    }

    fn is_on(&self, id: &str) -> bool {
        self.awaited.iter().chain(&self.up).any(|one| one == id)
    }

    /// Whether `id` is asked for and may still come up.
    fn starts(&self, id: &str) -> bool {
        !self.is_over() && self.awaited.iter().any(|one| one == id)
    }

    /// Why `id` is not up.
    fn why_off(&self, id: &str) -> String {
        match self.failures.get(id) {
            Some(why) => format!("{id}: {why}"),
            None if !self.status.reason.is_empty() => self.status.reason.clone(),
            None => format!("{id} is shut down"),
        }
    }

    /// What is wrong, of the distributions that ended by themselves and were not started again.
    fn problem(&self) -> String {
        let first = self.failures.iter().next();
        first
            .map(|(id, why)| format!("{id}: {why}"))
            .unwrap_or_default()
    }

    /// How each distribution is.
    fn distributions(&self) -> Vec<Distribution> {
        let state = |id: &String| {
            let (up, awaited) = (self.up.contains(id), self.awaited.contains(id));
            match self.status.state {
                SessionState::Stopped => DistributionState::Stopped,
                SessionState::Stopping if up || awaited => DistributionState::Stopping,
                _ if self.ending.contains(id) => DistributionState::Stopping,
                _ if up => DistributionState::Running,
                _ if awaited => DistributionState::Starting,
                _ => DistributionState::Stopped,
            }
        };
        let one = |id: &String| Distribution {
            id: id.clone(),
            state: state(id) as i32,
            problem: self.failures.get(id).cloned().unwrap_or_default(),
        };
        self.all.iter().map(one).collect()
    }

    fn stop(&mut self) {
        if self.status.state != SessionState::Stopped {
            self.status.state = SessionState::Stopping;
        }
    }

    /// `id` is waited for no more.
    fn arrived(&mut self, id: &str) {
        self.awaited.retain(|awaited| awaited != id);
        if self.awaited.is_empty() && self.status.state == SessionState::Starting {
            self.status.state = SessionState::Active;
        }
    }
}

/// Why the guest ended, in words for the user: `status` is the kernel process's code
/// ([`dsx_process::orders::code`]), `how` what the host says of its end
/// ([`crate::running::how_ended`]), `asked` whether it was asked to stop, and `said` the last it
/// said of an error. A kernel that ended by itself stays down until somebody asks for DSL again.
pub fn why_ended(status: Option<i32>, how: &str, asked: bool, said: &str) -> String {
    let because = if said.is_empty() {
        String::new()
    } else {
        format!(": {said}")
    };
    match status.and_then(|status| u8::try_from(status).ok()) {
        Some(code::HALTED | code::RESTARTED) if asked => "DSL was stopped".to_owned(),
        Some(code::HALTED) => "every distribution shut down".to_owned(),
        Some(code::RESTARTED) => {
            "DSL shut down for a restart from inside; it starts again when it is asked for"
                .to_owned()
        }
        Some(code::NOT_RUN) => format!("DSL could not start{because}"),
        Some(code::UNUSABLE) => {
            format!("DSL could not start, as its kernel's file is not whole; install DSL again{because}")
        }
        Some(code::HOST_REFUSED) => format!(
            "DSL stopped, as the computer had no memory left for it; it starts again when it is \
             asked for{because}"
        ),
        Some(code::CUT) => "DSL stopped, as a program outside it ended one of its programs in the \
                            middle of the kernel's work; it starts again"
            .to_owned(),
        _ if said.is_empty() => {
            format!("DSL crashed ({how}); it starts again when it is asked for")
        }
        _ => format!("DSL crashed ({how}; {said}); it starts again when it is asked for"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn l_fr1_the_guest_is_up_once_every_distribution_is() {
        let session = Session::new(&["a".into(), "b".into()], &["a".into(), "b".into()]);
        session.up("a");
        assert_eq!(session.status().state, SessionState::Starting);
        // One that cannot start keeps the others from nothing, and is told of.
        session.ended("b", "no disk");
        let status = session.status();
        assert_eq!(status.state, SessionState::Active);
        assert_eq!(status.problem, "b: no disk");
        session.stopping();
        session.up("b");
        assert_eq!(session.status().state, SessionState::Stopping);
        session.stopped("DSL was stopped");
        session.stopping();
        assert_eq!(session.status().state, SessionState::Stopped);
        assert_eq!(session.status().reason, "DSL was stopped");
    }

    #[test]
    fn l_fr6_a_shell_waits_for_its_distribution_and_hears_why_it_is_not_up() {
        let session = std::sync::Arc::new(Session::new(
            &["a".into(), "b".into()],
            &["a".into(), "b".into()],
        ));
        let waiting = {
            let session = std::sync::Arc::clone(&session);
            std::thread::spawn(move || session.wait_until_up("a"))
        };
        session.up("a");
        assert_eq!(waiting.join().unwrap(), Ok(()));
        session.ended("b", "no disk");
        assert_eq!(session.wait_until_up("b"), Err("b: no disk".to_owned()));
        // With its last distribution the guest stops, so DSL is started anew when it is needed.
        session.ended("a", "");
        assert_eq!(session.status().state, SessionState::Stopping);
        assert!(session.wait_until_up("a").is_err());
    }

    fn refused(session: &Session, id: &str) -> String {
        match session.begin(id) {
            Err(NoStart::Refused(why)) => why,
            other => panic!("{other:?}"),
        }
    }

    /// What the user is told of a kernel that ended with `code` by itself.
    fn told(code: u8, said: &str) -> String {
        why_ended(
            Some(code.into()),
            &format!("exit status: {code}"),
            false,
            said,
        )
    }

    #[test]
    fn l_fr13_one_distribution_ends_and_starts_while_the_other_goes_on() {
        let session = std::sync::Arc::new(Session::new(
            &["a".into(), "b".into(), "c".into()],
            &["a".into()],
        ));
        session.up("a");
        assert_eq!(session.status().state, SessionState::Active);
        assert_eq!(session.begin("a"), Ok(false));
        assert_eq!(session.begin("b"), Ok(true));
        assert_eq!(session.begin("b"), Ok(false));
        assert!(refused(&session, "later").contains("not installed"));
        // One that is installed meanwhile starts as any other.
        session.set_all(&["a".into(), "b".into(), "c".into(), "later".into()]);
        assert_eq!(session.begin("later"), Ok(true));
        assert!(!session.ended("later", ""));
        // One that is off, or ends already, is not asked again.
        assert!(!session.begin_end("c", false));
        let ending = {
            let session = std::sync::Arc::clone(&session);
            // It waits for `b` to be up, which can be told only then.
            std::thread::spawn(move || session.begin_end("b", false))
        };
        session.there("b");
        assert_eq!(session.wait_until_there("b"), Ok(()));
        session.up("b");
        assert!(ending.join().unwrap());
        assert!(!session.begin_end("b", false));
        assert!(session.begin_end("b", true), "force needs no answer");
        assert_eq!(session.on(), ["a", "b"]);
        assert!(!session.ended("b", ""));
        session.wait_until_off("b");
        assert_eq!(session.on(), ["a"]);
        assert_eq!(session.wait_until_up("a"), Ok(()));
        assert_eq!(session.status().state, SessionState::Active);
        // It starts again, and what was wrong with the last start is over.
        assert_eq!(session.begin("b"), Ok(true));
        assert!(!session.ended("b", "no disk"));
        assert_eq!(session.wait_until_there("b"), Err("b: no disk".to_owned()));
        assert_eq!(session.status().problem, "b: no disk");
        assert_eq!(session.begin("b"), Ok(true));
        assert_eq!(session.status().problem, "");
        session.up("b");
        // With the last one the guest goes, and nothing starts in one that does.
        assert!(!session.ended("a", ""));
        assert!(session.ended("b", ""));
        assert!(matches!(session.begin("a"), Err(NoStart::Ends(_))));
        assert!(!session.ended("a", ""), "it is told to power off once");
    }

    #[test]
    fn l_fr14_l_fr15_a_distribution_whose_files_are_needed_starts_for_nobody() {
        let session = Session::new(&["a".into(), "b".into()], &["a".into()]);
        session.up("a");
        session.keep_off("b", KeptOff::Released).unwrap();
        assert!(refused(&session, "b").contains("moved or removed"));
        let twice = session.keep_off("b", KeptOff::ToExport).unwrap_err();
        assert!(twice.contains("moved or removed"));
        session.let_start("b");
        assert_eq!(session.begin("b"), Ok(true));
        assert!(!session.ended("b", ""));

        // The only one that runs is exported: the guest does it, and goes after that.
        session.keep_off("a", KeptOff::ToExport).unwrap();
        assert!(!session.ended("a", ""));
        assert!(session.begin_export("a"));
        assert!(refused(&session, "a").contains("exported"));
        assert!(session.ended("a", ""));
        assert!(!session.begin_export("b"));
    }

    #[test]
    fn l_fr1_a_crash_is_told_with_its_reason_and_a_stop_is_no_crash() {
        assert_eq!(
            why_ended(Some(0), "exit status: 0", true, ""),
            "DSL was stopped"
        );
        assert_eq!(told(code::HALTED, ""), "every distribution shut down");
        let fault = "a fault at 0x10";
        assert!(told(code::FAULTED, fault).contains("crashed (exit status: 3; a fault at 0x10)"));
        assert!(why_ended(None, "signal: 9 (SIGKILL)", true, "")
            .contains("crashed (signal: 9 (SIGKILL))"));
        // What Windows says of a program that touched memory it does not have.
        let ended = Some(0xC000_0005_u32 as i32);
        assert!(why_ended(ended, "exit code: 0xc0000005", false, "")
            .contains("crashed (exit code: 0xc0000005)"));
    }

    #[test]
    fn x_nfr7_a_panic_is_a_crash_and_not_a_start_that_failed() {
        let panic = "Kernel panic - not syncing: Attempted to kill init!";
        assert_eq!(
            told(code::PANICKED, panic),
            format!("DSL crashed (exit status: 2; {panic}); it starts again when it is asked for")
        );
    }

    #[test]
    fn x_nfr7_a_computer_that_cannot_run_the_kernel_is_told_as_no_crash() {
        let refused = "the kernel could not be run in the container: denied";
        assert_eq!(
            told(code::NOT_RUN, refused),
            format!("DSL could not start: {refused}")
        );
        assert_eq!(told(code::NOT_RUN, ""), "DSL could not start");
        let broken = told(code::UNUSABLE, "vmlinux: no kernel");
        assert!(broken.starts_with("DSL could not start") && broken.contains("install DSL again"));
        assert!(broken.ends_with(": vmlinux: no kernel"));
    }

    #[test]
    fn x_nfr7_a_restart_from_inside_is_no_crash() {
        assert_eq!(
            told(code::RESTARTED, "reboot: Restarting system"),
            "DSL shut down for a restart from inside; it starts again when it is asked for"
        );
        // The user's stop came first.
        let status = Some(code::RESTARTED.into());
        assert_eq!(why_ended(status, "", true, ""), "DSL was stopped");
    }

    #[test]
    fn x_fr35_a_program_ended_in_the_middle_of_the_kernels_work_is_told_as_no_crash() {
        let why = told(code::CUT, "the guest has to start again");
        assert!(why.contains("a program outside it ended one of its programs"));
        assert!(why.ends_with("it starts again"));
        assert!(!why.contains("crashed"));
    }

    #[test]
    fn x_nfr7_memory_the_computer_refused_is_told_as_that() {
        let why = told(code::HOST_REFUSED, "1455");
        assert!(why.contains("no memory left") && why.ends_with(": 1455"));
        assert!(!why.contains("crashed"));
    }

    #[test]
    fn x_fr20_each_distribution_is_told_as_it_is() {
        use dsx_transport::Connection;
        let session = Session::new(&["a".into(), "b".into()], &["a".into(), "b".into()]);
        let (mut ours, theirs) = dsx_transport::memory::connection_pair();
        let sender = theirs.try_clone_sender().unwrap();
        let number = session.watch_distributions(sender).unwrap();
        let mut heard = || {
            let frame = ours.recv(None).unwrap();
            let Ok(Some(dsl_integration_protocol::Body::Distributions(told))) =
                dsl_integration_protocol::decode(&frame)
            else {
                panic!("something else was told");
            };
            let of = |one: Distribution| (one.id.clone(), one.state(), one.problem);
            told.distributions.into_iter().map(of).collect::<Vec<_>>()
        };
        use DistributionState::{Running, Starting, Stopped, Stopping};
        let two = |a, b, why: &str| [("a".into(), a, String::new()), ("b".into(), b, why.into())];
        assert_eq!(heard(), two(Starting, Starting, ""));
        session.up("a");
        assert_eq!(heard(), two(Running, Starting, ""));
        session.ended("b", "no disk");
        assert_eq!(heard(), two(Running, Stopped, "no disk"));
        session.stopping();
        assert_eq!(heard(), two(Stopping, Stopped, "no disk"));
        // Whoever left is told nothing more, and nothing is kept for it.
        session.unwatch_distributions(number);
        assert!(session.now().distribution_watches.is_empty());
    }

    #[test]
    fn l_fr1_a_status_crosses_to_the_client_as_it_is() {
        let session = Session::new(&["a".into()], &["a".into()]);
        session.stopped("why");
        let told = |change: types::StatusChange| {
            let now = dsx_api::status::StatusNow::<()>::from_wire(change);
            now.ok().map(|now| Status::from(now.status()))
        };
        let Ok(Envelope {
            body: Some(Body::StatusChange(change)),
        }) = dsx_protocol::host_api::decode(&session.status().change())
        else {
            panic!("something else was told");
        };
        assert_eq!(told(change), Some(session.status()));
        // One that names no state.
        assert_eq!(told(types::StatusChange::default()), None);
    }
}
