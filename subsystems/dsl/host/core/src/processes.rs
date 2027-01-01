//! Starts the process of a kernel for a distribution that is asked for, and hears its end.
//!
//! What every kernel reaches at this service is made once, before the first one starts. What is one
//! kernel's alone (its first program, sound, shared folders and ports) is made as it starts and goes with
//! it, so a distribution that is off has nothing here.

use std::io::{BufRead, BufReader};
use std::path::PathBuf;
use std::process::{Child, ChildStderr, Command, ExitStatus, Stdio};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::thread::JoinHandle;

use dsx_process::admissions::Admissions;
use dsx_process::ending::starts_again;
use dsx_transport::Closer;

use crate::control::Control;
use crate::held::{self, Held};
use crate::kernel::{self, Start};
use crate::kernels::{Guest, Starts};
use crate::parts::{self, ForKernel, Given, Part};
use crate::power::Power;
use crate::running::{how_ended, Running};
use crate::session::{why_ended, KernelEnd, Session};
use crate::shells::Shells;
use crate::{channels, container, features_heard, install, layout, system_pieces};

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// What the kernels of this service start with.
pub struct Common {
    pub state: PathBuf,
    /// The folder with DSL's programs, its kernel and the guest's first files.
    pub programs: PathBuf,
    /// The memory each guest sees, in MiB.
    pub memory_mb: u64,
    /// Whether each guest says on its console what it starts, for tests.
    pub report: bool,
    /// The places that every kernel reaches.
    pub links: Vec<(String, String)>,
    /// What the parts give every kernel.
    pub given: Given,
    pub session: Arc<Session>,
    pub shells: Arc<Shells>,
}

/// The link by which the distributions say what was installed, and what closes it.
type Features = ((String, String), Closer);

/// Starts each kernel.
pub struct Processes {
    common: Common,
    running: Arc<Running>,
    parts: Mutex<Vec<Box<dyn Part>>>,
    power: Weak<Power>,
    /// From the first kernel on whose system comes in pieces.
    features: Mutex<Option<Features>>,
    /// The code that the last kernel ended with.
    code: Arc<Mutex<Option<i32>>>,
}

impl Starts for Arc<Processes> {
    fn start(&self, guest: &Arc<Guest>) -> Result<(), String> {
        Processes::start(self, guest)
    }
}

impl Processes {
    pub fn new(
        common: Common,
        running: Arc<Running>,
        parts: Vec<Box<dyn Part>>,
        power: &Arc<Power>,
    ) -> Processes {
        Processes {
            common,
            running,
            parts: Mutex::new(parts),
            power: Arc::downgrade(power),
            features: Mutex::default(),
            code: Arc::default(),
        }
    }

    /// The code of the last kernel that ended. `None` when none ran, or a signal ended it.
    pub fn last_code(&self) -> Option<i32> {
        *lock(&self.code)
    }

    /// Every kernel is gone, and none starts any more.
    pub fn end(&self) {
        for part in lock(&self.parts).iter_mut() {
            part.stopped();
        }
        if let Some((_, end)) = lock(&self.features).take() {
            end.close();
        }
    }

    /// The link for the distributions `ids`, when one of them comes in pieces or may.
    fn features(
        &self,
        power: &Arc<Power>,
        ids: &[String],
    ) -> Result<Option<(String, String)>, String> {
        if !system_pieces::may_come(&self.common.state, ids) {
            return Ok(None);
        }
        let mut features = lock(&self.features);
        if features.is_none() {
            *features = Some(features_heard::serve(&self.common.state, power)?);
        }
        Ok(features.as_ref().map(|(link, _)| link.clone()))
    }

