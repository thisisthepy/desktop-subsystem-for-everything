//! The program that answers for a guest process, on Linux: its line of questions is one of a pair of
//! connected Unix sockets, which is its input. Each question is a byte that comes with the end of its
//! pipe, and the program says over the same socket that it has answered everything.
//!
//! What keeps the guest's code from it is the seccomp filter of the guest's threads. No call that reaches
//! another process is on its list (`ptrace`, `kill`, `tkill`, `tgkill`, `process_vm_readv`,
//! `process_vm_writev`, `pidfd_getfd`, the opening of `/proc/<pid>/mem`), wherever in the process it is
//! made from: it goes to the guest's kernel, which knows no such process ([`dsx_syscall::pass`]). The
//! two threads of a guest process that may do more run none of the guest's code ([`crate::errands`]).

use super::{locked, takes_no_more, Question, ANSWERS};
use crate::above::Above;
use crate::handover;
use crate::names;
use crate::priority::Level;
use dsx_kernel::links::{hear, Fetch, Fetched, Hearing, PipeEnd};
use dsx_syscall::pass::{self, arch_word, bpf, Instruction, Processor, VERDICT_ALLOW};
use std::ffi::c_long;
use std::fs::File;
use std::io::{BufRead, Error, ErrorKind, Result};
use std::os::fd::{AsRawFd, FromRawFd, IntoRawFd, OwnedFd, RawFd};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

/// What gives the socket of a way that was found: the run that has it.
pub(super) type Given = Arc<Held>;

/// One run of the program.
pub(super) struct Run {
    held: Arc<Held>,
    _end: Hearing,
    _idle: Hearing,
}

pub(super) struct Held {
    child: Mutex<Child>,
    /// Its line, and the process itself, until it ended.
    open: Mutex<Option<Ends>>,
}

struct Ends {
    line: OwnedFd,
    process: OwnedFd,
    /// Nothing more goes over the line.
    over: bool,
}

/// `pipe`, for the guest's connections, which close it.
pub(super) fn end_of(pipe: OwnedFd) -> PipeEnd {
    (pipe.into_raw_fd() as usize).into()
}

/// What has the socket that a program told of be the kernel's ([`handle`]).
pub(super) fn fetch(given: Given) -> Fetch {
    Box::new(move |handle| given.fetch(handle).map(Fetched::Own))
}

impl Run {
    pub(super) fn start(
        program: &Path,
        _above: Option<&Above>,
        stays: Arc<AtomicBool>,
    ) -> Result<Self> {
        let (line, theirs) = names::pair()?;
        // Nothing happens between the fork and the program, so the host makes no copy of this
        // process's map for it.
        let mut child = Command::new(program)
            .arg(ANSWERS)
            .stdin(Stdio::from(theirs))
            .spawn()?;
        let known = process_of(&child).and_then(|process| {
            let others = (process.try_clone()?, line.try_clone()?);
            Ok((process, others))
        });
        let (process, (watched, says)) = match known {
            Ok(known) => known,
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(error);
            }
        };
        let held = Arc::new(Held {
            child: Mutex::new(child),
            open: Mutex::new(Some(Ends {
                line,
                process,
                over: false,
            })),
        });
        let (ended, idle) = (held.clone(), Arc::downgrade(&held));
        let end = hear(watched, move |_| {
            *locked(&ended.open) = None;
            // The host keeps an ended process until its maker looked.
            let mut child = locked(&ended.child);
            if let Ok(Some(status)) = child.try_wait() {
                if !status.success() {
                    eprintln!(
                        "the process {} that asked names for a guest process ended: {status}",
                        child.id()
                    );
                }
            }
            false
        });
        let heard = end.and_then(|end| {
            let idle = hear(says, move |line| {
                let Some(held) = idle.upgrade() else {
                    return false;
                };
                let mut said = [0u8; 16];
                // SAFETY: the room is this frame's, and the socket has no call of it wait.
                let came = unsafe { libc::read(line, said.as_mut_ptr().cast(), said.len()) };
                if came > 0 && !stays.load(Ordering::SeqCst) {
                    held.take_no_more();
                }
                came > 0 || (came < 0 && Error::last_os_error().kind() == ErrorKind::WouldBlock)
            })?;
            Ok((end, idle))
        });
        match heard {
            Ok((end, idle)) => Ok(Self {
                held,
                _end: end,
                _idle: idle,
            }),
            Err(error) => {
                held.end();
                Err(error)
            }
        }
    }

    pub(super) fn give(&self, question: Question, pipe: &OwnedFd) -> Result<Given> {
        let open = locked(&self.held.open);
        let ends = open.as_ref().filter(|ends| !ends.over);
        let line = &ends.ok_or_else(takes_no_more)?.line;
        let sent = handover::send(line, &[question as u8], Some(pipe.as_raw_fd()));
        sent.map_err(|error| match error.raw_os_error() {
            // More descriptors are on their way than the host lets the user have.
            Some(libc::ETOOMANYREFS) => ErrorKind::WouldBlock.into(),
            _ => error,
        })?;
        Ok(self.held.clone())
    }

    pub(super) fn take_no_more(&self) {
        self.held.take_no_more();
    }

    pub(super) fn give_level(&self, level: Level) {
        // Its number is no other process's as long as nobody waited for its end.
        let mut child = locked(&self.held.child);
        if matches!(child.try_wait(), Ok(None)) {
            let given = crate::priority::give(child.id() as libc::pid_t, level);
            if let Err(why) = given {
                eprintln!("who asks names for a guest process could not be made {level:?}: {why}");
            }
        }
    }

    pub(super) fn id(&self) -> u32 {
        locked(&self.held.child).id()
    }

    pub(super) fn ended(&self) -> bool {
        !matches!(locked(&self.held.child).try_wait(), Ok(None))
    }

    pub(super) fn end(&self) {
        self.held.end();
    }
}

