//! A host process that the kernel's process starts for a guest process on macOS.

use crate::kernel::CHANNEL;
use std::ffi::CString;
use std::io::{Error, ErrorKind, Result};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::process::ExitStatusExt;
use std::path::Path;
use std::process::ExitStatus;

/// A process this one started, as [`std::process::Child`] is one.
pub struct Child {
    pid: libc::pid_t,
    /// How it ended, once that was taken in: the host may give its number to another then.
    ended: Option<ExitStatus>,
}

impl From<std::process::Child> for Child {
    /// Whoever has it may no longer wait for it another way. Its pipes are closed.
    fn from(child: std::process::Child) -> Self {
        Self {
            pid: child.id() as libc::pid_t,
            ended: None,
        }
    }
}

impl Child {
    /// Starts `program` with `arguments`, with `input` as its input, the descriptors `handed` at the
    /// fixed numbers from [`CHANNEL`] on, this process's output and errors, and nothing else of this
    /// process.
    pub(crate) fn start(
        program: &Path,
        arguments: &[&str],
        input: RawFd,
        handed: &[RawFd],
    ) -> Result<Self> {
        let pid = start_program(program, arguments, input, handed)?;
        Ok(Self { pid, ended: None })
    }

    /// The host's number of the process.
    pub fn id(&self) -> u32 {
        self.pid as u32
    }

    /// Has the host end it. Nothing is done when its end was taken in.
    pub fn kill(&mut self) -> Result<()> {
        // SAFETY: plain values. The process is this one's child and its end is not taken in, so its
        // number is no other process's.
        if self.ended.is_none() && unsafe { libc::kill(self.pid, libc::SIGKILL) } != 0 {
            return Err(Error::last_os_error());
        }
        Ok(())
    }

    /// Waits until it has ended, takes that in and returns how it ended.
    pub fn wait(&mut self) -> Result<ExitStatus> {
        if let Some(ended) = self.ended {
            return Ok(ended);
        }
        let mut status = 0;
        // SAFETY: a place for the status.
        while unsafe { libc::waitpid(self.pid, &mut status, 0) } != self.pid {
            let error = Error::last_os_error();
            if error.kind() != ErrorKind::Interrupted {
                return Err(error);
            }
        }
        Ok(*self.ended.insert(ExitStatus::from_raw(status)))
    }
}

extern "C" {
    fn posix_spawn_file_actions_addinherit_np(
        actions: *mut libc::posix_spawn_file_actions_t,
        fd: libc::c_int,
    ) -> libc::c_int;
}

/// An error number a call returned, as an error. 0 is none.
fn called(number: libc::c_int) -> Result<()> {
    match number {
        0 => Ok(()),
        number => Err(Error::from_raw_os_error(number)),
    }
}

