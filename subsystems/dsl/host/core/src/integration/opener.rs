//! What `dsl-open` and `dsl` ask DSL's service for, one distribution at a time: an app, a shell, its
//! start and its end. An app, a shell and a start have the service started when it does not run. Nothing is asked again after a time: the service says when it takes requests, and
//! answers when the app was opened.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use dsl_integration_protocol::{
    decode, encode, greet, AskMemory, Body, ChangeFeatures, DiskBrought, DiskMounted, Distribution,
    DistributionMemory, ExportDistribution, MountDisk, NotGreeted, OpenApp, OpenShell,
    ReadInstalled, ReleaseDistribution, ShareFolder, StartDistribution, StopDistribution,
    UnmountDisk, UseDefaultUser, WatchDistributions,
};
use dsx_base::percent::decode_text;
use dsx_process::link_listener::connect;
use dsx_transport::{Connection, TransportError};

use super::{BUILD, ENTRIES};
use crate::starting::{self, Service};
use crate::{absent, channels, first_user, places};

/// What an entry asks for.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Asked {
    /// The service's state; `None` for the user's own.
    pub state: Option<PathBuf>,
    /// The folder with `dsl-hostd`; `None` for the one this program is in.
    pub programs: Option<PathBuf>,
    pub action: String,
    pub distribution: String,
    pub app: String,
    /// The host's paths, and URLs.
    pub files: Vec<String>,
}

const USAGE: &str =
    "usage: dsl-open [--state <folder>] [--action <id>] <distribution> <app> [<file or link>]...";

impl Asked {
    pub fn parse(arguments: impl IntoIterator<Item = OsString>) -> Result<Asked, String> {
        let mut asked = Asked::default();
        let mut arguments = arguments.into_iter();
        let text = |argument: OsString| {
            argument
                .into_string()
                .map_err(|argument| format!("{argument:?} is not text"))
        };
        asked.distribution = loop {
            let argument = text(arguments.next().ok_or(USAGE)?)?;
            match argument.as_str() {
                "--state" => asked.state = Some(arguments.next().ok_or(USAGE)?.into()),
                "--action" => asked.action = text(arguments.next().ok_or(USAGE)?)?,
                _ => break argument,
            }
        };
        asked.app = text(arguments.next().ok_or(USAGE)?)?;
        for file in arguments {
            asked.files.push(whole(&text(file)?)?);
        }
        Ok(asked)
    }
}

/// `file` as the service takes it: a link of the web and its like as it is, and a file by its
/// whole path, since the service runs in another folder.
fn whole(file: &str) -> Result<String, String> {
    let path = match file.get(..7) {
        Some(start) if start.eq_ignore_ascii_case("file://") => {
            let path = &file[7..];
            let path = path.strip_prefix("localhost").unwrap_or(path);
            let path = decode_text(path).ok_or_else(|| format!("{file} is no link to a file"))?;
            // `/C:/x` is `C:/x`.
            let drive = path.as_bytes().get(2) == Some(&b':');
            if cfg!(windows) && drive {
                path[1..].to_owned()
            } else {
                path
            }
        }
        _ if super::opening::is_url(file) => return Ok(file.to_owned()),
        _ => file.to_owned(),
    };
    let path = std::path::absolute(&path).map_err(|why| format!("{path}: {why}"))?;
    path.into_os_string()
        .into_string()
        .map_err(|path| format!("{path:?} is not text"))
}

/// Has the app opened, and waits until it is.
pub fn open(asked: &Asked) -> Result<(), String> {
    let state = asked.state.clone().or_else(places::state);
    let state = state.ok_or("this user has no folder for DSL's state")?;
    // As with WSL, an app waits while its user is being set up.
    first_user::wait(&state, &asked.distribution)?;
    let programs = asked.programs.as_deref();
    let own = std::env::current_exe().ok();
    let beside = programs.or_else(|| own.as_deref()?.parent());
    let beside = beside.unwrap_or(Path::new(""));
    if !absent::may_open(&state, beside, &asked.distribution, &asked.app)? {
        return Ok(());
    }
    let body = Body::OpenApp(OpenApp {
        request: 1,
        distribution: asked.distribution.clone(),
        app: asked.app.clone(),
        action: asked.action.clone(),
        files: asked.files.clone(),
        // The service says who the user is.
        user: String::new(),
    });
    started(&state, programs, &asked.distribution, body).map(drop)
}

/// Has a distribution run, and waits until it is up.
pub fn start(state: &Path, distribution: &str) -> Result<(), String> {
    let body = Body::StartDistribution(StartDistribution {
        request: 1,
        distribution: distribution.to_owned(),
    });
    started(state, None, distribution, body).map(drop)
}

