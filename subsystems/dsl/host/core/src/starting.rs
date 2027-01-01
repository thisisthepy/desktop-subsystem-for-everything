//! Reaching DSL's service, and starting it for a program that needs DSL.
//!
//! [`ensure`] is the one way DSL starts: `dsl start`, `dsl shell` and the entries of the host's
//! start menu use it. The service then lives as long as the guest runs, whoever started it.
//! Nothing here asks again after a time: the service says when it takes requests, or why it ended.

use std::path::Path;
use std::time::Duration;

use dsx_api::client::{Client, ClientError, UNTIL_CLOSED};
use dsx_api::status::StatusNews;
use dsx_process::link_listener::{connect, Carries};
use dsx_protocol::host_api::types::{
    envelope::Body, request, GuestPort, SetGuestPort, WatchGuestPorts,
};
use dsx_protocol::host_api::{decode, HandshakeError};
use dsx_transport::{Connection, Connector, Listener, TransportError};

use crate::channels::Caller;
use crate::session::Status;
use crate::{channels, layout, updating};
use dsx_files::lock::Lock;

#[cfg(target_os = "linux")]
#[path = "launch.linux.rs"]
mod launch;
#[cfg(target_os = "macos")]
#[path = "launch.macos.rs"]
mod launch;
#[cfg(windows)]
#[path = "launch.mingw.rs"]
mod launch;

/// How long the service that runs may take for an exchange that waits for nothing.
const HANDSHAKE: Duration = Duration::from_secs(5);

/// How long a new process may take until it says that it is there. How long the guest then takes
/// is not counted: the service answers, or ends.
const PROCESS_START: Duration = Duration::from_secs(30);

/// Whose service the core's client reaches.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Dsl;

/// A connection to the service, which runs: the core's client, with DSL's words.
pub struct Service(Client<Dsl>);

/// What ended an exchange with the service.
enum Over {
    /// The service ended.
    Ended,
    Failed(String),
}

impl From<ClientError<Dsl>> for Over {
    fn from(why: ClientError<Dsl>) -> Over {
        Over::Failed(match why {
            ClientError::Transport(TransportError::Closed)
            | ClientError::Connect(HandshakeError::Transport(TransportError::Closed)) => {
                return Over::Ended;
            }
            ClientError::Connect(HandshakeError::Rejected { detail, .. }) => {
                format!("the DSL that runs is of another version: {detail}")
            }
            ClientError::Transport(why) | ClientError::Connect(HandshakeError::Transport(why)) => {
                format!("DSL's service: {why}")
            }
            ClientError::Malformed(why) | ClientError::Connect(HandshakeError::Malformed(why)) => {
                format!("DSL's service answered something else: {why}")
            }
            ClientError::Service { detail, .. } => detail,
            ClientError::Unnamed(never, _) => match never {},
        })
    }
}

/// The place where the service of a state answers DSL's programs.
struct Place(String);

impl Connector for Place {
    fn connect(&mut self, _: Duration) -> Result<Box<dyn Connection>, TransportError> {
        // Where nobody answers, no service runs.
        connect(&self.0).map_err(|_| TransportError::Closed)
    }
}

impl Service {
    /// The service that keeps its state in `state`, or `None` when it does not run.
    pub fn connect(state: &Path) -> Result<Option<Service>, String> {
        Service::at(&mut Place(channels::place(state, channels::SERVICE)))
    }

    fn at(place: &mut dyn Connector) -> Result<Option<Service>, String> {
        let build = concat!("dsl ", env!("CARGO_PKG_VERSION"));
        ended(Client::connect(place, build, HANDSHAKE)).map(|client| client.map(Service))
    }

    /// How the guest is; `None` when the service ended.
    pub fn status(&mut self) -> Result<Option<Status>, String> {
        ended(self.0.status().map(Status::from))
    }

    /// Opens or closes a port of a distribution at the host's localhost, at once and from then on.
    pub fn set_port(&mut self, set: SetGuestPort) -> Result<(), String> {
        ended(self.0.done(request::Body::SetGuestPort(set)))?
            .ok_or_else(|| "DSL ended before the port was changed".to_owned())
    }

