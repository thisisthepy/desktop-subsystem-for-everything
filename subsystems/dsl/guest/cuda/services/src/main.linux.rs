//! systemd's side of it.

use crate::look::{brings_a_runtime, service_of};
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs;
use std::io::{self, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::path::Path;
use std::process::{Command, ExitCode};

/// Where a user puts services. Those of packages are looked at by nobody: the distribution's own are many
/// and compute nothing, and another's is heard of.
const FOLDERS: [&str; 2] = ["/etc/systemd/system", "/usr/local/lib/systemd/system"];
/// The services that were heard of, each an empty file.
const HEARD: &str = "/var/lib/dsl-cuda/services";
const AUDIT: &str = "/usr/lib/dsl-cuda/audit.so";

/// What the caller is told, in one byte.
const NO_SERVICE: u8 = 0;
/// systemd starts the service again now.
const AGAIN: u8 = 1;
/// The service has it from its next start on.
const NEXT: u8 = 2;

pub fn main() -> ExitCode {
    let arguments: Vec<OsString> = std::env::args_os().skip(1).collect();
    let done = match arguments.as_slice() {
        [heard] if heard == "heard" => hear(),
        [folder, ..] => generate(Path::new(folder), &FOLDERS.map(Path::new), Path::new(HEARD)),
        [] => Err(io::ErrorKind::InvalidInput.into()),
    };
    match done {
        Ok(()) => ExitCode::SUCCESS,
        Err(why) => {
            eprintln!("the CUDA of the host for services: {why}");
            ExitCode::FAILURE
        }
    }
}

fn names(folder: &Path) -> impl Iterator<Item = String> {
    let entries = fs::read_dir(folder).into_iter().flatten().flatten();
    entries.filter_map(|entry| entry.file_name().into_string().ok())
}

/// Writes the variable to `to` for the services in `folders` that bring a runtime, and for those in `heard`.
fn generate(to: &Path, folders: &[&Path], heard: &Path) -> io::Result<()> {
    let mut texts: BTreeMap<String, String> = BTreeMap::new();
    for folder in folders {
        for name in names(folder) {
            let path = folder.join(&name);
            // What was changed of a service is in a folder of its name.
            if let Some(service) = name
                .strip_suffix(".d")
                .filter(|name| name.ends_with(".service"))
            {
                let text = texts.entry(service.to_owned()).or_default();
                for part in names(&path).filter(|part| part.ends_with(".conf")) {
                    *text += &fs::read_to_string(path.join(part)).unwrap_or_default();
                    *text += "\n";
                }
            } else if name.ends_with(".service") {
                // One that is turned off leads to a file with nothing in it.
                let text = fs::read_to_string(path).unwrap_or_default();
                *texts.entry(name).or_default() += &(text + "\n");
            }
        }
    }
    let known: Vec<String> = names(heard).collect();
    for name in &known {
        texts.entry(name.clone()).or_default();
    }
    for (name, text) in &texts {
        // Whoever gave it such a variable means that one.
        if text.contains("LD_AUDIT=") || !(known.contains(name) || brings_a_runtime(text)) {
            continue;
        }
        let folder = to.join(format!("{name}.d"));
        fs::create_dir_all(&folder)?;
        fs::write(
            folder.join("50-dsl-cuda.conf"),
            format!("[Service]\nEnvironment=LD_AUDIT={AUDIT}\n"),
        )?;
    }
    Ok(())
}

/// The process at the other end of the connection `socket`, which stays that one whatever becomes of its
/// number, and the number.
fn caller(socket: i32) -> io::Result<(OwnedFd, i32)> {
    fn option<T>(socket: i32, name: libc::c_int, mut value: T) -> io::Result<T> {
        let mut size = size_of::<T>() as libc::socklen_t;
        // SAFETY: room of the size given.
        let done = unsafe {
            libc::getsockopt(
                socket,
                libc::SOL_SOCKET,
                name,
                (&raw mut value).cast(),
                &mut size,
            )
        };
        if done == 0 {
            Ok(value)
        } else {
            Err(io::Error::last_os_error())
        }
    }
    /// `SO_PEERPIDFD`.
    const PROCESS: libc::c_int = 77;
    let nobody = libc::ucred {
        pid: 0,
        uid: 0,
        gid: 0,
    };
    let process = option(socket, PROCESS, -1)?;
    // SAFETY: a file that the kernel made for this process just now.
    let process = unsafe { OwnedFd::from_raw_fd(process) };
    Ok((process, option(socket, libc::SO_PEERCRED, nobody)?.pid))
}

/// Whether `process` has not ended, so that its number is still its own.
fn is_there(process: &OwnedFd) -> bool {
    let mut asked = libc::pollfd {
        fd: process.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    // SAFETY: one entry, and it does not wait.
    unsafe { libc::poll(&mut asked, 1, 0) == 0 }
}

fn systemctl(arguments: &[&str]) -> io::Result<String> {
    let done = Command::new("systemctl").args(arguments).output()?;
    if !done.status.success() {
        let said = String::from_utf8_lossy(&done.stderr).into_owned();
        return Err(io::Error::other(said));
    }
    Ok(String::from_utf8_lossy(&done.stdout).trim().to_owned())
}

/// Hears a program that brought NVIDIA's runtime. Standard input is the connection.
fn hear() -> io::Result<()> {
    let (process, number) = caller(0)?;
    let groups = fs::read_to_string(format!("/proc/{number}/cgroup"))?;
    let service = service_of(&groups).filter(|_| is_there(&process));
    // SAFETY: standard input is open, and nothing else here has it.
    let mut socket = unsafe { fs::File::from_raw_fd(0) };
    let Some(service) = service else {
        return socket.write_all(&[NO_SERVICE]);
    };
    fs::create_dir_all(HEARD)?;
    let made = fs::File::options()
        .write(true)
        .create_new(true)
        .open(Path::new(HEARD).join(service));
    match made {
        Ok(_) => {}
        // It has the variable since its start, or will. Starting it again would change nothing.
        Err(why) if why.kind() == io::ErrorKind::AlreadyExists => {
            return socket.write_all(&[NEXT]);
        }
        Err(why) => return Err(why),
    }
    systemctl(&["daemon-reload"])?;
    // One that systemd may start again whenever it ends is made for it. Another is its user's to start.
    let restart = systemctl(&["show", "--property=Restart", "--value", "--", service])?;
    if ["", "no"].contains(&restart.as_str()) {
        return socket.write_all(&[NEXT]);
    }
    println!("{service} takes the host's CUDA from now on, and is started again for it");
    socket.write_all(&[AGAIN])?;
    systemctl(&["--no-block", "try-restart", "--", service]).map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lfr8_only_a_service_that_needs_it_is_told_of_the_guests_runtime() {
        let place = std::env::temp_dir().join(format!("dsl-generate-{}", std::process::id()));
        let _ = fs::remove_dir_all(&place);
        let [to, units, heard] = ["to", "units", "heard"].map(|name| place.join(name));
        let at = place.display();
        for (file, text) in [
            ("app/libcudart.so.12", String::new()),
            ("units/gpu.service", format!("ExecStart={at}/app/run")),
            ("units/web.service", "ExecStart=/bin/true".to_owned()),
            // What it needs is only in what the user changed.
            ("units/late.service", "ExecStart=/bin/true".to_owned()),
            (
                "units/late.service.d/a.conf",
                format!("WorkingDirectory={at}/app"),
            ),
            (
                "units/mine.service",
                format!("ExecStart={at}/app/run\nEnvironment=LD_AUDIT=/mine.so"),
            ),
            ("units/gpu.socket", format!("ListenStream={at}/app/run")),
            ("heard/packaged.service", String::new()),
        ] {
            let file = place.join(file);
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            fs::write(file, text).unwrap();
        }
        fs::create_dir_all(&to).unwrap();
        generate(&to, &[&units, &place.join("none")], &heard).unwrap();
        let mut told: Vec<String> = names(&to).collect();
        told.sort();
        let expected = ["gpu.service.d", "late.service.d", "packaged.service.d"];
        assert_eq!(told, expected);
        let text = fs::read_to_string(to.join("gpu.service.d/50-dsl-cuda.conf")).unwrap();
        assert_eq!(
            text,
            "[Service]\nEnvironment=LD_AUDIT=/usr/lib/dsl-cuda/audit.so\n"
        );
        fs::remove_dir_all(place).unwrap();
    }

    #[test]
    fn lfr8_who_calls_is_what_the_kernel_says() {
        let (ours, theirs) = std::os::unix::net::UnixStream::pair().unwrap();
        let (process, number) = caller(ours.as_raw_fd()).unwrap();
        assert_eq!(number, std::process::id() as i32);
        assert!(is_there(&process));
        drop(theirs);
    }
}
