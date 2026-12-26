//! `dsl-hostd`: DSL's host service. It starts the one kernel process with every installed
//! distribution and DSL's parts, answers DSL's other programs, and ends with the guest: nothing
//! of DSL is in the computer's memory while no distribution runs. Nothing here waits on a timer.
//!
//! `dsl-hostd [--state <folder>] [--start <id>] [--report] [--tell <place>]`. `dsl-kernel`, DSL's kernel
//! and the guest's first files are beside this program. `--tell <place> --export <id>` starts no
//! distribution: that one's tarball goes to `<place>` after the word that the service is there.
//!
//! The host starts it with `--tell` for the program that needs DSL
//! (`dsl_host_core::starting::ensure`). It then has no terminal: what it and the guest say goes
//! to `dsl.log` of its state, and it runs until DSL is stopped, every distribution shut down or
//! the user signs out. Without `--tell` the end of its input stops DSL, as the end of the test
//! that started it does.
//!
//! `--start` names the distribution that starts with the guest, and without it that is the default
//! one. The others start when something needs them, and each ends by itself (`dsl_host_core::power`).
//!
//! `--state` names another folder than the user's own for DSL's state, and with `--report` the
//! guest says on its console what runs in each distribution once it is up: both are for tests.
//!
//! `dsl-hostd [--state <folder>] --leave` starts nothing: a package that removes DSL runs it as
//! each user, for what DSL made outside the distributions to go (`dsl_host_core::leaving`).

use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{ChildStderr, Command, ExitCode, Stdio};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;

use dsl_host_core::channels::{self, Caller};
use dsl_host_core::control::Control;
use dsl_host_core::held::{self, Held};
use dsl_host_core::integration::opener;
use dsl_host_core::kernel::{self, Start};
use dsl_host_core::looking::Looking;
use dsl_host_core::orders::Kernel;
use dsl_host_core::parts::{self, Running};
use dsl_host_core::ports::Ports;
use dsl_host_core::power::Power;
use dsl_host_core::session::{why_ended, Session};
use dsl_host_core::shells::Shells;
use dsl_host_core::starting::{self, Starter};
use dsl_host_core::{
    choosing, install, layout, leaving, limit, log, places, running, service, session_end,
    terminal_profiles, update,
};
use dsx_api::answers::{Answers, Owed};
use dsx_files::file_write::replace_in_new_folder;
use dsx_memory::host_facts::HostFacts;
use dsx_process::admissions::Admissions;
use dsx_process::ending::starts_again;
use dsx_process::link_listener::Carries;
use dsx_process::session::SessionState;
use dsx_transport::{Connection, Stop};

#[cfg(windows)]
use dsx_memory::host_facts::host::ComputerFacts as Facts;
#[cfg(target_os = "macos")]
use dsx_memory::host_facts::host::MacFacts as Facts;
#[cfg(target_os = "linux")]
use dsx_memory::host_facts::host::ProcFacts as Facts;

const USAGE: &str =
    "usage: dsl-hostd [--state <folder>] [--start <id>] [--report] [--tell <place>] | \
     [--state <folder>] --tell <place> --export <id> | [--state <folder>] --leave";

/// What is found as the reason of an end that this program could not write one for.
const DIED: &str = "DSL's service crashed; it starts again when it is asked for";

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Whoever started the service, until that was told how the start went.
#[derive(Default)]
struct Waiting(Mutex<Option<Starter>>);

impl Waiting {
    fn tell(&self, how: Result<(), &str>) {
        if let Some(starter) = self.take() {
            starter.tell(how);
        }
    }

    fn take(&self) -> Option<Starter> {
        lock(&self.0).take()
    }
}

struct Arguments {
    state: PathBuf,
    start: Option<String>,
    export: Option<String>,
    report: bool,
    leave: bool,
    tell: Option<String>,
}

impl Arguments {
    fn read() -> Result<Arguments, String> {
        let (mut state, mut report, mut leave, mut tell) = (None, false, false, None);
        let (mut start, mut export) = (None, None);
        let mut arguments = std::env::args_os().skip(1);
        while let Some(argument) = arguments.next() {
            match argument.to_str() {
                Some("--state") => state = Some(PathBuf::from(arguments.next().ok_or(USAGE)?)),
                Some("--start") => {
                    let id = arguments.next().and_then(|id| id.into_string().ok());
                    start = Some(id.ok_or(USAGE)?);
                }
                Some("--export") => {
                    let id = arguments.next().and_then(|id| id.into_string().ok());
                    export = Some(id.ok_or(USAGE)?);
                }
                Some("--report") => report = true,
                Some("--leave") => leave = true,
                Some("--tell") => {
                    let place = arguments.next().and_then(|place| place.into_string().ok());
                    tell = Some(place.ok_or(USAGE)?);
                }
                _ => return Err(USAGE.to_owned()),
            }
        }
        if export.is_some() && tell.is_none() {
            return Err(USAGE.to_owned());
        }
        let state = state
            .or_else(places::state)
            .ok_or("this user has no folder for DSL's state")?;
        Ok(Arguments {
            state: std::path::absolute(state).map_err(|why| why.to_string())?,
            start,
            export,
            report,
            leave,
            tell,
        })
    }
}

