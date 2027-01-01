//! The pipes names and proxies go over on macOS: two of the host's, each of which goes one way. The
//! kernel's process keeps one end of each, and who answers is given the others over its line.
//!
//! Not a pair of connected sockets: whoever has one end of those may send descriptors over it, and
//! macOS opens them in the process that reads, whatever call it reads with. A pipe carries bytes
//! alone.

/// The host's resolver, which the guest's names are asked of.
pub(crate) use dsx_names::host::SystemResolver as Resolver;
use std::fs::File;
use std::io::{Error, Read, Result, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};

/// macOS's `fcntl` command that has a write to a descriptor raise no `SIGPIPE`
/// (`<sys/fcntl.h>`).
const F_SETNOSIGPIPE: libc::c_int = 73;

/// One side of two pipes, one to read from and one to write to.
pub(crate) struct Ends {
    reads: File,
    writes: File,
}

impl Ends {
    pub(crate) fn new(reads: OwnedFd, writes: OwnedFd) -> Self {
        Self {
            reads: reads.into(),
            writes: writes.into(),
        }
    }

    /// The descriptors, in the order [`Ends::new`] takes them.
    pub(crate) fn numbers(&self) -> [RawFd; 2] {
        [self.reads.as_raw_fd(), self.writes.as_raw_fd()]
    }

    /// The descriptors, in the order [`Ends::new`] takes them.
    pub(crate) fn into_parts(self) -> (OwnedFd, OwnedFd) {
        (self.reads.into(), self.writes.into())
    }
}

impl Read for Ends {
    fn read(&mut self, into: &mut [u8]) -> Result<usize> {
        self.reads.read(into)
    }
}

impl Write for Ends {
    fn write(&mut self, from: &[u8]) -> Result<usize> {
        self.writes.write(from)
    }

    fn flush(&mut self) -> Result<()> {
        self.writes.flush()
    }
}

/// Both sides of two pipes that nobody else has. The kernel's side, the first, is read and written
/// while others are.
pub(crate) fn pair() -> Result<(Ends, Ends)> {
    let (ours_reads, theirs_writes) = one_way()?;
    let (theirs_reads, ours_writes) = one_way()?;
    Ok((
        Ends::new(ours_reads, ours_writes),
        Ends::new(theirs_reads, theirs_writes),
    ))
}

/// The end of a new pipe that is read from, and the one that is written to.
pub(crate) fn one_way() -> Result<(OwnedFd, OwnedFd)> {
    let mut ends = [0; 2];
    // SAFETY: `ends` has room for the two descriptors.
    if unsafe { libc::pipe(ends.as_mut_ptr()) } != 0 {
        return Err(Error::last_os_error());
    }
    // SAFETY: made just now, and this function's own.
    let ends = unsafe { (OwnedFd::from_raw_fd(ends[0]), OwnedFd::from_raw_fd(ends[1])) };
    // The host makes no pipe that a started program does not get: each end is kept from them.
    for end in [&ends.0, &ends.1] {
        // SAFETY: a descriptor of this function's own.
        if unsafe { libc::fcntl(end.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC) } != 0 {
            return Err(Error::last_os_error());
        }
    }
    // A write once nobody reads any more fails, and does not end the process.
    // SAFETY: as above.
    if unsafe { libc::fcntl(ends.1.as_raw_fd(), F_SETNOSIGPIPE, 1) } != 0 {
        return Err(Error::last_os_error());
    }
    Ok(ends)
}
