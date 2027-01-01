//! Programs of Windows that a distribution runs, on a host that has them: this program's part of
//! it (`guest/run/` is the rest).
//!
//! The host knows which distribution asks by a key, and only this program has the keys. So it
//! opens each connection itself, says the key on it and hands it to whoever asked at the
//! distribution's own socket. The distribution finds out no key, and has none to give away.

use std::fs::{self, Permissions};
use std::io::{self, Read, Write};
use std::os::fd::{AsFd, AsRawFd};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::Path;
use std::time::Duration;

use dsl_base_protocol::settings::ssh_name;
use dsl_base_protocol::types::{Settings, WindowsPrograms};
use dsl_run::handed;
use dsl_run_protocol::{from, send, LINK, PATHS, SOCKET};
use dsx_transport::host_link;
use dsx_transport::stream::{FramedConnection, StreamSocket};

use crate::sys;

/// The socket of a connection that somebody else goes on with: it stays open for them once this
/// program is done with it.
struct Kept(UnixStream);

impl Read for Kept {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        self.0.read(buffer)
    }
}

impl Write for Kept {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.write(bytes)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.0.flush()
    }
}

impl StreamSocket for Kept {
    fn set_read_timeout(&mut self, timeout: Option<Duration>) -> io::Result<()> {
        self.0.set_read_timeout(timeout)
    }

    fn shutdown(&mut self) {}

    fn try_clone(&self) -> io::Result<Kept> {
        self.0.try_clone().map(Kept)
    }
}

/// Where a distribution has programs that take the place of the host's.
const BEFORE_THE_HOSTS: &str = "/run/dsl/before-the-hosts";

/// `code` in the distribution `id`: the host's VS Code, which opens what it is given over SSH, by the name
/// that DSL gives the distribution there, and so has its terminal and its extensions in the distribution.
///
/// The host's own `code` is a script for Linux too. It has the program read its commands by a variable that
/// goes to a program of Windows only when it is named. Words that this one does not know go on as they are.
fn code(id: &str) -> String {
    format!(
        r#"#!/bin/sh
# DSL writes this file. It opens the host's VS Code in this distribution.
host=vscode-remote://ssh-remote+{}
real=
set -f
IFS=:
for folder in $PATH; do
    if [ "$folder" != {BEFORE_THE_HOSTS} ] && [ -x "$folder/code" ]; then
        real=$folder/code
        break
    fi
done
unset IFS
set +f
if [ -z "$real" ]; then
    echo "code: VS Code is not installed on this computer" >&2
    exit 127
fi
export WSLENV="ELECTRON_RUN_AS_NODE/w${{WSLENV:+:$WSLENV}}"
for word; do
    case $word in
        -n | -r | -w | -g | -a | --new-window | --reuse-window | --wait | --goto | --add) ;;
        -*) exec "$real" "$@" ;;
    esac
done
if [ $# = 0 ]; then
    exec "$real" --remote "${{host#vscode-remote://}}"
fi
left=$#
while [ $left -gt 0 ]; do
    word=$1
    shift
    left=$((left - 1))
    case $word in
        -*) set -- "$@" "$word" ;;
        *)
            whole=$(realpath -ms -- "$word") || exit 1
            kind=--file-uri
            [ -d "$whole" ] && kind=--folder-uri
            whole=$(printf %s "$whole" | sed "s/%/%25/g; s/ /%20/g; s/#/%23/g; s/?/%3F/g")
            set -- "$@" "$kind" "$host$whole"
            ;;
    esac
done
exec "$real" "$@"
"#,
        ssh_name(id)
    )
}

/// What one distribution has for it.
pub struct Programs {
    asks: UnixListener,
    key: Vec<u8>,
}

impl Programs {
    /// Makes it in the distribution whose files are at `root`, and which does not run yet, of what
    /// the host said of it. `settings` are those it runs with.
    pub fn make(
        root: &Path,
        id: &str,
        said: &WindowsPrograms,
        settings: &Settings,
    ) -> io::Result<Programs> {
        let at = |path: &str| root.join(path.trim_start_matches('/'));
        let asks = UnixListener::bind(at(SOCKET))?;
        asks.set_nonblocking(true)?;
        // Every user of the distribution runs them, as in WSL.
        fs::set_permissions(at(SOCKET), Permissions::from_mode(0o666))?;
        let path = match settings.windows_path {
            Some(true) => said.path.as_str(),
            _ => "",
        };
        // What stands before the host's own of that name, and behind the distribution's.
        let path = match path {
            "" => String::new(),
            path => {
                fs::create_dir_all(at(BEFORE_THE_HOSTS))?;
                let editor = at(&format!("{BEFORE_THE_HOSTS}/code"));
                fs::write(&editor, code(id))?;
                fs::set_permissions(editor, Permissions::from_mode(0o755))?;
                format!("{BEFORE_THE_HOSTS}:{path}")
            }
        };
        fs::write(at(PATHS), format!("{path}\n"))?;
        fs::set_permissions(at(PATHS), Permissions::from_mode(0o444))?;
        Ok(Programs {
            asks,
            key: said.key.clone(),
        })
    }

    /// What is waited for until a program asks.
    pub fn fd(&self) -> libc::c_int {
        self.asks.as_raw_fd()
    }

