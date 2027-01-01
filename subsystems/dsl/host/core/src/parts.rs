//! The one place where DSL's parts join the host service (`dsl-hostd`).
//!
//! The base system (the kernels' processes and the distributions) is the service itself. Every other
//! part is a [`Part`] listed in [`parts`]:
//!
//! - `windows` (`src/windows/`): one host window for each app window, with input, the clipboard
//!   and the input method;
//! - `x-server` (`src/x_server.rs`): the X server for distributions that have none;
//! - `integration` (`src/integration/`): the start menu, sound and file sharing;
//! - `ports` (`src/ports.rs`): the distributions' ports at the host's `localhost`;
//! - `programs` (`src/programs.rs`, Windows): the host's programs that the distributions run;
//! - `cuda` (`subsystems/dsl/host/cuda/`): the CUDA driver API on the host's GPU.
//!
//! A part names the programs of the host that the guests reach ([`Part::links`]), which every kernel's
//! process is started with, and what it has for one kernel alone ([`Part::for_kernel`]). The guest's
//! side of a part registers in `guest/init/src/parts.rs`.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use dsx_api::answers::Answers;
use dsx_files::folder::Offered;
use dsx_transport::Closer;

use crate::kernels::Guest;
use crate::looking::Looking;
use crate::ports::Ports;
use crate::power::Power;
use crate::session::Session;

/// What a part is told before the first kernel starts.
#[derive(Clone)]
pub struct Running<'a> {
    /// The installed distributions, by id, in order.
    pub distributions: &'a [String],
    /// The folder DSL keeps the user's state in.
    pub state: &'a Path,
    /// Shuts every distribution down, as the end of the service's input does.
    pub stop: Arc<dyn Fn() + Send + Sync>,
    /// How each distribution is.
    pub session: Arc<Session>,
    /// Starts and ends each of them.
    pub power: Arc<Power>,
    /// The distributions' ports at the host's localhost.
    pub ports: Arc<Ports>,
    /// Who looks at the distributions: a part that shows windows of it counts them there.
    pub looking: Arc<Looking>,
    /// The requests of the host's programs, which are answered before the service ends.
    pub answers: Arc<Answers>,
}

/// What a part gives a kernel's process to start with, beside its links.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Given {
    /// Folders of the host, by the name the guest's kernel mounts each by.
    pub folders: Vec<(String, PathBuf)>,
    /// Arguments of the kernel's program.
    pub arguments: Vec<String>,
    /// Words of the kernel's command line.
    pub words: Vec<String>,
}

impl Given {
    pub fn add(&mut self, other: Given) {
        // Two parts, or two distributions, may be given the same folder.
        for folder in other.folders {
            if !self.folders.contains(&folder) {
                self.folders.push(folder);
            }
        }
        self.arguments.extend(other.arguments);
        self.words.extend(other.words);
    }
}

/// What is done once a kernel's process is gone, or did not start: when this is dropped, in this order.
#[derive(Default)]
pub struct AtEnd(Vec<Box<dyn FnOnce() + Send>>);

impl AtEnd {
    pub fn add(&mut self, end: impl FnOnce() + Send + 'static) {
        self.0.push(Box::new(end));
    }

    pub fn close(&mut self, place: Closer) {
        self.add(move || place.close());
    }
}

impl Drop for AtEnd {
    fn drop(&mut self) {
        self.0.drain(..).for_each(|end| end());
    }
}

/// What a part has for one kernel alone.
#[derive(Default)]
pub struct ForKernel {
    pub given: Given,
    /// As [`Part::links`].
    pub links: Vec<(String, String)>,
    /// What opens files of the host for the process, of the one part that has it.
    pub offered: Option<Arc<Offered>>,
    pub at_end: AtEnd,
}

/// A part of DSL beside the base system.
pub trait Part: Send {
    /// Its name, for the log.
    fn name(&self) -> &'static str;

    /// DSL starts: the part listens at the places that every kernel reaches from here on, and says what
    /// each kernel's process starts with. An error starts nothing.
    fn prepare(&mut self, _running: &Running<'_>) -> Result<Given, String> {
        Ok(Given::default())
    }

    /// The programs of the host that every guest reaches: the name the guest opens as
    /// `/dev/host-<name>`, and the pipe (or socket) of the host that answers it. The part
    /// listens there already. Asked after [`Part::prepare`].
    fn links(&self) -> Vec<(String, String)> {
        Vec::new()
    }

    /// The kernel of `guest` is about to start: the part listens at that one's own places from here on. An
    /// error starts it not. Asked after [`Part::prepare`], also while other kernels run.
    fn for_kernel(&self, _guest: &Guest) -> Result<ForKernel, String> {
        Ok(ForKernel::default())
    }

    /// Every kernel is gone, and none starts any more.
    fn stopped(&mut self) {}
}

/// Every part, in the order they start.
pub fn parts() -> Vec<Box<dyn Part>> {
    // Each part adds itself here.
    vec![
        #[cfg(any(windows, target_os = "linux"))]
        Box::new(crate::windows::Windows::default()),
        #[cfg(any(windows, target_os = "linux"))]
        Box::new(crate::x_server::XServer),
        Box::new(crate::integration::Integration::default()),
        Box::new(crate::ports::Channels::default()),
        #[cfg(windows)]
        Box::new(crate::programs::Links::default()),
        #[cfg(any(windows, target_os = "linux"))]
        Box::new(crate::cuda::Cuda::default()),
    ]
}

/// Gathers what the parts have for the kernel of `guest` alone.
pub fn for_kernel(parts: &[Box<dyn Part>], guest: &Guest) -> Result<ForKernel, String> {
    let mut all = ForKernel::default();
    for part in parts {
        let mut more = part
            .for_kernel(guest)
            .map_err(|why| format!("{}: {why}", part.name()))?;
        all.given.add(std::mem::take(&mut more.given));
        all.links.append(&mut more.links);
        all.offered = all.offered.or(more.offered.take());
        all.at_end.0.append(&mut more.at_end.0);
    }
    Ok(all)
}

/// Prepares every part, and gathers what they give every kernel's process.
pub fn prepare(parts: &mut [Box<dyn Part>], running: &Running<'_>) -> Result<Given, String> {
    let mut given = Given {
        arguments: service_user()?,
        ..Given::default()
    };
    for part in parts {
        let more = part
            .prepare(running)
            .map_err(|why| format!("{}: {why}", part.name()))?;
        given.add(more);
    }
    Ok(given)
}

/// Tells a kernel's process whose program this service is. On Windows it takes no pipe for the
/// service's that nobody but LocalSystem could have made, unless it is told the user, and then only
/// one that this user's own program made. Elsewhere the sockets are in a folder that only the user
/// may write to ([`crate::channels::make_folders`]).
pub(crate) fn service_user() -> Result<Vec<String>, String> {
    #[cfg(windows)]
    {
        let user = dsx_base::user::current_user_sid().map_err(|why| why.to_string())?;
        Ok(vec!["--service-user".to_owned(), user])
    }
    #[cfg(not(windows))]
    Ok(Vec::new())
}

/// The links of every part.
pub fn links(parts: &[Box<dyn Part>]) -> Vec<(String, String)> {
    parts.iter().flat_map(|part| part.links()).collect()
}
