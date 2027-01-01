//! Linux, as a guest: what a program that shows windows or plays sound says to the core's kernel of the
//! processes these are of, for the host to give them their priority (`mm/state_said.c` in the kernel's
//! `arch/hosted`). A guest whose own manager rates its processes needs none of this.

use std::fs::{File, OpenOptions};
use std::io::{self, Write};

/// The kernel's device, which only root opens. Whoever opened it may go on as a user, and speaks of that
/// user's processes then.
const DEVICE: &str = "/dev/dsx-state";

/// What is said of a process.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Said {
    /// The user sees none of its windows.
    Away,
    /// Not so any more.
    Shown,
    /// A sound of it plays, or of process 0 one of nobody knows whom. The kernel spares all of the app
    /// that the process is of.
    Heard,
}

impl Said {
    fn line(self, process: u32) -> String {
        let word = match self {
            Said::Away => "away",
            Said::Shown => "shown",
            Said::Heard => "heard",
        };
        format!("{word} {process}\n")
    }
}

/// An open way to the kernel. What was said over it holds until it is taken back, or this is dropped.
pub struct States(File);

impl States {
    /// `None` on a kernel that does not listen.
    pub fn open() -> io::Result<Option<States>> {
        match OpenOptions::new().write(true).open(DEVICE) {
            Ok(file) => Ok(Some(States(file))),
            Err(why) if why.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(why) => Err(why),
        }
    }

    /// Says it of `process`, by this program's number for it. One that is gone needs nothing said.
    pub fn say(&self, said: Said, process: u32) -> io::Result<()> {
        let line = said.line(process);
        match (&self.0).write_all(line.as_bytes()) {
            Err(why) if why.raw_os_error() == Some(libc::ESRCH) => Ok(()),
            done => done,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn x_fr17_the_kernel_is_told_in_the_words_it_knows() {
        let words = [Said::Away, Said::Shown, Said::Heard];
        let lines = words.map(|said| said.line(42));
        assert_eq!(lines, ["away 42\n", "shown 42\n", "heard 42\n"]);
        let source = include_str!("../kernel/linux/arch/hosted/mm/state_said.c");
        for line in lines {
            let word = line.split(' ').next().unwrap();
            assert!(
                source.contains(&format!("strcmp(word, \"{word}\")")),
                "{word}"
            );
        }
        assert!(source.contains("\"dsx-state\"") && DEVICE == "/dev/dsx-state");
    }
}