    /// Hands a connection to the program that asked. One that is told nothing gives up.
    pub fn answer(&self) -> io::Result<()> {
        let (to, _) = self.asks.accept()?;
        let link = host_link::link(LINK)?.ok_or(io::ErrorKind::NotFound)?;
        let mut says = FramedConnection::new(Kept(link.try_clone()?.into()));
        send(&mut says, from(&self.key)).map_err(io::Error::other)?;
        handed::give(&to, link.as_fd())
    }
}

/// Has the kernel start `dsl-run` in place of programs of Windows, in every distribution.
pub fn register() {
    let formats = Path::new(dsl_run::FORMATS);
    let quiet = libc::MS_NOSUID | libc::MS_NODEV | libc::MS_NOEXEC;
    let done = sys::mount("binfmt_misc", formats, "binfmt_misc", quiet, "")
        .and_then(|()| dsl_run::register(dsl_run::FIRST));
    if let Err(error) = done {
        eprintln!("dsl-init: no distribution runs programs of Windows: {error}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dsl_run_protocol::{decode, Body};

    #[test]
    fn l_fr18_a_connection_goes_on_after_the_key_was_said_on_it() {
        let (link, host) = UnixStream::pair().unwrap();
        let mut host = host_link::framed(host.into());
        let mut says = FramedConnection::new(Kept(link.try_clone().unwrap()));
        send(&mut says, from(b"key")).unwrap();
        drop(says);
        let Body::From(said) = decode(&host.recv(None).unwrap()).unwrap() else {
            panic!("another message");
        };
        assert_eq!(said.key, b"key");
        host_link::framed(link.into()).send(b"next").unwrap();
        assert_eq!(host.recv(None).unwrap(), b"next");
    }
    #[test]
    fn l_fr18_a_distribution_has_the_hosts_path_unless_that_is_turned_off() {
        let root = std::env::temp_dir().join(format!("dsl-programs-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let said = WindowsPrograms {
            key: b"key".to_vec(),
            path: "/mnt/c/a:/mnt/c/b".into(),
        };
        let hosts = "/run/dsl/before-the-hosts:/mnt/c/a:/mnt/c/b\n";
        for (on, path) in [(true, hosts), (false, "\n")] {
            fs::create_dir_all(root.join("run/dsl")).unwrap();
            let settings = Settings {
                windows_path: Some(on),
                ..Settings::default()
            };
            let programs = Programs::make(&root, "ubuntu", &said, &settings).unwrap();
            assert!(programs.fd() >= 0);
            let at = root.join(PATHS.trim_start_matches('/'));
            assert_eq!(fs::read_to_string(at).unwrap(), path);
            assert_eq!(root.join("run/dsl/before-the-hosts/code").exists(), on);
            fs::remove_dir_all(&root).unwrap();
        }
    }

    #[test]
    fn l_fr23_code_opens_a_folder_of_the_distribution_in_the_hosts_editor() {
        let folder = std::env::temp_dir().join(format!("dsl-code-{}", std::process::id()));
        let _ = fs::remove_dir_all(&folder);
        let (own, hosts) = (folder.join("own"), folder.join("host's bin"));
        for at in [&own, &hosts, &folder.join("a #1%")] {
            fs::create_dir_all(at).unwrap();
        }
        let write = |path: &Path, text: &str| {
            fs::write(path, text).unwrap();
            fs::set_permissions(path, Permissions::from_mode(0o755)).unwrap();
        };
        // The script finds itself by the place that it has in a distribution.
        let place = own.to_str().unwrap();
        let script = code("ubuntu-26.04+gnome").replace(BEFORE_THE_HOSTS, place);
        write(&own.join("code"), &script);
        write(
            &hosts.join("code"),
            "#!/bin/sh\necho \"$WSLENV\"; printf '%s\\n' \"$@\"\n",
        );
        let at = folder.canonicalize().unwrap();
        let run = |words: &[&str], path: String| {
            let done = std::process::Command::new(own.join("code"))
                .args(words)
                .current_dir(&at)
                .env("PATH", path)
                .env("WSLENV", "MINE")
                .output()
                .unwrap();
            let said = String::from_utf8(done.stdout).unwrap();
            let lines = said.lines().map(str::to_owned).collect::<Vec<_>>();
            (done.status.code(), lines)
        };
        let path = || format!("/usr/bin:/bin:{place}:{}", hosts.display());
        let variables = "ELECTRON_RUN_AS_NODE/w:MINE";
        let uri = format!(
            "vscode-remote://ssh-remote+ubuntu-26.04.gnome.dsl{}",
            at.display()
        );
        for (words, passed) in [
            (&["."][..], vec!["--folder-uri".into(), uri.clone()]),
            (
                &["-r", "a #1%", "-g", "new.txt:3"],
                vec![
                    "-r".into(),
                    "--folder-uri".into(),
                    format!("{uri}/a%20%231%25"),
                    "-g".into(),
                    "--file-uri".into(),
                    format!("{uri}/new.txt:3"),
                ],
            ),
            (
                &[],
                vec![
                    "--remote".into(),
                    "ssh-remote+ubuntu-26.04.gnome.dsl".into(),
                ],
            ),
            // What it does not know.
            (&["--list-extensions"], vec!["--list-extensions".into()]),
        ] {
            let (code, said) = run(words, path());
            assert_eq!(code, Some(0), "{words:?}");
            assert_eq!(said[0], variables);
            assert_eq!(said[1..], passed, "{words:?}");
        }
        let without = format!("/usr/bin:/bin:{place}");
        assert_eq!(run(&["."], without), (Some(127), Vec::new()));
        fs::remove_dir_all(&folder).unwrap();
    }
}
