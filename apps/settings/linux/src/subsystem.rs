//! The programs of the subsystems, which list their installed systems and change them.

use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{ChildStdin, Command, Stdio};
use std::sync::{Arc, Mutex};

/// A kind of system that DSX runs, any number of which may be installed. A kind that is added is
/// one more entry of [`KINDS`].
#[derive(Debug, PartialEq, Eq)]
pub struct Kind {
    pub tag: &'static str,
    pub program: &'static str,
}

pub static KINDS: [Kind; 1] = [Kind {
    tag: "dsl",
    program: "dsl",
}];

/// A kind of system whose programs have an installer of their own and that has no settings yet: what is there
/// starts its kernel and no more.
#[derive(Debug, PartialEq, Eq)]
pub struct KernelKind {
    pub tag: &'static str,
    pub name: &'static str,
    /// Where its package has the program that starts the kernel.
    pub program: &'static str,
    /// The processor there is a package for; none without one.
    pub processor: Option<&'static str>,
}

pub static KERNELS: [KernelKind; 2] = [
    KernelKind {
        tag: "dsw",
        name: "DSW",
        program: "/usr/lib/dsw/bin/dsw-kernel",
        processor: None,
    },
    KernelKind {
        tag: "dsg",
        name: "DSG",
        program: "/usr/lib/dsg/bin/dsg-kernel",
        processor: Some("x86_64"),
    },
];

/// Where the project has the installers.
pub const RELEASES: &str =
    "https://github.com/thisisthepy/desktop-subsystem-for-everything/releases";

impl KernelKind {
    /// Whether there is an installer for a computer with this processor.
    pub fn is_offered(&self, processor: &str) -> bool {
        self.processor == Some(processor)
    }

    pub fn is_installed(&self) -> bool {
        Path::new(self.program).is_file()
    }
}

/// A subsystem's program, installed beside this app.
#[derive(Debug, Clone)]
pub struct Program {
    path: PathBuf,
    /// The folder of another state than the user's own.
    state: Option<String>,
}

impl Program {
    pub fn new(folder: &Path, kind: &Kind, state: Option<String>) -> Program {
        Program {
            path: folder.join(kind.program),
            state,
        }
    }

    fn command(&self) -> Command {
        let mut command = Command::new(&self.path);
        if let Some(state) = &self.state {
            command.args(["--state", state]);
        }
        command
    }

    fn failed(&self, why: std::io::Error) -> String {
        format!("{}: {why}", self.path.display())
    }

    /// Has it do something, and gives what it printed once it did. An error is what it said.
    pub fn run(&self, words: &[String]) -> Result<String, String> {
        self.run_with(words, None)
    }

    /// The same, with a line that nobody else may see, such as a password: the words a program is started with
    /// can be read by every other one.
    pub fn run_with(&self, words: &[String], line: Option<&str>) -> Result<String, String> {
        let mut child = self
            .command()
            .args(words)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|why| self.failed(why))?;
        if let (Some(mut input), Some(line)) = (child.stdin.take(), line) {
            // One that ended before it read the line says why.
            let _ = input.write_all(format!("{line}\n").as_bytes());
        }
        let output = child.wait_with_output().map_err(|why| self.failed(why))?;
        if output.status.success() {
            return Ok(String::from_utf8_lossy(&output.stdout).into_owned());
        }
        Err(String::from_utf8_lossy(&output.stderr).trim().to_owned())
    }

    /// Has it do something that takes a while, hands `told` each line it prints of how far that is, and gives
    /// why it was not done. `stop` stops it.
    pub fn work(&self, words: &[String], stop: &Stop, told: impl Fn(String)) -> Result<(), String> {
        let mut child = self
            .command()
            .args(words)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|why| self.failed(why))?;
        stop.holds(child.stdin.take());
        let output = child.stdout.take().map(BufReader::new);
        for line in output.into_iter().flat_map(|output| output.lines()) {
            match line {
                Ok(line) => told(line),
                Err(_) => break,
            }
        }
        let mut said = String::new();
        if let Some(mut error) = child.stderr.take() {
            let _ = error.read_to_string(&mut said);
        }
        let ended = child.wait().map_err(|why| self.failed(why))?;
        match ended.success() {
            true => Ok(()),
            false => Err(said.trim().to_owned()),
        }
    }

    /// Hands `told` each line it prints of what it has, now and at each change, on a thread of its
    /// own, and `None` when it ended.
    pub fn follow(
        &self,
        told: impl Fn(Option<String>) + Send + 'static,
    ) -> Result<Following, String> {
        let mut child = self
            .command()
            .args(["settings", "--json", "--watch"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|why| self.failed(why))?;
        let input = child.stdin.take();
        let output = child.stdout.take();
        std::thread::spawn(move || {
            let lines = output.map(|output| BufReader::new(output).lines());
            for line in lines.into_iter().flatten().map_while(Result::ok) {
                told(Some(line));
            }
            let _ = child.wait();
            told(None);
        });
        Ok(Following { _input: input })
    }
}

/// Stops what a program is doing: it goes on until its input ends, and so also when this app is gone however
/// that ended.
#[derive(Clone, Default)]
pub struct Stop(Arc<Mutex<Stopping>>);

#[derive(Default)]
struct Stopping {
    input: Option<ChildStdin>,
    asked: bool,
}

impl Stop {
    fn now(&self) -> std::sync::MutexGuard<'_, Stopping> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn holds(&self, input: Option<ChildStdin>) {
        let mut now = self.now();
        // It may have been asked before the program was there.
        now.input = input.filter(|_| !now.asked);
    }

    pub fn stop(&self) {
        let mut now = self.now();
        now.asked = true;
        now.input = None;
    }

    pub fn is_asked(&self) -> bool {
        self.now().asked
    }
}

/// The program goes on until its input ends: when this is dropped, or this app is gone however
/// that ended.
pub struct Following {
    _input: Option<ChildStdin>,
}