impl Drop for Run {
    fn drop(&mut self) {
        self.end();
    }
}

impl Held {
    /// The program answers what came over its line so far, and then ends.
    fn take_no_more(&self) {
        if let Some(ends) = locked(&self.open).as_mut().filter(|ends| !ends.over) {
            ends.over = true;
            // Not closed: with something unread in it the other end would lose what it did not read.
            // SAFETY: plain values.
            unsafe { libc::shutdown(ends.line.as_raw_fd(), libc::SHUT_WR) };
        }
    }

    fn end(&self) {
        let mut child = locked(&self.child);
        let _ = child.kill();
        let _ = child.wait();
    }

    /// A descriptor of this process's for the socket that a program told as `handle`
    /// ([`handle`]).
    fn fetch(&self, handle: usize) -> Result<usize> {
        let (pid, socket) = (handle >> 32, handle & u32::MAX as usize);
        if locked(&self.child).id() as usize != pid {
            return Err(ErrorKind::NotFound.into());
        }
        let open = locked(&self.open);
        let process = &open.as_ref().ok_or(ErrorKind::NotFound)?.process;
        // SAFETY: plain values; the result is a new descriptor of this process's, or an error.
        let made =
            unsafe { libc::syscall(libc::SYS_pidfd_getfd, process.as_raw_fd(), socket, 0u32) };
        if made < 0 {
            return Err(Error::last_os_error());
        }
        Ok(made as usize)
    }
}

fn process_of(child: &Child) -> Result<OwnedFd> {
    // SAFETY: plain values; the result is a new descriptor of this process's.
    let made = unsafe { libc::syscall(libc::SYS_pidfd_open, child.id() as libc::pid_t, 0) };
    if made < 0 {
        return Err(Error::last_os_error());
    }
    // SAFETY: made just now, and this function's own.
    Ok(unsafe { OwnedFd::from_raw_fd(made as RawFd) })
}

/// What the kernel's process fetches the descriptor `fd` of this process by ([`fetch`]): it says whose
/// it is too, so that nothing else is taken for it once this process ended.
pub(crate) fn handle(fd: RawFd) -> u64 {
    u64::from(std::process::id()) << 32 | u64::from(fd as u32)
}

/// Where the line of questions goes: behind every pipe that one is answered on. The host lets
/// go of what an ended process had from the last number to the first. So whoever finds that a pipe ended
/// with the process finds that it takes no more questions either, and starts another run for the next.
const QUESTIONS_FROM: RawFd = 1000;

/// The line of questions, in the program.
pub(super) struct Line(RawFd);

impl Line {
    /// The next question and the end of its pipe, or `None` once the line ended. The pipe is missing where
    /// none came with it.
    pub(super) fn next(&mut self) -> Option<(u8, Option<(File, crate::proxy::Hand)>)> {
        // SAFETY: the socket is this process's own, and only this thread reads it.
        let (kind, pipe) = unsafe { handover::receive(self.0, 3, false) }?;
        Some((kind[0], pipe.map(|it| (it.into(), crate::proxy::Hand))))
    }
}