/// Ends a distribution, and waits until it is off.
pub fn stop(state: &Path, distribution: &str, force: bool) -> Result<(), String> {
    let Some(mut connection) = running(state)? else {
        return Ok(());
    };
    let body = Body::StopDistribution(StopDistribution {
        request: 1,
        distribution: distribution.to_owned(),
        force,
    });
    match ask(&mut *connection, body) {
        // With the last one the service goes too.
        Err(why) if why != STOPPED => Err(why),
        _ => Ok(()),
    }
}

/// Ends the distribution `id` and has nothing of DSL have its files open, for as long as the connection
/// is kept or until [`done`] over it. `None` when no service runs, or when it goes with that distribution,
/// whose files its kernel may still have then.
pub fn release(state: &Path, id: &str) -> Result<Option<Box<dyn Connection>>, String> {
    let runs = Service::connect(state)?;
    let Some(mut connection) = running(state)? else {
        return Ok(None);
    };
    let body = Body::ReleaseDistribution(ReleaseDistribution {
        request: 1,
        distribution: id.to_owned(),
    });
    match ask(&mut *connection, body) {
        Err(why) if why == STOPPED => gone(runs).map(|()| None),
        done => done.map(|()| Some(connection)),
    }
}

/// The list of the installed distributions, or the place of the one that `released` stands for, is
/// another now: the service goes by it when this returns, and may start that one again.
pub fn done(released: &mut dyn Connection) -> Result<(), String> {
    ask(released, Body::ReadInstalled(ReadInstalled { request: 1 }))
}

/// Has the service go by the list of the installed distributions as it is now. False when none runs.
pub fn read_installed(state: &Path) -> Result<bool, String> {
    let Some(mut connection) = running(state)? else {
        return Ok(false);
    };
    match done(&mut *connection) {
        Err(why) if why == STOPPED => Ok(false),
        done => done.map(|()| true),
    }
}

/// Has the service change the features of a distribution, and waits until it did. False when none runs.
pub fn change_features(state: &Path, asked: ChangeFeatures) -> Result<bool, String> {
    let Some(mut connection) = running(state)? else {
        return Ok(false);
    };
    match ask(&mut *connection, Body::ChangeFeatures(asked)) {
        // It ended before it took this.
        Err(why) if why == STOPPED => Ok(false),
        done => done.map(|()| true),
    }
}

/// Ends the distribution `id` and has the guest write its tarball, which the connection carries. A service
/// that does not run is started for that alone.
pub fn export(state: &Path, id: &str) -> Result<Box<dyn Connection>, String> {
    loop {
        // Before its connection, so that it is known whose end that one's is.
        let runs = Service::connect(state)?;
        let Some(mut connection) = running(state)? else {
            gone(runs)?;
            if let Some(connection) = starting::export(state, id)? {
                return Ok(connection);
            }
            // Somebody else started it.
            continue;
        };
        let body = Body::ExportDistribution(ExportDistribution {
            request: 1,
            distribution: id.to_owned(),
        });
        match ask(&mut *connection, body) {
            // It ended before it could.
            Err(why) if why == STOPPED => gone(runs)?,
            asked => return asked.map(|()| connection),
        }
    }
}

/// Opens a shell in its distribution, which starts when it is off. The connection carries the
/// shell alone from then on.
pub fn shell(state: &Path, asked: OpenShell) -> Result<Box<dyn Connection>, String> {
    let distribution = asked.distribution.clone();
    started(state, None, &distribution, Body::OpenShell(asked))
}

/// Gives a distribution a disk, which starts when it is off. `bring` has a device opened that only an
/// administrator may open, and given to the service at the place and with the key that it gets.
pub fn mount(
    state: &Path,
    asked: MountDisk,
    bring: impl Fn(&str, &[u8]) -> Result<(), String>,
) -> Result<DiskMounted, String> {
    let distribution = asked.distribution.clone();
    let mut connection = started(state, None, &distribution, Body::MountDisk(asked))?;
    loop {
        let frame = connection.recv(None).map_err(|_| STOPPED.to_owned())?;
        match decode(&frame)? {
            Some(Body::BringDisk(asked)) => {
                bring(&asked.place, &asked.key)?;
                if !say(&mut *connection, Body::DiskBrought(DiskBrought {}))? {
                    return Err(STOPPED.to_owned());
                }
            }
            Some(Body::DiskMounted(mounted)) if mounted.error.is_empty() => return Ok(mounted),
            Some(Body::DiskMounted(mounted)) => return Err(mounted.error),
            _ => {}
        }
    }
}

