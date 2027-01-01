//! Another process on Linux, by its pidfd, and its memory, by `/proc/<pid>/mem` and
//! `process_vm_writev`.
//!
//! The kernel's process and every guest process are in one container
//! (`dsx/process/contain.linux.rs`): one user namespace, in which both are the same user with no
//! capability over the other; one PID namespace, whose `/proc` is the container's own; one
//! Landlock domain; one seccomp allowlist. The kernel's process started each guest process, so it
//! is that process's parent, and the host lets it reach the memory of its child:
//!
//! - The host checks a process that reads or writes another's memory as it would one that
//!   traces it ("attach" mode): the same user, no capability the other lacks, and the Yama rule
//!   of most distributions, which allows a process only its own descendants. A parent passes all
//!   three. Landlock lets a process reach those in its own domain, which a child is.
//! - Reading goes through the process's `/proc/self/mem`, which it opened itself for reading and handed over
//!   before any code of a guest's ran in it ([`Peer::that_gives`]). To name a memory by the process's number is to
//!   name whatever memory the process has at that moment, and one that is being started has its starter's until
//!   the host has made its own. So nothing is read or written by either way until the process has handed this
//!   one over: it has its own memory then, for good. Landlock shows the
//!   container's `/proc` for reading, and the host lets such a read reach a page whatever the
//!   process's code may do with it (as a debugger reads), which a page the kernel took away to
//!   learn whether it is used needs: that page is there, but the guest's code may not touch it.
//! - Where a page is looked for that may be somewhere else ([`Peer::read_allowed`]), reading goes
//!   through `process_vm_readv`, which the allowlist names as well. It finds nothing where the
//!   process's code may not read, and has the host put nothing there.
//! - Writing goes through `process_vm_writev`, which the container's allowlist names. Landlock
//!   lets nothing in the container write to `/proc`, so a write reaches only what the process's
//!   code may write itself.
//! - Descriptors come from the process with `pidfd_getfd`, which the allowlist names too.
//!
//! The process is named by its pid, which the host gives no other process while the kernel's
//! process, its parent, has not waited for it.

use std::fs::File;
use std::io::{Error, ErrorKind, Result};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::fs::FileExt;
use std::process::Child;
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::{Mutex, OnceLock};

/// Linux has a call for it (`MADV_PAGEOUT`), which moves pages to swap and does nothing on the many
/// computers that have none.
pub(crate) fn put_own_away(_goes_on: &dyn Fn() -> bool) -> Result<(u64, bool)> {
    Err(ErrorKind::Unsupported.into())
}

/// Says the memory that the process handed over, once it did.
pub type Gives = Box<dyn Fn() -> Option<OwnedFd> + Send + Sync>;

pub(crate) struct Peer {
    /// Whose memory is written.
    pid: AtomicI32,
    process: OwnedFd,
    memory: OnceLock<File>,
    /// Until it did, for one that is only being started.
    gives: Mutex<Option<Gives>>,
}

impl Peer {
    pub(crate) fn of(child: &Child) -> Result<Self> {
        Self::numbered(child.id())
    }

    pub(crate) fn that_gives(child: &Child, gives: Gives) -> Result<Self> {
        Self::made(child.id(), Some(gives))
    }

    pub(crate) fn numbered(id: u32) -> Result<Self> {
        let peer = Self::made(id, None)?;
        let memory = File::open(format!("/proc/{id}/mem"))?;
        Ok(Self {
            memory: memory.into(),
            ..peer
        })
    }