/// Says that this process has answered everything.
pub(super) struct Idle(RawFd);

impl Idle {
    pub(super) fn say(&self) {
        // A kernel's process that did not hear of it yet, or is gone, needs no other word.
        // SAFETY: a byte of this frame's, and the socket is the process's until it ends.
        unsafe {
            let how = libc::MSG_DONTWAIT | libc::MSG_NOSIGNAL;
            libc::send(self.0, [0u8].as_ptr().cast(), 1, how)
        };
    }
}

/// Makes this process one that answers.
pub(super) fn begin(_input: impl BufRead) -> Result<(Line, Idle)> {
    // SAFETY: plain values, before any thread is made.
    unsafe {
        libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL);
        // Nothing but its input and outputs is its own, whatever its maker left open.
        libc::syscall(libc::SYS_close_range, 3u32, u32::MAX, 0u32);
    }
    let processor =
        Processor::this().ok_or_else(|| Error::other("this processor's calls are not known"))?;
    // The input is the output for errors then.
    // SAFETY: plain values; the descriptors are the process's own, and no other thread is there.
    let line = unsafe {
        let line = libc::fcntl(libc::STDIN_FILENO, libc::F_DUPFD_CLOEXEC, QUESTIONS_FROM);
        if line < 0 || libc::dup2(libc::STDERR_FILENO, libc::STDIN_FILENO) < 0 {
            return Err(Error::last_os_error());
        }
        line
    };
    pass::install(&filter(processor), false)?;
    Ok((Line(line), Idle(line)))
}

/// The calls of the program that answers, and no other: what the host's resolver and its modules
/// do, which are loaded from files, speak to servers and to the host's services, and what a
/// connection to a proxy takes. There is none to run a program, to reach another process or to
/// change a file. One that is not here fails as on a host that does not have it.
///
/// The container's own filter still holds: whichever refuses is right.
fn filter(processor: Processor) -> Vec<Instruction> {
    const FAILS: u32 = 0x0005_0000 | libc::ENOSYS as u32;
    const REFUSED: u32 = 0x0005_0000 | libc::EACCES as u32;
    const NR: u32 = 0;
    const ARCH: u32 = 4;
    const FLAGS: u32 = 32;
    let load = |at| Instruction::statement(bpf::LD | bpf::W | bpf::ABS, at);
    let ret = |verdict| Instruction::statement(bpf::RET | bpf::K, verdict);
    let equal = |k, jt, jf| Instruction::jump(bpf::JMP | bpf::JEQ | bpf::K, k, jt, jf);
    let mut program = vec![
        load(ARCH),
        equal(arch_word(processor), 1, 0),
        ret(FAILS),
        load(NR),
    ];
    for &number in CALLS {
        program.extend([equal(number as u32, 0, 1), ret(VERDICT_ALLOW)]);
    }
    // openat, to read.
    program.extend([
        equal(libc::SYS_openat as u32, 0, 4),
        load(FLAGS),
        Instruction::jump(bpf::JMP | bpf::JSET | bpf::K, WRITES, 0, 1),
        ret(REFUSED),
        ret(VERDICT_ALLOW),
        ret(FAILS),
    ]);
    program
}

/// What openat() is asked for to change a file or make one.
const WRITES: u32 = (libc::O_WRONLY | libc::O_RDWR | libc::O_CREAT | libc::O_TRUNC) as u32;