    /// Gives the distributions' ports from now on. The connection is for them alone, so this is
    /// used up.
    pub fn watch_ports(mut self) -> Result<PortsWatch, String> {
        ended((self.0).done(request::Body::WatchGuestPorts(WatchGuestPorts {})))?;
        Ok(PortsWatch(self.0.into_connection()))
    }

    /// Shuts the guest down. [`Service::watch`] says when it is.
    pub fn stop(&mut self) -> Result<(), String> {
        ended(self.0.stop()).map(drop)
    }

    /// Sleeps until `enough` says so of the guest's status, which it is told now and at every
    /// change, and gives that status; `None` when the service ended before. The connection is for
    /// this alone, so this is used up.
    pub fn watch(self, enough: impl Fn(&Status) -> bool) -> Result<Option<Status>, String> {
        ended(self.watched(enough))
    }

    /// Whether the service ends or did, which is why it left something unanswered. Sleeps until it did.
    pub fn is_gone(mut self) -> Result<bool, String> {
        match self.status()? {
            Some(now) if !now.is_over() => Ok(false),
            Some(_) => self.watch(|_| false).map(|_| true),
            None => Ok(true),
        }
    }

    fn watched(self, enough: impl Fn(&Status) -> bool) -> Result<Status, ClientError<Dsl>> {
        let mut news = self.0.watch_status()?;
        loop {
            if let Some(StatusNews::Status(now)) = news.next(UNTIL_CLOSED)? {
                let status = Status::from(now.status());
                if enough(&status) {
                    return Ok(status);
                }
            }
        }
    }
}

/// Every port of the distributions: the first one now, and another each time one changed, until
/// the service ends.
pub struct PortsWatch(Box<dyn Connection>);

impl Iterator for PortsWatch {
    type Item = Vec<GuestPort>;

    fn next(&mut self) -> Option<Vec<GuestPort>> {
        loop {
            let told = decode(&self.0.recv(None).ok()?).ok()?;
            if let Body::GuestPorts(told) = told.body? {
                return Some(told.ports);
            }
        }
    }
}

/// `None` for a service that ended.
fn ended<T>(result: Result<T, ClientError<Dsl>>) -> Result<Option<T>, String> {
    match result.map_err(Over::from) {
        Ok(done) => Ok(Some(done)),
        Err(Over::Ended) => Ok(None),
        Err(Over::Failed(why)) => Err(why),
    }
}

/// How the host starts the service's program: beside its other programs, so that it lives on
/// when whoever asked for it ends.
struct Launch<'a> {
    program: &'a Path,
    arguments: Vec<String>,
    /// The folder of the user's state, for what the host reads the service's settings from.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    state: &'a Path,
}

/// Makes sure that DSL runs, and returns once its service and every part of it take connections;
/// or says why DSL did not start. `programs` is the folder with `dsl-hostd`, or `None` for the
/// one this program is in.
///
/// A service that is started for this has the distribution `first` start with it, which may still
/// be starting then. One that ran already is asked for a distribution by itself
/// ([`crate::integration::opener::start`]). The second value says whether it was started for this.
pub fn ensure(
    state: &Path,
    programs: Option<&Path>,
    first: &str,
) -> Result<(Service, bool), String> {
    let state = std::path::absolute(state).map_err(|why| why.to_string())?;
    let at = |path: &Path, why: std::io::Error| format!("{}: {why}", path.display());
    channels::make_folders(&state)
        .and_then(|()| layout::make_folder(&state))
        .map_err(|why| at(&state, why))?;
    let one_starts = layout::starting(&state);
    loop {
        if let Some(mut service) = Service::connect(&state)? {
            match service.status()? {
                Some(now) if !now.is_over() => return Ok((service, false)),
                // It is about to end, and says so by closing.
                Some(_) => drop(service.watch(|_| false)?),
                None => {}
            }
        }
        // Of several programs that need DSL at once, one starts it and the others find it.
        let alone = Lock::wait(&one_starts).map_err(|why| at(&one_starts, why))?;
        if let Some(service) = Service::connect(&state)? {
            drop((alone, service));
            continue;
        }
        start(&state, programs, ["--start", first])?;
        let service = Service::connect(&state)?.ok_or_else(|| last_end(&state))?;
        return Ok((service, true));
    }
}

