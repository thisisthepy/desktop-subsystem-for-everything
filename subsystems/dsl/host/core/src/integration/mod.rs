//! DSL's integration with the host: the guest's apps in the host's start menu, their sound, and
//! the files of each side on the other.
//!
//! - [`menu`]: the entries of the guest's apps in the host's start menu, and what they open.
//! - [`opening`]: the connection to the guest that brings the apps and takes what is opened, and
//!   the place where the entries ask for them.
//! - [`opener`]: what an entry runs.
//! - [`shares`]: which of the host's folders and drives each distribution sees.
//! - [`passed`]: which of the host's variables a shell gets.
//! - [`sound`]: which app each sound of the guest is of, for the host's mixer.
//! - `files` (Windows): the distributions' files under `\\dsx`.
//! - [`icons`]: an app's images as the host's icon files.
//!
//! What touches one host is under `host/platform/<host>/integration/`.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};

use dsx_base::sandbox::System;
use dsx_process::link_listener::{Carries, LinkListener};
use dsx_transport::accept_wait::serve_each as serve_apart;
use dsx_transport::{Closer, Connection, Listener, Stop, TransportError};

use crate::channels::{self, Caller};
use crate::distros::display_name;
use crate::kernels::Guest;
use crate::parts::{ForKernel, Given, Part, Running};
use crate::power::Joined;

#[cfg(windows)]
#[path = "../../../platform/windows/integration/files.rs"]
pub mod files;
pub mod icons;
pub mod menu;
pub mod opener;
pub mod opening;
pub mod passed;
pub mod shares;
pub mod shell_folder;
pub mod sound;

/// The name of the place where an entry asks for its app.
pub const ENTRIES: &str = "entries";

/// What this build calls itself.
pub const BUILD: &str = concat!("dsl ", env!("CARGO_PKG_VERSION"));

/// Whether DSL is a sandbox on this host, which its apps then say in their names.
pub fn is_sandbox() -> bool {
    System::Linux.is_sandbox_on(System::host())
}

/// Says something for whoever reads the service's log.
fn say(what: &str) {
    eprintln!("dsl-hostd: {what}");
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Serves each connection to `place` on a thread of its own, until the closer is used.
pub(crate) fn listen(
    place: &str,
    carries: Carries,
    caller: Caller,
    name: &'static str,
    serve: impl Fn(Box<dyn Connection>) + Send + Sync + 'static,
) -> Result<Closer, String> {
    let accept = |listener: &mut LinkListener| listener.accept(None);
    serve_each(channels::bind(place, carries, caller)?, name, accept, serve)
}

/// Serves each connection that `accept` takes from `listener`, as [`listen`] does.
fn serve_each<C: Send + 'static>(
    mut listener: LinkListener,
    name: &'static str,
    accept: impl Fn(&mut LinkListener) -> Result<C, TransportError> + Send + 'static,
    serve: impl Fn(C) + Send + Sync + 'static,
) -> Result<Closer, String> {
    let stop = Stop::new();
    let over = stop.clone();
    let run = move || {
        let lost = |why: &TransportError| {
            if *why != TransportError::Closed {
                say(&format!("a connection for {name} is lost: {why}"));
            }
        };
        let serve = move |_hold, connection| serve(connection);
        let ended = serve_apart(&mut listener, accept, &over, name, lost, serve);
        if let Err(why) = ended {
            say(&format!("no more connections for {name} are taken: {why}"));
        }
    };
    std::thread::Builder::new()
        .name(name.into())
        .spawn(run)
        .map_err(|why| why.to_string())?;
    Ok(Closer::new(move || stop.stop()))
}

/// The name of each distribution in the entries of its apps, which have it when there are several.
fn names_of(distributions: &[String]) -> BTreeMap<String, Option<String>> {
    let several = distributions.len() > 1;
    let name = |id: &String| (id.clone(), several.then(|| display_name(id)));
    distributions.iter().map(name).collect()
}

