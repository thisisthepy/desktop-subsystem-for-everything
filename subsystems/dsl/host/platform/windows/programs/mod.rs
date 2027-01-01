//! Windows: where the distributions ask for programs, and the answer to each.
//!
//! What is asked is read here and checked against what the user turned on; how a program is run is
//! in [`run`].

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use dsl_run_protocol::types::{Refused, RunProgram};
use dsl_run_protocol::{check, decode, send, Body, LINK, NOT_RUN};
use dsx_process::link_listener::Carries;
pub use dsx_process::pseudo_console::in_console;
use dsx_transport::{Closer, Connection};

use super::{line, switches, Line, Programs};
use crate::channels::{self, Caller};
use crate::integration::listen;
use crate::integration::shell_folder::Places;
use crate::parts::{Given, Part, Running};

mod run;

/// How long the guest may take from the connection to what it asks for.
const ASKS: Duration = Duration::from_secs(5);

/// How many programs run at once. Each has threads here, and a guest that starts them without an
/// end must not take the service down with it.
const AT_ONCE: usize = 256;

/// The place of the service's where the distributions ask.
#[derive(Default)]
pub struct Links {
    links: Vec<(String, String)>,
    closers: Vec<Closer>,
}

impl Part for Links {
    fn name(&self) -> &'static str {
        "programs"
    }

    fn links(&self) -> Vec<(String, String)> {
        self.links.clone()
    }

    fn prepare(&mut self, running: &Running<'_>) -> Result<Given, String> {
        let place = channels::link(running.state, LINK);
        let programs = Arc::clone(running.power.programs());
        let runs = Arc::new(AtomicUsize::new(0));
        let serve = move |connection| serve(connection, &programs, &runs);
        self.closers.push(listen(
            &place,
            Carries::Frames,
            Caller::Guest,
            "programs",
            serve,
        )?);
        self.links.push((LINK.to_owned(), place));
        Ok(Given::default())
    }

    fn stopped(&mut self) {
        for closer in self.closers.drain(..) {
            closer.close();
        }
    }
}

/// One of the programs that run now.
struct Slot<'a>(&'a AtomicUsize);

impl<'a> Slot<'a> {
    fn take(runs: &'a AtomicUsize) -> Option<Slot<'a>> {
        let slot = Slot(runs);
        // Given back as it is dropped, when there was none left too.
        (runs.fetch_add(1, Ordering::Relaxed) < AT_ONCE).then_some(slot)
    }
}

impl Drop for Slot<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

fn serve(mut connection: Box<dyn Connection>, programs: &Programs, runs: &AtomicUsize) {
    let Some(_slot) = Slot::take(runs) else {
        let why = format!("{AT_ONCE} programs of the distributions run already");
        return refuse(&mut *connection, why);
    };
    match asked(&mut *connection, programs) {
        Ok(Some((asked, line))) => run::run(connection, &asked, line),
        // It left without a word.
        Ok(None) => {}
        Err(why) => refuse(&mut *connection, why),
    }
}

fn refuse(connection: &mut dyn Connection, why: String) {
    let code = NOT_RUN;
    // One that left does not hear it.
    let _ = send(connection, Body::Refused(Refused { why, code }));
}

/// What is asked for, once it is known that the distribution may.
fn asked(
    connection: &mut dyn Connection,
    programs: &Programs,
) -> Result<Option<(RunProgram, Line)>, String> {
    let Ok(frame) = connection.recv(Some(ASKS)) else {
        return Ok(None);
    };
    let Body::From(from) = decode(&frame)? else {
        return Err("the guest did not say which distribution asks".into());
    };
    check(&from)?;
    let id = (programs.asks(&from.key)).ok_or("no distribution has this key")?;
    if !switches(&programs.state, &id).0 {
        return Err("programs of Windows are turned off for this distribution".into());
    }
    let Ok(frame) = connection.recv(Some(ASKS)) else {
        return Ok(None);
    };
    let Body::RunProgram(asked) = decode(&frame)? else {
        return Err("the guest did not say what to run".into());
    };
    let places = Places::of(&programs.state, &id);
    let line = line(&asked, &places, &id)?;
    Ok(Some((asked, line)))
}