/// Starts the service for nothing but to write the distribution `id` to a tarball, which comes over the
/// connection that this returns. `None` when it runs already, and can be asked.
pub fn export(state: &Path, id: &str) -> Result<Option<Box<dyn Connection>>, String> {
    let state = std::path::absolute(state).map_err(|why| why.to_string())?;
    let at = |path: &Path, why: std::io::Error| format!("{}: {why}", path.display());
    channels::make_folders(&state).map_err(|why| at(&state, why))?;
    let one_starts = layout::starting(&state);
    let _alone = Lock::wait(&one_starts).map_err(|why| at(&one_starts, why))?;
    if let Some(mut service) = Service::connect(&state)? {
        match service.status()? {
            Some(now) if !now.is_over() => return Ok(None),
            // It closes the connection as it ends.
            _ => drop(service.watch(|_| false)?),
        }
    }
    start(&state, None, ["--export", id]).map(Some)
}

/// Why the service last ended.
pub fn last_end(state: &Path) -> String {
    match std::fs::read_to_string(layout::ended(state)) {
        Ok(why) if !why.trim().is_empty() => why.trim().to_owned(),
        _ => "DSL has not run yet".to_owned(),
    }
}

/// Starts the service for `what`, and waits until it takes requests or says why not. Gives the
/// connection over which it said so.
fn start(
    state: &Path,
    programs: Option<&Path>,
    what: [&str; 2],
) -> Result<Box<dyn Connection>, String> {
    updating::check()?;
    let own;
    let programs = match programs {
        Some(programs) => programs,
        None => {
            own = std::env::current_exe().map_err(|why| why.to_string())?;
            own.parent().ok_or("this program is in no folder")?
        }
    };
    let program = programs.join(format!("dsl-hostd{}", std::env::consts::EXE_SUFFIX));
    let program = std::path::absolute(program).map_err(|why| why.to_string())?;
    let told = channels::place(state, channels::TOLD);
    let mut listener = channels::bind(&told, Carries::Frames, Caller::User)?;
    let text = state
        .to_str()
        .ok_or("DSL's state is in a folder whose name is not text")?;
    launch::launch(&Launch {
        program: &program,
        arguments: ["--state", text, "--tell", &told, what[0], what[1]]
            .map(str::to_owned)
            .into(),
        state,
    })
    .map_err(|why| format!("{} did not start: {why}", program.display()))?;
    let died = || {
        let log = layout::log(state);
        format!(
            "DSL's service ended as it started; {} may say why",
            log.display()
        )
    };
    let mut service = listener.accept(Some(PROCESS_START)).map_err(|_| died())?;
    let why = service.recv(None).map_err(|_| died())?;
    if why.is_empty() {
        Ok(service)
    } else {
        Err(String::from_utf8_lossy(&why).into_owned())
    }
}

/// The service's side: whoever started it, waiting to hear how that went.
pub struct Starter(Box<dyn Connection>);

impl Starter {
    pub fn at(place: &str) -> Result<Starter, String> {
        connect(place)
            .map(Starter)
            .map_err(|why| format!("whoever started this program is gone: {why}"))
    }

    /// The service takes connections, or ends for this reason.
    pub fn tell(mut self, how: Result<(), &str>) {
        Starter::say(&mut *self.0, how);
    }

    /// The same over its connection, which carries more after that.
    pub fn say(connection: &mut dyn Connection, how: Result<(), &str>) {
        // One that left meanwhile needs no answer.
        let _ = connection.send(how.err().unwrap_or_default().as_bytes());
    }

    pub fn connection(self) -> Box<dyn Connection> {
        self.0
    }
}

/// The service's last act: the host forgets the job it was.
pub fn over() {
    launch::over();
}

#[cfg(test)]
mod tests {
    use super::*;
    use dsx_process::session::SessionState;
    use dsx_protocol::host_api::types::{
        response, Done, Envelope, Error, ErrorCode, Request, Response, Role,
    };
    use dsx_protocol::host_api::{encode, local_hello, send, service_accept};
    use dsx_transport::memory::{connection_pair, MemoryConnection};