    fn made(id: u32, gives: Option<Gives>) -> Result<Self> {
        let pid = id as libc::pid_t;
        // SAFETY: plain values; the call makes a descriptor of the process.
        let process = unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0) };
        if process < 0 {
            return Err(Error::last_os_error());
        }
        // SAFETY: the descriptor was made above and is this value's own.
        let process = unsafe { OwnedFd::from_raw_fd(process as libc::c_int) };
        Ok(Self {
            pid: AtomicI32::new(pid),
            process,
            memory: OnceLock::new(),
            gives: Mutex::new(gives),
        })
    }

    /// The process's own memory. An error while the process has yet to say which that is: nothing of it is
    /// named then, by its number neither.
    fn memory(&self) -> Result<&File> {
        if let Some(memory) = self.memory.get() {
            return Ok(memory);
        }
        // It comes once, so whoever takes it has it be here before another one looks.
        let mut gives = (self.gives.lock()).unwrap_or_else(|held| held.into_inner());
        if let Some(memory) = gives.as_ref().and_then(|gives| gives()) {
            *gives = None;
            return Ok(self.memory.get_or_init(|| memory.into()));
        }
        (self.memory.get()).ok_or_else(|| {
            Error::new(
                ErrorKind::NotConnected,
                "the process has not begun, and has no memory of its own yet",
            )
        })
    }

    pub(crate) fn fetch(&self, handle: usize) -> Result<usize> {
        let handle = libc::c_int::try_from(handle).map_err(|_| ErrorKind::InvalidInput)?;
        // SAFETY: plain values; the call makes a descriptor of this process's own, or fails.
        let made =
            unsafe { libc::syscall(libc::SYS_pidfd_getfd, self.process.as_raw_fd(), handle, 0) };
        if made < 0 {
            return Err(Error::last_os_error());
        }
        Ok(made as usize)
    }

    pub(crate) fn read(&self, address: u64, into: &mut [u8]) -> Result<()> {
        self.memory()?
            .read_exact_at(into, address)
            .map_err(|error| match error.raw_os_error() {
                // The host says so of a page that is not there.
                Some(libc::EIO) => {
                    Error::new(ErrorKind::UnexpectedEof, "part of the memory was not there")
                }
                _ => error,
            })
    }

    pub(crate) fn read_allowed(&self, address: u64, into: &mut [u8]) -> Result<()> {
        self.memory()?;
        let pid = self.pid.load(Ordering::Acquire);
        let mut done = 0;
        while done < into.len() {
            let len = into.len() - done;
            let local = libc::iovec {
                iov_base: into[done..].as_mut_ptr().cast(),
                iov_len: len,
            };
            let remote = libc::iovec {
                iov_base: (address + done as u64) as *mut libc::c_void,
                iov_len: len,
            };
            // SAFETY: the call writes only `into`, and reads the peer's memory.
            match unsafe { libc::process_vm_readv(pid, &local, 1, &remote, 1, 0) } {
                read if read > 0 => done += read as usize,
                0 => return Err(ErrorKind::UnexpectedEof.into()),
                _ => {
                    let error = Error::last_os_error();
                    // One that was killed runs nothing and has no change made, and its memory is
                    // there while the descriptor is.
                    return match error.raw_os_error() {
                        Some(libc::ESRCH) => self.read(address, into),
                        _ => Err(error),
                    };
                }
            }
        }
        Ok(())
    }

    pub(crate) fn fill(&self, at: u64, len: u64) -> Result<()> {
        self.memory()?;
        // A byte of each page, as many as the host takes in one call.
        const MOST: u64 = 512;
        let pid = self.pid.load(Ordering::Acquire);
        let pages = len / crate::PAGE;
        let mut bytes = [0u8; MOST as usize];
        let mut done = 0;
        while done < pages {
            let some = (pages - done).min(MOST);
            let theirs: Vec<libc::iovec> = (done..done + some)
                .map(|page| libc::iovec {
                    iov_base: (at + page * crate::PAGE) as *mut libc::c_void,
                    iov_len: 1,
                })
                .collect();
            let ours = libc::iovec {
                iov_base: bytes.as_mut_ptr().cast(),
                iov_len: some as usize,
            };
            // SAFETY: the call writes only `bytes`, no more than it has, and reads the peer's memory.
            match unsafe { libc::process_vm_readv(pid, &ours, 1, theirs.as_ptr(), some as _, 0) } {
                read if read > 0 => done += read as u64,
                0 => return Err(ErrorKind::UnexpectedEof.into()),
                _ => return Err(Error::last_os_error()),
            }
        }
        Ok(())
    }

    pub(crate) fn first_there(&self, at: u64, len: u64) -> Option<u64> {
        const MOST: usize = 512;
        const THERE: u64 = 0b11 << 62;
        let pid = self.pid.load(Ordering::Acquire);
        let pages = File::open(format!("/proc/{pid}/pagemap")).ok()?;
        let mut entries = [0; MOST * 8];
        let count = ((len / crate::PAGE) as usize).min(MOST);
        let entries = &mut entries[..count * 8];
        pages.read_exact_at(entries, at / crate::PAGE * 8).ok()?;
        let there = |entry: &[u8]| {
            let entry = entry.try_into().map_or(0, u64::from_ne_bytes);
            entry & THERE != 0
        };
        let page = entries.chunks_exact(8).position(there)? as u64;
        Some(at + page * crate::PAGE)
    }

    pub(crate) fn said_of(&self, at: u64, len: u64) -> String {
        let pid = self.pid.load(Ordering::Acquire);
        let fresh = File::open(format!("/proc/{pid}/mem"));
        let pages = File::open(format!("/proc/{pid}/pagemap"));
        let word = |done: Result<()>| match done {
            Ok(()) => "read".to_owned(),
            Err(error) => error.to_string(),
        };
        let mut said = String::new();
        let mut next = at;
        while next < at + len {
            let mut byte = [0];
            let opened = word((self.memory()).and_then(|it| it.read_exact_at(&mut byte, next)));
            let numbered = word(self.read_allowed(next, &mut byte));
            let anew = match &fresh {
                Ok(fresh) => word(fresh.read_exact_at(&mut byte, next)),
                Err(error) => format!("not opened: {error}"),
            };
            // After the reads: one of them may have had the page come.
            let mut entry = [0; 8];
            let entry = (pages.as_ref().ok())
                .and_then(|pages| {
                    pages
                        .read_exact_at(&mut entry, next / crate::PAGE * 8)
                        .ok()?;
                    Some(u64::from_ne_bytes(entry))
                })
                .map_or("not told".to_owned(), |entry| format!("{entry:#x}"));
            said += &format!(
                "at {next:#x} by the memory opened first: {opened}, by the number: {numbered}, by the \
                 memory opened now: {anew}, the host's entry: {entry}; "
            );
            next = next - next % crate::PAGE + crate::PAGE;
        }
        said
    }

    pub(crate) fn goes_on_as(&self, pid: libc::pid_t) {
        self.pid.store(pid, Ordering::Release);
    }

    pub(crate) fn write(&self, address: u64, bytes: &[u8]) -> Result<()> {
        self.memory()?;
        let pid = self.pid.load(Ordering::Acquire);
        let mut done = 0;
        while done < bytes.len() {
            let local = libc::iovec {
                iov_base: bytes[done..].as_ptr().cast_mut().cast(),
                iov_len: bytes.len() - done,
            };
            let remote = libc::iovec {
                iov_base: (address + done as u64) as *mut libc::c_void,
                iov_len: bytes.len() - done,
            };
            // SAFETY: the call reads `bytes` and writes only the peer's memory.
            let written = unsafe { libc::process_vm_writev(pid, &local, 1, &remote, 1, 0) };
            match written {
                written if written < 0 => return Err(Error::last_os_error()),
                0 => {
                    return Err(Error::new(
                        ErrorKind::UnexpectedEof,
                        "part of the memory was not there",
                    ))
                }
                written => done += written as usize,
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::{Command, Stdio};

    /// What the process hands over is its memory from then on, whatever its number names, and it is asked for
    /// that only until it came. Before, nothing is reached.
    #[test]
    fn nfr5_a_process_is_read_by_the_memory_that_it_handed_over() {
        let mut child = (Command::new("/bin/cat").stdin(Stdio::piped()))
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        let (gives, given) = std::sync::mpsc::channel();
        let given = Mutex::new(given);
        let gives_it = Box::new(move || given.lock().unwrap().try_recv().ok());
        let peer = Peer::that_gives(&child, gives_it).unwrap();
        // The other process has nothing there, and this one does: as its number names this one's memory for a
        // moment while it is started.
        let mine = *b"handed over";
        let at = mine.as_ptr() as u64;
        let mut found = [0; 11];
        let refused = peer.read(at, &mut found).unwrap_err();
        assert_eq!(refused.kind(), ErrorKind::NotConnected);
        assert_eq!(found, [0; 11]);
        gives
            .send(File::open("/proc/self/mem").unwrap().into())
            .unwrap();
        for _ in 0..2 {
            let mut found = [0; 11];
            peer.read(at, &mut found).unwrap();
            assert_eq!(found, mine);
        }
        child.kill().unwrap();
        child.wait().unwrap();
    }
}