fn main() -> ExitCode {
    #[cfg(windows)]
    if let Some(code) = dsl_host_core::programs::in_console() {
        return code;
    }
    let mut held = None;
    let waiting = Arc::new(Waiting::default());
    let done = Arguments::read().and_then(|arguments| {
        if arguments.leave {
            let left = leaving::leave(&arguments.state);
            return left.map(|()| (ExitCode::SUCCESS, Vec::new(), PathBuf::new()));
        }
        if let Some(place) = &arguments.tell {
            *lock(&waiting.0) = Some(Starter::at(place)?);
        }
        run(&arguments, &waiting, &mut held)
            .map(|(code, again)| (code, again, arguments.state.clone()))
    });
    if let Ok((_, again, state)) = &done {
        if !again.is_empty() {
            // The next service has the log and the state.
            drop(held.take());
            if let Err(why) = start_again(state, again) {
                eprintln!("dsl-hostd: DSL did not start again: {why}");
            }
        }
    }
    starting::over();
    match done {
        Ok((code, ..)) => code,
        Err(why) => {
            eprintln!("dsl-hostd: {why}");
            waiting.tell(Err(&why));
            ExitCode::FAILURE
        }
    }
}

fn at(path: &Path) -> impl Fn(std::io::Error) -> String + '_ {
    move |why| format!("{}: {why}", path.display())
}

/// What the user's service holds until its very end. The log has all that was said before the next
/// service may start, and before `dsl stop`, which waits for the same, returns.
type UntilEnd = Option<(log::UntilWritten, running::Running)>;

/// How a run of the guest ended.
struct Ended {
    code: ExitCode,
    /// The distributions to start again at once ([`starts_again`]).
    again: Vec<String>,
}

/// Runs DSL. As the user's service it says all to its log, which `held` then has.
fn run(
    arguments: &Arguments,
    waiting: &Arc<Waiting>,
    held: &mut UntilEnd,
) -> Result<(ExitCode, Vec<String>), String> {
    let state = arguments.state.as_path();
    layout::make_folder(state)
        .and_then(|()| channels::make_folders(state))
        .map_err(at(state))?;
    let is_service = arguments.tell.is_some();
    let running = if is_service {
        // The one before may still be shutting its guest down.
        running::Running::wait(state).map_err(at(state))?
    } else {
        running::Running::take(state)
            .map_err(at(state))?
            .ok_or("DSL already runs")?
    };
    let own;
    let running = if is_service {
        let path = layout::log(state);
        let log = log::say_to(&path).map_err(at(&path))?;
        &held.insert((log, running)).1
    } else {
        own = running;
        &own
    };
    let ended = layout::ended(state);
    // In one piece, so that whoever follows the folder hears that DSL starts or ended.
    let say_ended =
        |why: &str| replace_in_new_folder(&ended, why.as_bytes(), "new").map_err(at(&ended));
    say_ended(DIED)?;
    let done = match run_guest(arguments, waiting, running, &say_ended) {
        Ok(done) => done,
        Err(why) => {
            say_ended(&why)?;
            return Err(why);
        }
    };
    // Without a log it is a test's or a developer's, whose input is its life.
    Ok((done.code, if is_service { done.again } else { Vec::new() }))
}

