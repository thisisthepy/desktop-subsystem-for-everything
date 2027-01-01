// SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0
//! The place where a program of the host answers the guest: what `dsx-process-kernel` is given
//! with `--link <name>=<place>`, a named pipe on Windows and a Unix socket elsewhere.
//!
//! Only the user's own programs reach it, and those of the one container it names: the guest's
//! kernel runs in one, where being the user's is not enough. Another program of the user can also
//! connect ([`connect`]), as an entry of the start menu does to ask for an app.
//!
//! A program that opens the files of the host's folders for the kernel answers at such a place
//! too: its connections carry open files ([`LinkListener::accept_passing`], [`connect_passing`]).
//! Nothing here waits on a timer: an accept sleeps until a connection comes or the listener's
//! closer is used.

#[cfg(windows)]
#[path = "link_listener.mingw.rs"]
mod host;
#[cfg(not(windows))]
#[path = "link_listener.posix.rs"]
mod host;

pub use dsx_kernel::links::Keeper;
#[cfg(not(windows))]
pub use host::peer_process;
#[cfg(unix)]
pub use host::take_memory;
#[cfg(windows)]
pub use host::{accept_any, connect_to, give_to, handed};
pub use host::{connect, connect_passing, LinkListener};

/// What a connection to the place carries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Carries {
    /// The protocols' messages, each in a frame.
    Frames,
    /// Bytes as they come, for a program that has a protocol of its own.
    Bytes,
}

#[cfg(test)]
mod tests {
    use super::*;
    use dsx_transport::{Listener, TransportError};

    fn place(what: &str) -> String {
        let id = std::process::id();
        if cfg!(windows) {
            format!(r"\\.\pipe\dsx-link-test-{what}-{id}")
        } else {
            std::env::temp_dir()
                .join(format!("dsx-link-{what}-{id}"))
                .display()
                .to_string()
        }
    }

    #[test]
    fn x_fr7_the_users_program_reaches_the_place_and_frames_go_both_ways() {
        let place = place("frames");
        let mut listener = LinkListener::bind(&place, Carries::Frames, None).unwrap();
        for _ in 0..2 {
            let mut ours = connect(&place).unwrap();
            let mut theirs = listener.accept(None).unwrap();
            ours.send(b"open").unwrap();
            assert_eq!(theirs.recv(None).unwrap(), b"open");
            theirs.send(b"opened").unwrap();
            assert_eq!(ours.recv(None).unwrap(), b"opened");
            drop(ours);
            assert_eq!(theirs.recv(None), Err(TransportError::Closed));
        }
    }

    #[test]
    fn x_fr7_a_place_has_one_listener_and_its_closer_ends_the_wait() {
        let place = place("one");
        let mut listener = LinkListener::bind(&place, Carries::Frames, None).unwrap();
        assert!(LinkListener::bind(&place, Carries::Frames, None).is_err());
        let closer = listener.closer();
        // Where the place is a socket, the second listener connected to see whether a program
        // listens there, so that connection can come before the closing.
        let waiting = std::thread::spawn(move || loop {
            if let Err(ended) = listener.accept(None) {
                return ended;
            }
        });
        closer.close();
        assert_eq!(waiting.join().unwrap(), TransportError::Closed);
    }
}