const CALLS: &[c_long] = &[
    // Files, descriptors and what waits for them.
    libc::SYS_read,
    libc::SYS_readv,
    libc::SYS_pread64,
    libc::SYS_write,
    libc::SYS_writev,
    libc::SYS_close,
    libc::SYS_lseek,
    libc::SYS_fstat,
    libc::SYS_newfstatat,
    libc::SYS_statx,
    libc::SYS_fstatfs,
    libc::SYS_statfs,
    libc::SYS_faccessat,
    libc::SYS_faccessat2,
    libc::SYS_readlinkat,
    libc::SYS_getdents64,
    libc::SYS_getcwd,
    libc::SYS_fcntl,
    libc::SYS_ioctl,
    libc::SYS_dup,
    libc::SYS_dup3,
    libc::SYS_pipe2,
    libc::SYS_eventfd2,
    libc::SYS_timerfd_create,
    libc::SYS_timerfd_settime,
    libc::SYS_inotify_init1,
    libc::SYS_inotify_add_watch,
    libc::SYS_inotify_rm_watch,
    libc::SYS_epoll_create1,
    libc::SYS_epoll_ctl,
    libc::SYS_epoll_pwait,
    libc::SYS_epoll_pwait2,
    libc::SYS_ppoll,
    libc::SYS_pselect6,
    // Connections.
    libc::SYS_socket,
    libc::SYS_socketpair,
    libc::SYS_connect,
    libc::SYS_bind,
    libc::SYS_shutdown,
    libc::SYS_getsockname,
    libc::SYS_getpeername,
    libc::SYS_getsockopt,
    libc::SYS_setsockopt,
    libc::SYS_sendto,
    libc::SYS_sendmsg,
    libc::SYS_sendmmsg,
    libc::SYS_recvfrom,
    libc::SYS_recvmsg,
    libc::SYS_recvmmsg,
    // Its own memory and threads.
    libc::SYS_mmap,
    libc::SYS_munmap,
    libc::SYS_mprotect,
    libc::SYS_mremap,
    libc::SYS_madvise,
    libc::SYS_brk,
    libc::SYS_membarrier,
    libc::SYS_clone,
    libc::SYS_clone3,
    libc::SYS_futex,
    libc::SYS_set_robust_list,
    libc::SYS_rseq,
    libc::SYS_set_tid_address,
    libc::SYS_sched_yield,
    libc::SYS_sched_getaffinity,
    libc::SYS_rt_sigaction,
    libc::SYS_rt_sigprocmask,
    libc::SYS_rt_sigreturn,
    libc::SYS_sigaltstack,
    libc::SYS_restart_syscall,
    libc::SYS_prctl,
    libc::SYS_exit,
    libc::SYS_exit_group,
    // What it is and where, and the time.
    libc::SYS_getpid,
    libc::SYS_gettid,
    libc::SYS_getuid,
    libc::SYS_geteuid,
    libc::SYS_getgid,
    libc::SYS_getegid,
    libc::SYS_prlimit64,
    libc::SYS_uname,
    libc::SYS_sysinfo,
    libc::SYS_getrandom,
    libc::SYS_clock_gettime,
    libc::SYS_clock_getres,
    libc::SYS_clock_nanosleep,
    libc::SYS_nanosleep,
    libc::SYS_gettimeofday,
    // The older forms of the calls above, which x86-64 programs still make.
    #[cfg(target_arch = "x86_64")]
    libc::SYS_stat,
    #[cfg(target_arch = "x86_64")]
    libc::SYS_lstat,
    #[cfg(target_arch = "x86_64")]
    libc::SYS_access,
    #[cfg(target_arch = "x86_64")]
    libc::SYS_readlink,
    #[cfg(target_arch = "x86_64")]
    libc::SYS_dup2,
    #[cfg(target_arch = "x86_64")]
    libc::SYS_poll,
    #[cfg(target_arch = "x86_64")]
    libc::SYS_select,
    #[cfg(target_arch = "x86_64")]
    libc::SYS_epoll_wait,
    #[cfg(target_arch = "x86_64")]
    libc::SYS_arch_prctl,
    #[cfg(target_arch = "x86_64")]
    libc::SYS_time,
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fr52_who_answers_names_runs_no_program_and_reaches_no_other_process() {
        for refused in [
            libc::SYS_execve,
            libc::SYS_execveat,
            libc::SYS_ptrace,
            libc::SYS_kill,
            libc::SYS_tkill,
            libc::SYS_tgkill,
            libc::SYS_process_vm_readv,
            libc::SYS_process_vm_writev,
            libc::SYS_pidfd_open,
            libc::SYS_pidfd_getfd,
            libc::SYS_pidfd_send_signal,
            libc::SYS_openat,
            libc::SYS_unlinkat,
            libc::SYS_listen,
            libc::SYS_accept4,
        ] {
            assert!(!CALLS.contains(&refused), "call {refused}");
        }
        // Each jump of the filter is over the next few instructions, and the last one ends it.
        let program = filter(Processor::this().unwrap());
        assert_eq!(program.last().unwrap().code, bpf::RET | bpf::K);
        for (at, one) in program.iter().enumerate() {
            if one.code & 7 == bpf::JMP {
                assert!(at + 1 + usize::from(one.jt.max(one.jf)) < program.len());
            }
        }
    }
}