/// Starts `program` as [`Child::start`] says, and returns its process id.
///
/// The host makes the process at once (`posix_spawn`), and not as a copy of this one that then
/// becomes the program: the kernel's process has a mapping for each piece of its memory, and a
/// copy takes as long as there are pieces.
fn start_program(
    program: &Path,
    words: &[&str],
    input: RawFd,
    handed: &[RawFd],
) -> Result<libc::pid_t> {
    let name = CString::new(program.as_os_str().as_bytes())?;
    // Above every fixed number, so that none is put over another's place before it moved.
    let high = |fd: RawFd| -> Result<OwnedFd> {
        // SAFETY: a plain call on a descriptor of the caller's.
        match unsafe { libc::fcntl(fd, libc::F_DUPFD_CLOEXEC, 64) } {
            -1 => Err(Error::last_os_error()),
            // SAFETY: made just now, and this function's own.
            fd => Ok(unsafe { OwnedFd::from_raw_fd(fd) }),
        }
    };
    let input = high(input)?;
    let handed = handed
        .iter()
        .map(|&fd| high(fd))
        .collect::<Result<Vec<OwnedFd>>>()?;

    /// What the host is to do with the new process, given back when it goes.
    struct Wanted(
        libc::posix_spawn_file_actions_t,
        libc::posix_spawnattr_t,
        libc::sigset_t,
    );
    impl Drop for Wanted {
        fn drop(&mut self) {
            // SAFETY: both were made before the value was.
            unsafe {
                libc::posix_spawn_file_actions_destroy(&mut self.0);
                libc::posix_spawnattr_destroy(&mut self.1);
            }
        }
    }
    let mut wanted = {
        let (mut actions, mut attributes) = (std::ptr::null_mut(), std::ptr::null_mut());
        // SAFETY: each call makes the value it is given.
        unsafe {
            called(libc::posix_spawn_file_actions_init(&mut actions))?;
            if let Err(error) = called(libc::posix_spawnattr_init(&mut attributes)) {
                libc::posix_spawn_file_actions_destroy(&mut actions);
                return Err(error);
            }
        }
        // SAFETY: a set of signals is plain data, set below.
        Wanted(actions, attributes, unsafe { std::mem::zeroed() })
    };
    let Wanted(actions, attributes, signals) = &mut wanted;
    // SAFETY: values made above, and descriptors that stay open until the process is started.
    unsafe {
        called(libc::posix_spawn_file_actions_adddup2(
            actions,
            input.as_raw_fd(),
            0,
        ))?;
        for fd in [1, 2] {
            called(posix_spawn_file_actions_addinherit_np(actions, fd))?;
        }
        for (number, fd) in (CHANNEL..).zip(&handed) {
            called(libc::posix_spawn_file_actions_adddup2(
                actions,
                fd.as_raw_fd(),
                number,
            ))?;
        }
        // The new process has every signal come, and ends on a broken pipe, as any program does.
        libc::sigemptyset(signals);
        called(libc::posix_spawnattr_setsigmask(attributes, signals))?;
        libc::sigaddset(signals, libc::SIGPIPE);
        called(libc::posix_spawnattr_setsigdefault(attributes, signals))?;
        called(libc::posix_spawnattr_setflags(
            attributes,
            (libc::POSIX_SPAWN_CLOEXEC_DEFAULT
                | libc::POSIX_SPAWN_SETSIGMASK
                | libc::POSIX_SPAWN_SETSIGDEF) as libc::c_short,
        ))?;
    }
    let said = environment()?;
    let mut environment: Vec<_> = said.iter().map(|it| it.as_ptr().cast_mut()).collect();
    environment.push(std::ptr::null_mut());
    let words = (words.iter().map(|&word| Ok(CString::new(word)?))).collect::<Result<Vec<_>>>()?;
    let mut arguments = vec![name.as_ptr().cast_mut()];
    arguments.extend(words.iter().map(|word| word.as_ptr().cast_mut()));
    arguments.push(std::ptr::null_mut());
    let mut pid = 0;
    // SAFETY: the name, the arguments and the environment end in zero and live for the call.
    called(unsafe {
        libc::posix_spawn(
            &mut pid,
            name.as_ptr(),
            actions,
            attributes,
            arguments.as_ptr(),
            environment.as_ptr(),
        )
    })?;
    Ok(pid)
}

/// What the new process has in its environment: what this one has, and what the kernel's process
/// gives each guest process ([`crate::crash::for_guests`]).
fn environment() -> Result<Vec<CString>> {
    let given = crate::crash::for_guests();
    let own = std::env::vars_os().filter(|(name, _)| given.is_none_or(|(ours, _)| name != ours));
    own.chain(given.map(|(name, value)| (name.into(), value.into())))
        .map(|(name, value)| {
            Ok(CString::new(
                [name.as_bytes(), value.as_bytes()].join(&b'='),
            )?)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::kernel::pair;
    use std::io::{Read, Write};

    /// A shell reads what to do from its input, so it says what a program is started with.
    #[test]
    fn fr48_a_guest_process_starts_with_what_it_is_handed_and_nothing_else() {
        let (ours, theirs): (Vec<OwnedFd>, Vec<OwnedFd>) = (0..6).map(|_| pair().unwrap()).unzip();
        let handed: Vec<RawFd> = theirs.iter().map(AsRawFd::as_raw_fd).collect();
        let (input, input_theirs) = pair().unwrap();
        // One that this process leaves open to the programs it starts.
        // SAFETY: a plain call on a descriptor of this test's.
        let open = unsafe { libc::fcntl(theirs[0].as_raw_fd(), libc::F_DUPFD, 200) };
        assert!(open >= 200);
        let mut child = Child::start(
            Path::new("/bin/sh"),
            &["-s", "word"],
            input_theirs.as_raw_fd(),
            &handed,
        )
        .unwrap();
        // SAFETY: the descriptor made above.
        unsafe { libc::close(open) };
        drop((theirs, input_theirs));
        let script = format!(
            "for n in 3 4 5 6 7 8; do printf $n >&$n; done\n\
             (: >&{open}) 2>/dev/null && exit 9\n\
             (: >&9) 2>/dev/null && exit 8\n\
             [ \"$1\" = word ] || exit 6\n\
             exit 7\n"
        );
        let mut input = std::fs::File::from(input);
        input.write_all(script.as_bytes()).unwrap();
        drop(input);
        for (number, end) in (CHANNEL..).zip(ours) {
            // Its end closes with the process, so all it wrote is read.
            let mut said = String::new();
            std::fs::File::from(end).read_to_string(&mut said).unwrap();
            assert_eq!(said, number.to_string());
        }
        assert_eq!(child.wait().unwrap().code(), Some(7));
    }
}