/// Runs the guest from its start to its end. `say_ended` is called with why it ended before any program
/// can hear that it did.
fn run_guest(
    arguments: &Arguments,
    waiting: &Arc<Waiting>,
    running: &running::Running,
    say_ended: &dyn Fn(&str) -> Result<(), String>,
) -> Result<Ended, String> {
    let state = arguments.state.as_path();
    let own = std::env::current_exe().map_err(|e| format!("where this program is: {e}"))?;
    let programs = own.parent().ok_or("this program is in no folder")?;
    let program = programs.join(format!("dsl-kernel{}", std::env::consts::EXE_SUFFIX));
    // The guest may use all the memory the computer has, as the computer's other programs may.
    let memory_mb = Facts
        .physical_memory_kb()
        .ok_or("the computer does not say how much memory it has")?
        >> 10;
    let installed = install::installed_now(state)?;
    let distributions = held::at_start(state, installed.ids());
    let distributions_in = layout::distributions(state);
    layout::make_folder(&distributions_in).map_err(at(&distributions_in))?;

    // What setup could not do for this user as it replaced DSL, or installed it again.
    update::clean(state);
    if let Err(why) = terminal_profiles::follow(state, installed.ids()) {
        eprintln!("dsl-hostd: {why}");
    }

    let first = match &arguments.export {
        Some(_) => Vec::new(),
        None => vec![choosing::named(state, arguments.start.as_deref())?],
    };
    let session = Arc::new(Session::new(installed.ids(), &first));
    let guest = Arc::new(Kernel::default());
    let looking = {
        let guest = Arc::clone(&guest);
        Arc::new(Looking::new(move || guest.let_go()))
    };
    let stop: Arc<dyn Fn() + Send + Sync> = {
        let (session, guest) = (Arc::clone(&session), Arc::clone(&guest));
        Arc::new(move || {
            session.stopping();
            guest.press();
        })
    };
    {
        let (session, stop) = (Arc::clone(&session), Arc::clone(&stop));
        session_end::listen(move || {
            stop();
            session.wait_until_stopped();
        });
    }
    let ports = Arc::new(Ports::new(state, installed.ids()));
    let shells = Arc::new(Shells::new(Arc::clone(&session)));
    let power = Arc::new(Power::new(
        state,
        Arc::clone(&session),
        Arc::clone(&shells),
        Arc::clone(&looking),
        &first,
    ));
    let answers = Arc::new(Answers::default());
    let about = Running {
        distributions: installed.ids(),
        state,
        stop: Arc::clone(&stop),
        session: Arc::clone(&session),
        power: Arc::clone(&power),
        ports: Arc::clone(&ports),
        looking: Arc::clone(&looking),
        answers: Arc::clone(&answers),
    };
    let mut parts = parts::parts();
    let control = Control::listen(state)?;
    shells
        .take(Shells::listen(state)?)
        .map_err(|why| why.to_string())?;
    let given = parts::prepare(&mut parts, &about)?;
    // The user's folders that a part offers are of the same connection as those that come and go.
    let offered = parts::offered(&parts).ok_or("no part of DSL offers folders")?;
    let place = channels::place(state, "admissions");
    let admissions = Admissions::bind(&place).map_err(|why| format!("{place}: {why}"))?;
    let admissions_end = admissions.closer();
    power.hold(Held::new(state, &distributions, offered, admissions));
    let (exports, exports_end) = power.exports().serve(state)?;
    let (limits, limits_end) = limit::serve(state)?;
    let mut links = vec![Control::link(state), Shells::link(state)];
    links.extend(parts::links(&parts));
    links.extend([limits, exports]);
    let container = dsl_host_core::container::name()
        .map_err(|why| format!("this user's container has no name: {why}"))?;
    let plan = kernel::plan(&Start {
        program: &program,
        image: &layout::kernel_image(programs),
        first_files: &layout::first_files(programs),
        container: &container,
        memory_mb,
        report: arguments.report,
        distributions: &distributions,
        distributions_in: &distributions_in,
        admissions: &place,
        links: &links,
        given: &given,
    })
    .map_err(|why| why.to_string())?;

    let answering = Arc::new(Answering::default());
    {
        let (asked, stop) = (Arc::clone(&session), Arc::clone(&stop));
        let (answering, waiting) = (Arc::clone(&answering), Arc::clone(waiting));
        let (powers, kept) = (Arc::clone(&power), state.to_owned());
        let place = channels::place(state, channels::SERVICE);
        let export = arguments.export.clone();
        let taken = Arc::clone(&answers);
        let started = move |how: Result<(), String>| {
            // From here on the parts, the guest and the service all take connections.
            let answer =
                |()| answering.start(&place, &asked, &powers, &kept, &ports, &stop, &taken);
            match how.and_then(answer) {
                Ok(()) => match (export, waiting.take()) {
                    (Some(id), Some(starter)) => write_tarball(powers, id, starter, taken.take()),
                    (_, Some(starter)) => starter.tell(Ok(())),
                    (_, None) => {}
                },
                Err(why) => {
                    eprintln!("dsl-hostd: {why}");
                    waiting.tell(Err(&why));
                    stop();
                }
            }
        };
        control
            .follow(
                Arc::clone(&session),
                Arc::clone(&shells),
                Arc::clone(&power),
                started,
            )
            .map_err(|why| why.to_string())?;
    }

    let mut command = Command::new(&plan.program);
    command
        .args(&plan.arguments)
        .stdin(Stdio::piped())
        .stderr(Stdio::piped());
    let mut kernel = running
        .start(state, &mut command)
        .map_err(|e| format!("starting {}: {e}", plan.program.display()))?;
    if let Some(input) = kernel.stdin.take() {
        guest.runs(input);
    }
    let errors = kernel.stderr.take().map(pass_on);
    for part in &mut parts {
        part.started(&about);
    }
    if arguments.tell.is_none() {
        // The end of this program's input presses the guest's power button.
        let stop = Arc::clone(&stop);
        std::thread::spawn(move || {
            let _ = std::io::stdin().read_to_end(&mut Vec::new());
            stop();
        });
    }
    let status = kernel
        .wait()
        .map_err(|e| format!("waiting for the kernel: {e}"))?;
    for part in &mut parts {
        part.stopped();
    }
    for end in [limits_end, exports_end, admissions_end] {
        end.close();
    }
    let said = errors.and_then(|errors| errors.join().ok());
    let why = why_ended(
        status.code(),
        &running::how_ended(status),
        guest.is_pressed(),
        &said.unwrap_or_default(),
    );
    eprintln!("dsl-hostd: {why}");
    let was_up = session.status().state == SessionState::Active;
    let again = match starts_again(status.code(), was_up) {
        true => session.on(),
        false => Vec::new(),
    };
    let said_why = say_ended(&why);
    session.stopped(&why);
    waiting.tell(Err(&why));
    // A guest that ended before its first program came is known to be gone from here alone.
    power.guest_is_gone();
    shells.guest_is_gone();
    // Nothing that a request waits for comes any more, so each has its answer now. The connections go
    // after that, by which the programs hear that this service is gone.
    answers.end();
    answering.end();
    said_why?;
    let code = match status.code() {
        Some(0) => ExitCode::SUCCESS,
        Some(code) => ExitCode::from(code.clamp(1, 255) as u8),
        None => ExitCode::FAILURE,
    };
    Ok(Ended { code, again })
}