/// Takes a disk away from the distribution that has it, or every one when `disk` is empty. `false` when no
/// service runs: no distribution has any then.
pub fn unmount(state: &Path, disk: &str) -> Result<bool, String> {
    let Some(mut connection) = running(state)? else {
        return Ok(false);
    };
    let body = Body::UnmountDisk(UnmountDisk {
        request: 1,
        disk: disk.to_owned(),
    });
    match ask(&mut *connection, body) {
        // It ended, and every disk was let go of with its distribution.
        Err(why) if why == STOPPED => Ok(false),
        done => done.map(|()| true),
    }
}

/// How much memory the programs of each distribution that runs use. None when no service runs.
pub fn memory(state: &Path) -> Result<Vec<DistributionMemory>, String> {
    let Some(mut connection) = running(state)? else {
        return Ok(Vec::new());
    };
    // One that ends meanwhile has none.
    if !say(&mut *connection, Body::AskMemory(AskMemory { request: 1 }))? {
        return Ok(Vec::new());
    }
    while let Ok(frame) = connection.recv(None) {
        match decode(&frame)? {
            Some(Body::MemoryUse(used)) => return Ok(used.distributions),
            Some(Body::Opened(_)) => break,
            _ => {}
        }
    }
    Ok(Vec::new())
}

/// A connection to the service that runs; `None` when none does. One that ends may close the connection
/// before it took it, which is no other case for whoever asks.
fn running(state: &Path) -> Result<Option<Box<dyn Connection>>, String> {
    let Ok(mut connection) = connect(&channels::place(state, ENTRIES)) else {
        return Ok(None);
    };
    match greet(&mut *connection, BUILD) {
        Err(NotGreeted::Closed) => Ok(None),
        greeted => Ok(greeted.map(|()| Some(connection))?),
    }
}

/// Has the service that runs turn `what` of the host's on or off for `distribution`, and waits
/// until the distribution has it so. `false` when no service runs.
pub fn share(state: &Path, distribution: &str, what: &str, on: bool) -> Result<bool, String> {
    let Some(mut connection) = running(state)? else {
        return Ok(false);
    };
    let body = Body::ShareFolder(ShareFolder {
        request: 1,
        distribution: distribution.to_owned(),
        what: what.to_owned(),
        on,
    });
    match ask(&mut *connection, body) {
        // It ended before it took this.
        Err(why) if why == STOPPED => Ok(false),
        done => done.map(|()| true),
    }
}

/// Has a distribution that runs give what it sees of the host's to its new default user, and
/// waits until it did.
pub fn use_default_user(state: &Path, distribution: &str) -> Result<(), String> {
    let Some(mut connection) = running(state)? else {
        return Ok(());
    };
    let body = Body::UseDefaultUser(UseDefaultUser {
        request: 1,
        distribution: distribution.to_owned(),
        user: String::new(),
    });
    match ask(&mut *connection, body) {
        // One that is off has it as it starts.
        Err(why) if why == STOPPED => Ok(()),
        done => done,
    }
}

/// How each distribution is while the service runs: now, and again at each change.
pub struct Distributions(Box<dyn Connection>);

impl Iterator for Distributions {
    type Item = Vec<Distribution>;

    fn next(&mut self) -> Option<Vec<Distribution>> {
        loop {
            let frame = self.0.recv(None).ok()?;
            if let Some(Body::Distributions(told)) = decode(&frame).ok()? {
                return Some(told.distributions);
            }
        }
    }
}

/// Follows how each distribution is. `None` when no service runs.
pub fn watch_distributions(state: &Path) -> Result<Option<Distributions>, String> {
    let Some(mut connection) = running(state)? else {
        return Ok(None);
    };
    let watch = Body::WatchDistributions(WatchDistributions {});
    Ok(say(&mut *connection, watch)?.then(|| Distributions(connection)))
}

/// What is said of a service that ended before it answered. It answers whatever it takes, so it did
/// nothing of what was asked, unless that was to end a distribution.
pub(crate) const STOPPED: &str = "DSL stopped before it was done";

/// Tells the service something. False when it ended.
fn say(connection: &mut dyn Connection, body: Body) -> Result<bool, String> {
    match connection.send(&encode(body)) {
        Err(TransportError::Closed) => Ok(false),
        sent => sent.map(|()| true).map_err(|why| why.to_string()),
    }
}

/// Asks the service for something, and waits until it is done.
fn ask(connection: &mut dyn Connection, body: Body) -> Result<(), String> {
    if !say(connection, body)? {
        return Err(STOPPED.to_owned());
    }
    loop {
        let frame = connection.recv(None).map_err(|_| STOPPED.to_owned())?;
        if let Some(Body::Opened(opened)) = decode(&frame)? {
            return match opened.error.as_str() {
                "" => Ok(()),
                why => Err(why.to_owned()),
            };
        }
    }
}