    /// The one connection to a service of the test's.
    struct One(Option<MemoryConnection>);

    impl Connector for One {
        fn connect(&mut self, _: Duration) -> Result<Box<dyn Connection>, TransportError> {
            Ok(Box::new(self.0.take().ok_or(TransportError::Closed)?))
        }
    }

    /// Connects to a service that gives each request what `answer` says, then ends.
    fn service(
        answer: impl Fn(&request::Body) -> response::Body + Send + 'static,
        requests: usize,
        then: Vec<Body>,
    ) -> Service {
        let (ours, mut theirs) = connection_pair();
        std::thread::spawn(move || {
            service_accept(&mut theirs, &local_hello(Role::Service, "test"), HANDSHAKE).unwrap();
            for _ in 0..requests {
                let Ok(Envelope {
                    body:
                        Some(Body::Request(Request {
                            id,
                            body: Some(asked),
                        })),
                }) = decode(&theirs.recv(Some(HANDSHAKE)).unwrap())
                else {
                    panic!("something else than a request came");
                };
                let body = Some(answer(&asked));
                send(&mut theirs, Body::Response(Response { id, body })).unwrap();
            }
            for body in then {
                theirs
                    .send(&encode(&Envelope { body: Some(body) }))
                    .unwrap();
            }
        });
        Service::at(&mut One(Some(ours))).unwrap().unwrap()
    }

    fn done(_: &request::Body) -> response::Body {
        response::Body::Done(Done {})
    }

    fn status(state: SessionState, reason: &str) -> Status {
        Status {
            state,
            reason: reason.to_owned(),
            problem: String::new(),
        }
    }

    fn change(status: &Status) -> Body {
        decode(&status.change()).unwrap().body.unwrap()
    }

    #[test]
    fn x_fr30_the_status_is_heard_until_it_is_enough_or_the_service_ends() {
        let starting = status(SessionState::Starting, "");
        let up = status(SessionState::Active, "");
        let told = || vec![change(&starting), change(&up)];
        let now = service(done, 1, told()).watch(|now| now.state != SessionState::Starting);
        assert_eq!(now, Ok(Some(up.clone())));
        assert_eq!(service(done, 1, told()).watch(|_| false), Ok(None));

        let stopped = status(SessionState::Stopped, "DSL was stopped");
        let wire = stopped.to_wire();
        let answer = move |_: &request::Body| response::Body::Status(wire.clone());
        let mut asked = service(answer, 1, Vec::new());
        assert_eq!(asked.status(), Ok(Some(stopped)));
        assert_eq!(asked.status(), Ok(None), "the service ended meanwhile");
    }

    #[test]
    fn x_fr30_a_service_that_refuses_is_told_in_its_words_and_one_that_is_gone_is_none() {
        let refuse = |_: &request::Body| {
            response::Body::Error(Error {
                code: ErrorCode::InvalidSetting as i32,
                detail: "port 80 is no port of ubuntu".into(),
            })
        };
        let refused = service(refuse, 1, Vec::new()).set_port(SetGuestPort::default());
        assert_eq!(refused, Err("port 80 is no port of ubuntu".to_owned()));
        let gone = service(done, 0, Vec::new()).set_port(SetGuestPort::default());
        assert_eq!(
            gone,
            Err("DSL ended before the port was changed".to_owned())
        );
        assert!(matches!(Service::at(&mut One(None)), Ok(None)));
    }

    #[test]
    fn l_fr13_whoever_heard_no_answer_goes_on_once_the_service_is_gone() {
        for (state, gone) in [
            (SessionState::Active, false),
            (SessionState::Stopping, true),
        ] {
            let wire = status(state, "").to_wire();
            let answer = move |asked: &request::Body| match asked {
                request::Body::GetStatus(_) => response::Body::Status(wire.clone()),
                asked => done(asked),
            };
            assert_eq!(service(answer, 2, Vec::new()).is_gone(), Ok(gone));
        }
        assert_eq!(service(done, 0, Vec::new()).is_gone(), Ok(true));
    }
}
