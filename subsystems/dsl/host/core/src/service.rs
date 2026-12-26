//! The service's answers to DSL's own programs, in the core's local API: how the guest is, to
//! stop it, every change of it, a shell in it, and the distributions' ports at the host's
//! `localhost`.
//!
//! The service lives as long as the guest it runs, so nothing of DSL is left in the computer's
//! memory while DSL is stopped. Whoever wants DSL starts the service ([`crate::starting`]).

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use dsl_base_protocol::types::OpenShell;
use dsx_api::answers::Answers as Taken;
use dsx_api::service::error;
use dsx_api::serving::{answer_requests, serve_clients};
use dsx_protocol::host_api::types::{
    self, envelope::Body, request, response, Done, ErrorCode, Request, Response, Role,
};
use dsx_protocol::host_api::{local_hello, send};
use dsx_transport::{Connection, Listener, Stop};

use crate::looking::Looks;
use crate::ports::Ports;
use crate::power::Power;
use crate::session::Session;
use crate::{choosing, shells};

/// How long a program that connected may take for its first message.
const HANDSHAKE: Duration = Duration::from_secs(5);

/// The build this program names itself by.
pub fn build() -> String {
    format!("dsl-hostd {}", env!("CARGO_PKG_VERSION"))
}

/// Answers every program that connects to `listener` until `over` is set. `stop` shuts the guest down, and
/// `taken` has the requests that are to be answered before `over` is set.
#[allow(clippy::too_many_arguments)]
pub fn serve(
    mut listener: impl Listener,
    over: &Stop,
    session: &Arc<Session>,
    power: &Arc<Power>,
    state: &Path,
    ports: &Arc<Ports>,
    stop: &Arc<dyn Fn() + Send + Sync>,
    taken: &Arc<Taken>,
) {
    let accept = |listener: &mut _| Ok((Listener::accept(listener, None)?, ()));
    let answers = Answers {
        session: Arc::clone(session),
        power: Arc::clone(power),
        state: state.to_owned(),
        ports: Arc::clone(ports),
        stop: Arc::clone(stop),
        taken: Arc::clone(taken),
    };
    let hello = local_hello(Role::Service, &build());
    let serve = move |connection, ()| {
        let answer = |connection, _: &str, asked| answers.answer(connection, asked);
        answer_requests(connection, &hello, HANDSHAKE, "a program", answer);
    };
    if let Err(why) = serve_clients(&mut listener, accept, over, "dsl-host-api", serve) {
        eprintln!("dsl-hostd: no more programs are answered: {why}");
    }
}

/// What the answers are made of.
struct Answers {
    session: Arc<Session>,
    power: Arc<Power>,
    state: PathBuf,
    ports: Arc<Ports>,
    stop: Arc<dyn Fn() + Send + Sync>,
    taken: Arc<Taken>,
}

impl Answers {
    /// Answers one request, or keeps the connection until what was asked for on it is over.
    fn answer(
        &self,
        mut connection: Box<dyn Connection>,
        Request { id, body }: Request,
    ) -> Option<(Box<dyn Connection>, Option<Response>)> {
        // One that is not taken is left to the next service, which the program finds once this one closed.
        let owed = self.taken.take()?;
        let status = || response::Body::Status(self.session.status().to_wire());
        let done = response::Body::Done(Done {});
        // Before what follows on the same connection.
        let done_first = |connection: &mut dyn Connection| {
            let body = Some(response::Body::Done(Done {}));
            send(connection, Body::Response(Response { id, body })).ok()
        };
        let no_watch = || {
            let detail = "this connection takes no watch".into();
            error(ErrorCode::Unavailable, detail)
        };
        let body = match body {
            // Whoever reached the service has a guest that runs.
            Some(request::Body::GetStatus(_) | request::Body::StartSession(_)) => status(),
            Some(request::Body::StopSession(_)) => {
                (self.stop)();
                status()
            }
            Some(request::Body::WatchStatus(_)) => match connection.try_clone_sender() {
                Some(watch) => {
                    done_first(&mut *connection)?;
                    drop(owed);
                    self.session.watch(watch).ok()?;
                    return Some((connection, None));
                }
                None => no_watch(),
            },
            Some(request::Body::OpenShell(asked)) => {
                match open_in_default(asked, &self.power, &self.state) {
                    Ok((shell, _looks)) => {
                        done_first(&mut *connection)?;
                        drop(owed);
                        // A program that leaves is no failure of the service's.
                        let _ = shells::pass(connection, shell);
                        return None;
                    }
                    Err(why) => error(ErrorCode::Unavailable, why),
                }
            }
            Some(request::Body::SetGuestPort(asked)) => match self.ports.set(&asked) {
                Ok(()) => done,
                Err(why) => error(ErrorCode::InvalidSetting, why),
            },
            Some(request::Body::WatchGuestPorts(_)) => match connection.try_clone_sender() {
                Some(watch) => {
                    done_first(&mut *connection)?;
                    drop(owed);
                    let number = self.ports.watch(watch).ok()?;
                    // The connection is for them alone from here on, until the program leaves.
                    while connection.recv(None).is_ok() {}
                    self.ports.unwatch(number);
                    return None;
                }
                None => no_watch(),
            },
            _ => {
                let detail = "DSL's service does not know this request".into();
                error(ErrorCode::UnknownRequest, detail)
            }
        };
        let body = Some(body);
        // It is on its way before it counts as answered.
        send(&mut *connection, Body::Response(Response { id, body })).ok()?;
        drop(owed);
        Some((connection, None))
    }
}

/// The core's local API knows of no distributions: a shell that is asked for with it opens in the
/// default one.
fn open_in_default(
    asked: types::OpenShell,
    power: &Power,
    state: &Path,
) -> Result<(Box<dyn Connection>, Looks), String> {
    let shell = power.shell(OpenShell {
        distribution: choosing::named(state, None)?,
        // One line already, as the user's shell takes it.
        command: asked.command.join(" "),
        rows: asked.rows,
        cols: asked.cols,
        pty: asked.pty,
        folder: asked.folder,
        folder_or_home: asked.folder_or_home,
        ..OpenShell::default()
    })?;
    Ok(shell)
}