/// The service that `runs` left something unanswered: sleeps until it is gone, which is why. An error
/// when it goes on.
fn gone(runs: Option<Service>) -> Result<(), String> {
    match runs.map_or(Ok(true), Service::is_gone)? {
        true => Ok(()),
        false => Err(STOPPED.to_owned()),
    }
}

/// Asks the service for something in `distribution`, and gives the connection once it is done. The
/// service is started with that distribution when it does not run, and one that ends leaves what it is
/// asked to the next.
fn started(
    state: &Path,
    programs: Option<&Path>,
    distribution: &str,
    body: Body,
) -> Result<Box<dyn Connection>, String> {
    loop {
        let (runs, is_new) = starting::ensure(state, programs, distribution)?;
        if let Some(mut connection) = running(state)? {
            match ask(&mut *connection, body.clone()) {
                Err(why) if why == STOPPED => {}
                done => return done.map(|()| connection),
            }
        }
        gone(Some(runs))?;
        if is_new {
            // The next would end as this one did, whose reason says more than that it ended.
            return Err(starting::last_end(state));
        }
    }
}

/// Tells the user why an app did not open.
pub fn tell(why: &str) {
    eprintln!("dsl-open: {why}");
    #[cfg(windows)]
    {
        use windows_sys::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONERROR, MB_OK};
        let wide = |text: &str| -> Vec<u16> { text.encode_utf16().chain([0]).collect() };
        // SAFETY: NUL-terminated text that outlives the call.
        unsafe {
            MessageBoxW(
                std::ptr::null_mut(),
                wide(why).as_ptr(),
                wide(crate::kernel::GUEST_NAME).as_ptr(),
                MB_OK | MB_ICONERROR,
            )
        };
    }
    #[cfg(target_os = "macos")]
    {
        // The text is an argument, so nothing in it is read as a script.
        let script = "on run argv\ndisplay alert \"DSL\" message (item 1 of argv)\nend run";
        let _ = std::process::Command::new("osascript")
            .args(["-e", script, why])
            .status();
    }
    #[cfg(target_os = "linux")]
    {
        let _ = std::process::Command::new("notify-send")
            .args(["--app-name=DSL", "--", crate::kernel::GUEST_NAME, why])
            .status();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::channels::Caller;
    use dsx_process::link_listener::Carries;
    use dsx_transport::Listener;

    /// The service ends after the program connected and before it greets it. The program once failed
    /// with the transport's words then, also for a move, which only needs the service to be gone.
    #[test]
    fn l_fr15_a_service_that_ends_as_a_program_connects_does_not_run() {
        let state = std::env::temp_dir().join(format!("dsl-ends-{}", std::process::id()));
        std::fs::create_dir_all(&state).unwrap();
        channels::make_folders(&state).unwrap();
        let place = channels::place(&state, ENTRIES);
        let asks: [fn(&Path) -> bool; 6] = [
            |state| release(state, "ubuntu").unwrap().is_none(),
            |state| !read_installed(state).unwrap(),
            |state| stop(state, "ubuntu", false).is_ok(),
            |state| !share(state, "ubuntu", "drives", true).unwrap(),
            |state| memory(state).unwrap().is_empty(),
            |state| watch_distributions(state).unwrap().is_none(),
        ];
        for ask in asks {
            let mut ends = channels::bind(&place, Carries::Frames, Caller::User).unwrap();
            let asking = {
                let state = state.clone();
                std::thread::spawn(move || ask(&state))
            };
            let taken = ends.accept(None).unwrap();
            drop((taken, ends));
            assert!(asking.join().unwrap());
        }
        std::fs::remove_dir_all(&state).unwrap();
    }

    fn parse(arguments: &[&str]) -> Result<Asked, String> {
        Asked::parse(arguments.iter().map(OsString::from))
    }

    #[test]
    fn lfr5_whatever_follows_the_app_is_a_file() {
        let asked = parse(&[
            "--action",
            "new",
            "ubuntu",
            "x.desktop",
            "--state",
            "mailto:a",
        ]);
        let asked = asked.unwrap();
        assert_eq!((asked.action.as_str(), asked.state), ("new", None));
        assert!(asked.files[0].ends_with("--state"));
        assert!(Path::new(&asked.files[0]).is_absolute());
        assert_eq!(asked.files[1], "mailto:a");
        assert!(parse(&["ubuntu"]).is_err());
    }

    #[test]
    fn lfr5_a_link_to_a_file_is_the_file() {
        if cfg!(windows) {
            assert_eq!(whole("file:///C:/a%20b.txt").unwrap(), r"C:\a b.txt");
        } else {
            assert_eq!(whole("file:///a%20b.txt").unwrap(), "/a b.txt");
            assert_eq!(whole("file://localhost/a").unwrap(), "/a");
        }
        assert_eq!(whole("https://x/%20").unwrap(), "https://x/%20");
    }
}