/// Starts DSL again with the distributions `ids`, for nobody who waits.
fn start_again(state: &Path, ids: &[String]) -> Result<(), String> {
    let Some((first, others)) = ids.split_first() else {
        return Ok(());
    };
    starting::ensure(state, None, first)?;
    for id in others {
        opener::start(state, id)?;
    }
    Ok(())
}

/// Has the tarball of the distribution `id` go to whoever started this service, which ends after that
/// unless somebody needs a distribution by then. On a thread of its own: the guest is heard meanwhile.
fn write_tarball(power: Arc<Power>, id: String, starter: Starter, owed: Option<Owed>) {
    let Some(owed) = owed else {
        return;
    };
    let run = move || {
        let ready = |to: &mut dyn Connection, how: Result<(), String>| {
            Starter::say(to, how.as_ref().copied().map_err(String::as_str));
        };
        power.export(&id, starter.connection(), owed, ready);
        power.end_if_unused();
    };
    std::thread::spawn(run);
}

/// Says what the kernel's program says of errors, and gives the last of it at its end.
fn pass_on(errors: ChildStderr) -> JoinHandle<String> {
    std::thread::spawn(move || {
        let (mut errors, mut line, mut last) = (BufReader::new(errors), Vec::new(), String::new());
        while errors.read_until(b'\n', &mut line).unwrap_or(0) != 0 {
            let text = String::from_utf8_lossy(&line).trim_end().to_owned();
            eprintln!("{text}");
            if !text.is_empty() {
                last = text;
            }
            line.clear();
        }
        last
    })
}

/// The thread that answers DSL's other programs.
#[derive(Default)]
struct Answering(Mutex<Option<(Stop, JoinHandle<()>)>>);

impl Answering {
    #[allow(clippy::too_many_arguments)]
    fn start(
        &self,
        place: &str,
        session: &Arc<Session>,
        power: &Arc<Power>,
        state: &Path,
        ports: &Arc<Ports>,
        stop: &Arc<dyn Fn() + Send + Sync>,
        taken: &Arc<Answers>,
    ) -> Result<(), String> {
        let listener = channels::bind(place, Carries::Frames, Caller::User)?;
        let over = Stop::new();
        let ends = over.clone();
        let (session, power) = (Arc::clone(session), Arc::clone(power));
        let state = state.to_owned();
        let (ports, stop, taken) = (Arc::clone(ports), Arc::clone(stop), Arc::clone(taken));
        let serve = move || {
            service::serve(
                listener, &ends, &session, &power, &state, &ports, &stop, &taken,
            );
        };
        let thread = std::thread::Builder::new()
            .name("dsl-service".into())
            .spawn(serve)
            .map_err(|why| why.to_string())?;
        *lock(&self.0) = Some((over, thread));
        Ok(())
    }

    /// Takes no more connections, and leaves the place to the next service.
    fn end(&self) {
        if let Some((over, thread)) = lock(&self.0).take() {
            over.stop();
            let _ = thread.join();
        }
    }
}
