//! Hears of the end of a program of the host's, for who would otherwise look again and again whether it runs.
//!
//! The host itself says so, once, and no thread waits for one program alone.

use std::io;

#[cfg(target_os = "linux")]
#[path = "process_end.linux.rs"]
mod host;
#[cfg(target_os = "macos")]
#[path = "process_end.macos.rs"]
mod host;
#[cfg(windows)]
#[path = "process_end.mingw.rs"]
mod host;

/// Follows a program until this is dropped. Do not drop it in what it calls.
pub struct ProcessEnd(#[allow(dead_code)] Option<host::Follows>);

impl ProcessEnd {
    /// Has `ended` called once when the program `process` ends, on a thread of the host's or of the program's
    /// connections, so it does little. One that ended already is said to have at once. A number may be another
    /// program's after its own ended: who has the program as a child holds it until this is made.
    pub fn of(process: u32, ended: impl FnOnce() + Send + 'static) -> io::Result<ProcessEnd> {
        let mut ended = Some(ended);
        let mut once = move || {
            if let Some(ended) = ended.take() {
                ended();
            }
        };
        match host::open(process)? {
            Some(open) => host::follow(open, once).map(Some).map(ProcessEnd),
            None => {
                once();
                Ok(ProcessEnd(None))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::{Child, Command, Stdio};
    use std::sync::mpsc::{channel, RecvTimeoutError};
    use std::time::Duration;

    /// A program that runs until its input ends.
    fn program() -> Child {
        Command::new("sort")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .spawn()
            .unwrap()
    }

    #[test]
    fn nfr3_a_program_that_ends_is_heard_of_once_and_not_before() {
        let mut child = program();
        let (tell, told) = channel();
        let _follows = ProcessEnd::of(child.id(), move || tell.send(()).unwrap()).unwrap();
        let soon = Duration::from_millis(100);
        assert_eq!(told.recv_timeout(soon), Err(RecvTimeoutError::Timeout));
        drop(child.stdin.take());
        told.recv_timeout(Duration::from_secs(60)).unwrap();
        child.wait().unwrap();
        assert!(told.recv_timeout(soon).is_err());
    }

    #[test]
    fn nfr3_a_program_that_ended_before_is_heard_of_at_once_and_one_let_go_of_never() {
        let mut child = program();
        let (tell, told) = channel();
        let let_go = ProcessEnd::of(child.id(), {
            let tell = tell.clone();
            move || tell.send("let go").unwrap()
        });
        drop(let_go.unwrap());
        drop(child.stdin.take());
        // Windows has the program for as long as the child is held, and says of that one that it ended.
        child.wait().unwrap();
        let _follows = ProcessEnd::of(child.id(), move || tell.send("ended").unwrap()).unwrap();
        assert_eq!(told.recv_timeout(Duration::from_secs(60)), Ok("ended"));
        assert!(told.try_recv().is_err());
    }
}