    fn start(&self, guest: &Arc<Guest>) -> Result<(), String> {
        let power = self.power.upgrade().ok_or("DSL is shutting down")?;
        let state = self.common.state.as_path();
        let programs = self.common.programs.as_path();
        let installed = install::installed_now(state)?;
        let distributions = held::at_start(state, &guest.kernel, installed.ids());
        let ids: Vec<String> = distributions.iter().map(|one| one.id.clone()).collect();

        // From here on what is made for this kernel goes when `own` does.
        let mut own = parts::for_kernel(&lock(&self.parts), guest)?;
        let control = Control::listen(state, guest.number)?;
        own.at_end.close(control.closer());
        let place = channels::place(state, &format!("{}-admissions", guest.number));
        let admissions = Admissions::bind(&place).map_err(|why| format!("{place}: {why}"))?;
        own.at_end.close(admissions.closer());
        // The user's folders that a part offers are of the same connection as those that come and go.
        let offered = own.offered.take().ok_or("no part of DSL offers folders")?;
        let first = guest.first();
        guest.hold(Held::new(
            power.pieces(),
            &distributions,
            &first,
            offered,
            admissions,
        ));

        let mut links = vec![control.link()];
        links.append(&mut own.links);
        links.extend_from_slice(&self.common.links);
        links.extend(self.features(&power, &ids)?);
        let mut given = self.common.given.clone();
        given.add(std::mem::take(&mut own.given));
        let container =
            container::name().map_err(|why| format!("this user's container has no name: {why}"))?;
        let program = programs.join(format!("dsl-kernel{}", std::env::consts::EXE_SUFFIX));
        let plan = kernel::plan(&Start {
            program: &program,
            image: &layout::kernel_image(programs),
            first_files: &layout::first_files(programs),
            container: &container,
            memory_mb: self.common.memory_mb,
            report: self.common.report,
            distributions: &distributions,
            distributions_in: &layout::distributions(state),
            admissions: &place,
            links: &links,
            given: &given,
        })
        .map_err(|why| why.to_string())?;
        control
            .follow(
                Arc::clone(guest),
                Arc::clone(&self.common.session),
                Arc::clone(&self.common.shells),
                Arc::clone(&power),
            )
            .map_err(|why| why.to_string())?;

        let mut command = Command::new(&plan.program);
        command
            .args(&plan.arguments)
            .stdin(Stdio::piped())
            .stderr(Stdio::piped());
        let mut process = self
            .running
            .start(state, &mut command)
            .map_err(|why| format!("starting {}: {why}", plan.program.display()))?;
        if let Some(input) = process.stdin.take() {
            guest.orders.runs(input);
        }
        let ends = Ends {
            guest: Arc::clone(guest),
            session: Arc::clone(&self.common.session),
            power,
            running: Arc::clone(&self.running),
            code: Arc::clone(&self.code),
            state: state.to_owned(),
        };
        std::thread::spawn(move || ends.wait(process, own));
        Ok(())
    }
}

/// Who hears the end of a kernel's process.
struct Ends {
    guest: Arc<Guest>,
    session: Arc<Session>,
    power: Arc<Power>,
    running: Arc<Running>,
    code: Arc<Mutex<Option<i32>>>,
    state: PathBuf,
}

impl Ends {
    fn wait(self, mut process: Child, own: ForKernel) {
        let errors = process.stderr.take().map(pass_on);
        let ended = process.wait();
        self.running.ended(&self.state, process.id());
        // Its places are closed before the next kernel of the distribution can start.
        drop(own);
        let said = errors.and_then(|errors| errors.join().ok());
        let end = self.end(ended, &said.unwrap_or_default());
        eprintln!("dsl-hostd: {}: {}", self.guest.kernel, end.why);
        self.power.kernel_is_gone(&self.guest, &end);
    }

    fn end(&self, ended: std::io::Result<ExitStatus>, said: &str) -> KernelEnd {
        let pressed = self.guest.orders.is_pressed();
        let refused = self.guest.refused();
        let status = match ended {
            Ok(status) => status,
            Err(why) => {
                return KernelEnd {
                    why: format!("waiting for the kernel: {why}"),
                    failed: true,
                    again: false,
                }
            }
        };
        *lock(&self.code) = status.code();
        // Whatever still ran on it then did not end as it was asked to.
        let failed = !pressed || refused.is_some();
        let why = || why_ended(status.code(), &how_ended(status), pressed, said);
        KernelEnd {
            why: refused.unwrap_or_else(why),
            failed,
            again: starts_again(status.code(), self.session.is_up(&self.guest.kernel)),
        }
    }
}

/// Says what a kernel's program says of errors, and gives the last of it at its end.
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
