//! All that only an ARM64 computer with a hypervisor can show of the kernel's code in its programs'
//! compartments, in one run: a PC with Windows on ARM64, or a Mac with Apple silicon. The hosted runners for
//! ARM64 have no hypervisor, so no run of theirs shows it.
//!
//!   on_device
//!
//! It runs what is beside it, as the "Core kernel test" puts it together: `door` (the tests of
//! `dsx/syscall/tests/inside_aarch64.rs`), `dsx-process-kernel` and `dsx-process-host` with the feature
//! settle-dump, and the kernel (`vmlinux`, `first.cpio`). Every step runs, also after one that failed.
//!
//! It needs no rights, no toolchain and no network. It installs nothing, sets nothing, and leaves nothing
//! running: what it writes is the folder `said` beside it, with all that each step said.
//!
//! It ends with 0 when every step passed, 1 when one did not, and 3 when this computer makes no
//! compartments, so that nothing was tried.

fn main() {
    std::process::exit(run::all())
}

#[cfg(not(all(target_arch = "aarch64", any(windows, target_os = "macos"))))]
mod run {
    pub fn all() -> i32 {
        eprintln!("this is for an ARM64 computer with Windows or macOS");
        3
    }
}

#[cfg(all(target_arch = "aarch64", any(windows, target_os = "macos")))]
mod run {
    use std::io::{Read, Result, Write};
    use std::path::Path;
    use std::process::{Command, Stdio};
    use std::sync::mpsc;
    use std::time::Duration;

    /// How long a step may take. Each takes seconds.
    const MOST: Duration = Duration::from_secs(300);

    /// What a step runs, and whether what it said is what it is to say.
    type Runs = fn(&Path) -> Command;
    type Passed = fn(&str) -> bool;

    pub fn all() -> i32 {
        if !dsx_syscall::Compartment::available() {
            println!(
                "nothing was tried: this computer's hypervisor makes no compartments for this program.\n\
                 On Windows the optional feature \"Windows Hypervisor Platform\" has to be on already. On a \
                 Mac the program has to keep the signature it came with."
            );
            return 3;
        }
        let here = std::env::current_exe().ok();
        let Some(here) = here.as_deref().and_then(Path::parent) else {
            eprintln!("this program does not know where it is");
            return 1;
        };
        let steps: [(&str, Runs, Passed); 3] = [
            ("door", door, |_| true),
            (
                "apart",
                |here| kernel(here, "apart"),
                |said| said.contains("apart: no program's code reached the kernel's memory"),
            ),
            ("children", |here| kernel(here, "children"), children),
        ];
        let mut failed = Vec::new();
        for (name, command, passed) in steps {
            let ended = step(here, name, command(here));
            let right = match &ended {
                Ok((true, said)) => {
                    passed(said) && !said.contains("hosted: a processor stands still:")
                }
                _ => false,
            };
            println!("{name}: {}", if right { "passed" } else { "FAILED" });
            match &ended {
                Ok((_, said)) if !right => {
                    let lines: Vec<&str> = said.lines().collect();
                    for line in &lines[lines.len().saturating_sub(25)..] {
                        println!("    {line}");
                    }
                }
                Ok((_, said)) => {
                    for line in said.lines().filter(|line| line.starts_with("counter:")) {
                        println!("    {line}");
                    }
                }
                Err(why) => println!("    {why}"),
            }
            if !right {
                failed.push(name);
            }
        }
        println!(
            "all that each step said is in {}",
            here.join("said").display()
        );
        match failed.is_empty() {
            true => {
                println!("the kernel's code runs in the compartments of this computer");
                0
            }
            false => {
                println!("failed: {}", failed.join(", "));
                1
            }
        }
    }

    fn program(here: &Path, name: &str) -> Command {
        Command::new(here.join(format!("{name}{}", std::env::consts::EXE_SUFFIX)))
    }

    fn door(here: &Path) -> Command {
        let mut command = program(here, "door");
        command.args(["--nocapture", "--test-threads=1"]);
        command
    }

    /// The kernel with the program `first` of its first files.
    fn kernel(here: &Path, first: &str) -> Command {
        let mut command = program(here, "dsx-process-kernel");
        command
            .env_remove("DSX_PROCESS_AHEAD")
            .args(["--orders", "--memory", "96", "--first-files"])
            .arg(here.join("first.cpio"))
            .arg(here.join("vmlinux"))
            .arg(format!("rdinit=/{first}"));
        command
    }

    fn children(said: &str) -> bool {
        let count = |what: &str| {
            (said.lines())
                .filter(|line| line.contains("process ahead ") && line.contains(what))
                .count()
        };
        let (kept, used) = (count(": empty after"), count(": used after"));
        // Only Windows gives the process of a child that ended to the next one.
        let taken_over = !cfg!(windows) || ((18..=30).contains(&kept) && used >= 18);
        taken_over
            && said.contains("children: a program ran itself again and again")
            && said.contains("children: each child had only what was its own")
    }

    fn no_output() -> std::io::Error {
        std::io::Error::other("the program's output is not there")
    }

    /// Has `over` told all that `says` said, once that is over.
    fn hear(mut says: impl Read + Send + 'static, over: mpsc::Sender<Vec<u8>>) {
        std::thread::spawn(move || {
            let mut said = Vec::new();
            // What came before an error is said all the same.
            let _ = says.read_to_end(&mut said);
            let _ = over.send(said);
        });
    }

    /// Runs `command` to its end, or for [`MOST`]: whether it ended by itself and well, and all it said.
    fn step(here: &Path, name: &str, mut command: Command) -> Result<(bool, String)> {
        let mut child = command
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        // The end of what is said comes with the last program that has an end of it.
        let (over, ended) = mpsc::channel();
        let out = child.stdout.take().ok_or_else(no_output)?;
        let errors = child.stderr.take().ok_or_else(no_output)?;
        hear(out, over.clone());
        hear(errors, over);
        let mut said = Vec::new();
        let mut in_time = true;
        for _ in 0..2 {
            let heard = match ended.recv_timeout(if in_time { MOST } else { Duration::MAX }) {
                Ok(heard) => heard,
                Err(_) => {
                    in_time = false;
                    // The guest's processes end with the kernel's.
                    child.kill()?;
                    ended.recv().map_err(std::io::Error::other)?
                }
            };
            said.extend(heard);
        }
        let status = child.wait()?;
        let folder = here.join("said");
        std::fs::create_dir_all(&folder)?;
        let mut file = std::fs::File::create(folder.join(format!("{name}.txt")))?;
        file.write_all(&said)?;
        writeln!(file, "== ended with {status}, in its time: {in_time}")?;
        let said = String::from_utf8_lossy(&said).into_owned();
        Ok((in_time && status.success(), said))
    }
}