struct Shared {
    state: PathBuf,
    opening: Arc<opening::Opening>,
    shares: Arc<shares::Sharing>,
}

/// The integration as a part of DSL's service.
#[derive(Default)]
pub struct Integration {
    links: Vec<(String, String)>,
    closers: Vec<Closer>,
    /// What each kernel gets places of its own for.
    shared: Option<Shared>,
    #[cfg(windows)]
    files: Option<Arc<files::Files>>,
}

impl Part for Integration {
    fn name(&self) -> &'static str {
        "integration"
    }

    fn links(&self) -> Vec<(String, String)> {
        self.links.clone()
    }

    fn prepare(&mut self, running: &Running<'_>) -> Result<Given, String> {
        let state = running.state;
        let shares = Arc::new(shares::Sharing::new(state, running.distributions));
        let menu = menu::Menu::open(state, names_of(running.distributions))?;
        let opening = Arc::new(opening::Opening::new(
            menu,
            Arc::clone(&shares),
            Arc::clone(&running.session),
            Arc::clone(&running.power),
            Arc::clone(&running.answers),
        ));
        #[cfg(windows)]
        let files = Arc::new(files::Files::new(Arc::clone(&opening))?);
        let (seen, told) = (Arc::clone(&shares), Arc::downgrade(&opening));
        let (folders, names) = (Arc::clone(&shares), Arc::downgrade(&opening));
        let ports = Arc::clone(&running.ports);
        #[cfg(windows)]
        let shown = Arc::downgrade(&files);
        running.power.join(Joined {
            shares: Box::new(move |id| seen.words(id)),
            settings_read: Arc::new(move |id| {
                if let Some(opening) = told.upgrade() {
                    opening.settings_read(id);
                }
            }),
            installed: Box::new(move |all| {
                folders.set_installed(all);
                ports.set_installed(all);
                if let Some(opening) = names.upgrade() {
                    opening.set_installed(names_of(all));
                }
                #[cfg(windows)]
                if let Some(files) = shown.upgrade() {
                    files.set_installed(all);
                }
            }),
        });

        let place = channels::place(state, ENTRIES);
        let entries = Arc::clone(&opening);
        // Until the service ends, and not only until the last kernel is gone: a program that finds nobody here
        // finds the service over.
        running.answers.close_at_end(listen(
            &place,
            Carries::Frames,
            Caller::User,
            "entries",
            move |connection| entries.serve_entry(connection),
        )?);
        #[cfg(windows)]
        {
            let place = channels::link(state, dsl_integration_protocol::FILES_LINK);
            files.set_installed(running.distributions);
            let servers = Arc::clone(&files);
            self.closers.push(listen(
                &place,
                Carries::Bytes,
                Caller::Guest,
                "files",
                move |c| servers.serve_guest(c),
            )?);
            self.links
                .push((dsl_integration_protocol::FILES_LINK.to_owned(), place));
            self.files = Some(files);
        }

        self.shared = Some(Shared {
            state: state.to_owned(),
            opening,
            shares,
        });
        Ok(Given::default())
    }

    fn for_kernel(&self, guest: &Guest) -> Result<ForKernel, String> {
        let shared = self.shared.as_ref().ok_or("it is not prepared")?;
        let (state, kernel) = (&shared.state, &guest.kernel);
        let place = |name: &str| channels::link_of(state, guest.number, name);
        let mut own = ForKernel::default();

        let apps = place(dsl_integration_protocol::LINK);
        let (opening, of) = (Arc::clone(&shared.opening), kernel.clone());
        own.at_end.close(listen(
            &apps,
            Carries::Frames,
            Caller::Guest,
            "apps",
            move |c| opening.serve_guest(&of, c),
        )?);
        own.links
            .push((dsl_integration_protocol::LINK.to_owned(), apps));

        // Each kernel's process plays the sound of its own distribution.
        let sound = Arc::new(sound::Sound::default());
        let servers = place(dsl_integration_protocol::SOUND_LINK);
        let serves = Arc::clone(&sound);
        own.at_end.close(listen(
            &servers,
            Carries::Frames,
            Caller::Guest,
            "sound",
            move |c| serves.serve_guest(c),
        )?);
        own.links
            .push((dsl_integration_protocol::SOUND_LINK.to_owned(), servers));
        let player = place("player");
        let (plays, kept) = (Arc::clone(&sound), state.clone());
        own.at_end.close(listen(
            &player,
            Carries::Frames,
            Caller::Guest,
            "player",
            move |c| plays.serve_player(c, &kept),
        )?);
        own.given.arguments = sound::arguments(state, &player);

        // The process has the shared folders' files opened here.
        let folders = place("folders");
        let offered = shared.shares.kernel_starts(kernel);
        let (shares, of) = (Arc::clone(&shared.shares), kernel.clone());
        let ends = Arc::clone(&offered);
        own.at_end.add(move || {
            shares.kernel_is_gone(&of);
            ends.end();
        });
        let serves = Arc::clone(&offered);
        own.at_end.close(serve_each(
            channels::bind(&folders, Carries::Bytes, Caller::Guest)?,
            "folders",
            LinkListener::accept_passing,
            move |connection| {
                if let Err(why) = serves.serve(connection) {
                    say(&format!("a connection for folders ended: {why}"));
                }
            },
        )?);
        own.given
            .arguments
            .extend(["--offered".to_owned(), folders]);
        own.offered = Some(offered);

        shared.opening.kernel_starts(kernel);
        let (opening, of) = (Arc::clone(&shared.opening), kernel.clone());
        own.at_end.add(move || {
            opening.kernel_is_gone(&of);
            sound.over();
        });
        Ok(own)
    }

    fn stopped(&mut self) {
        for closer in self.closers.drain(..) {
            closer.close();
        }
        #[cfg(windows)]
        drop(self.files.take());
        self.shared = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::mpsc;
    use std::time::Duration;

    const WAIT: Duration = Duration::from_secs(10);

    /// The computer has room for one connection. The loop once asked for another at once, and
    /// again, for as long as there was none.
    #[test]
    fn x_nfr7_a_place_that_can_take_no_connection_waits_until_one_ends() {
        let state = std::env::temp_dir().join(format!("dsl-full-{}", std::process::id()));
        channels::make_folders(&state).unwrap();
        let place = channels::place(&state, "full");
        let listener = channels::bind(&place, Carries::Frames, Caller::User).unwrap();
        let (asks, asked) = mpsc::channel();
        let count = AtomicUsize::new(0);
        let accept = move |_: &mut LinkListener| {
            asks.send(()).unwrap();
            // The first comes, and the third, once the first left.
            match count.fetch_add(1, Ordering::SeqCst) {
                0 | 2 => Ok(()),
                _ => Err(TransportError::Io {
                    kind: std::io::ErrorKind::Other,
                    message: "no room".into(),
                }),
            }
        };
        let (leave, leaves) = mpsc::channel::<()>();
        let leaves = Mutex::new(leaves);
        let serve = move |()| {
            let _ = lock(&leaves).recv();
        };
        let closer = serve_each(listener, "test", accept, serve).unwrap();
        for _ in 0..2 {
            asked.recv_timeout(WAIT).unwrap();
        }
        let quiet = asked.recv_timeout(Duration::from_millis(200));
        assert_eq!(quiet, Err(mpsc::RecvTimeoutError::Timeout));
        leave.send(()).unwrap();
        for _ in 0..2 {
            asked.recv_timeout(WAIT).unwrap();
        }
        // The one that is there still does not keep the place from being closed.
        closer.close();
        let over = asked.recv_timeout(WAIT);
        assert_eq!(over, Err(mpsc::RecvTimeoutError::Disconnected));
        drop(leave);
        let _ = std::fs::remove_dir_all(&state);
    }
}
