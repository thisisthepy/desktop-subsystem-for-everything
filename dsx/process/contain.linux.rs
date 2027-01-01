//! The host's container on Linux: namespaces, Landlock and a seccomp allowlist around the
//! kernel's process and every guest process it starts.
//!
//! A container is started fresh with each program: Linux keeps no named container that outlives
//! its programs, so the name only says which container a program is in, and what the container
//! was let into is kept here until [`Container::start`]. Inside:
//!
//! - **A user namespace** of its own, where the programs run as the same user as outside, with no
//!   privilege there: the user's identity is the only one inside.
//! - **A mount namespace** whose root is empty but for what the program needs to run (the host's
//!   `/usr` and its libraries, read only), the program's own folder (read only), the folders it
//!   was let into, `/dev/null` and its kin, `/proc` of its own processes, and a `/tmp` of its
//!   own. The user's home and everything else of the host are not there at all.
//! - **A PID namespace**: the first program is process 1 there, and sees no process outside;
//!   when it ends, every program it started ends with it.
//! - **A network namespace** of its own, which holds the abstract Unix sockets of the programs
//!   inside apart from the host's (a display server's among them) on every kernel: Linux ties
//!   those names to the network namespace, not to files, so no file rule reaches them.
//! - **The host's network**, as every program of the host has it, where the container was
//!   started with the host's administrator's rights, or where the program that keeps the guard
//!   below was installed with them: a guest process has the host's own socket
//!   for each connection of its programs, so the host sees each program go where it goes. The
//!   socket is made in the host's network namespace by the container's first process, which
//!   stayed there, as the call that asks for it waits (`contain/sockets.linux.rs`); every packet
//!   after that is the program's own. The first process is the starter's program run again in
//!   a mode of its own (`contain/first.linux.rs`), so it holds none of the starter's memory. Who
//!   of the guest may use the network is for the guest's kernel to say.
//! - **A guard against the host's own services** on that network (`contain/guard.linux.rs`): a
//!   connection or datagram of the container's to the host itself, over its loopback or to any
//!   of its own addresses, is refused at once (`EPERM`), but for its resolver, as an app
//!   container on Windows reaches no loopback. The host's programs reach the guest's listeners
//!   there, as other computers do over the network, and a socket of the guest's answers the
//!   host's programs it heard from. Attaching it needs the administrator, or the one program
//!   that was given that privilege at its installation (`contain/keeper.linux.rs`): a
//!   container started without either has no network of the host's at all, and says why, as a
//!   network without the guard would let it reach the host's services.
//! - **An IPC namespace**, so no System V object of the host is shared.
//! - **Landlock**, which holds the same file rules again where a mount namespace alone could be
//!   got around, keeps programs inside from signalling anything outside the container, and from
//!   reaching an abstract Unix socket of the host.
//! - **The devices the guest's devices are served from**: the GPU's nodes (`/dev/dri`), the
//!   cameras' and codecs' Video4Linux2 nodes, also those the host makes while the container
//!   runs, `/sys` read only, where the devices are described and the control groups are, and
//!   the sockets of the sound server, PipeWire and D-Bus, each alone and not the folder it is
//!   in. The host's `/dev` is held where no Landlock rule reaches, for the nodes shown later.
//! - **The folders that come and go while it runs** ([`Container::comes_and_goes`]): each is shown
//!   in its place, in a folder of the container's own that the programs inside cannot change. The
//!   host's folder that they are all in is held where no program inside can enter
//!   (`contain/later.linux.rs`).
//! - **The folders of the sockets it was let connect to**, where its programs connect, and make
//!   sockets of their own, but read, remove and replace nothing.
//! - **The desktop's proxy settings**, which the program that starts the container follows and
//!   keeps in a file of a folder of its own, shown read only, as the desktop keeps them where
//!   the container cannot reach (the user's home, dconf's database).
//! - **The session of the user it runs as**, where the program that starts it is another's (the
//!   host's service): that user's home, name and runtime folder in its environment, the
//!   sockets above from that folder, and the proxy settings a program of the user's keeps there
//!   ([`share_session`]). The user may sign out and in again, which makes the folder anew: what
//!   is in the new one is shown as the host makes it (`contain/session.linux.rs`).
//! - **A control group of its own**: a scope of the host's service manager, which counts the
//!   memory of every program inside together and says when the computer runs short of it, with
//!   no limit of the container's own.
//! - **A seccomp allowlist** of the calls the kernel's process and the guest processes make: no
//!   namespace, no mount, no module, no tracing of other processes, no keyring, no BPF, no
//!   clock setting, no socket of another family, no routing socket but the host's networks' and
//!   devices' news, and no multicast looped back to the host's sockets. It stacks under the
//!   filter each guest thread has of its own.
//!
//! Every layer holds for the programs the first one starts too, as the host keeps namespaces,
//! Landlock domains and seccomp filters across `fork` and `execve`.

use std::cell::Cell;
use std::ffi::{CString, OsStr};
use std::fs::File;
use std::io::{Error, ErrorKind, Result};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

// The container's own control group.
#[path = "contain/scope.linux.rs"]
mod scope;
// What the program that started a container does for it from outside.
#[path = "contain/outside.linux.rs"]
mod outside;
// What keeps the container from the host's own services on the host's network.
#[path = "contain/guard.linux.rs"]
mod guard;
// Who attaches that and keeps it.
#[path = "contain/keeper.linux.rs"]
mod keeper;
// The host's sockets the container's programs make on the host's network.
#[path = "contain/sockets.linux.rs"]
mod sockets;
// The session of the user a container runs as, where another user started it.
#[path = "contain/session.linux.rs"]
mod session;
// The folders shown and taken away while the container runs.
#[path = "contain/later.linux.rs"]
mod later;
// The container's first process, as a program of its own.
#[path = "contain/first.linux.rs"]
mod first;

pub(crate) use session::{share as share_session, Shared as SharedSession};

/// Why a container is not on the host's network, before the reason of the case.
const NO_NETWORK: &str = "the guest has no network of the host's, as nothing would keep it from \
                          the host's own services";

/// The longest word to go the container's process is given: one byte, and the folder of its
/// control group. A pipe takes that many at once and gives them at once, or none.
const GO_ROOM: usize = libc::PIPE_BUF;

/// What a container may do in a folder.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Right {
    None,
    Read,
    /// Connect to the sockets there, and make its own beside them: nothing there is removed,
    /// so none can take another's place.
    Connect,
    Write,
}

/// A user of the host, by the ids a program inside runs with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct User {
    uid: u32,
    gid: u32,
}

impl User {
    fn this() -> Self {
        // SAFETY: plain calls that cannot fail.
        unsafe {
            User {
                uid: libc::geteuid(),
                gid: libc::getegid(),
            }
        }
    }

    /// The user the host knows by the name `name`.
    fn named(name: &str) -> Result<Self> {
        let name = CString::new(name).map_err(|_| Error::from(ErrorKind::InvalidInput))?;
        let mut entry: libc::passwd = unsafe { std::mem::zeroed() };
        let mut found: *mut libc::passwd = std::ptr::null_mut();
        let mut buffer = vec![0u8; 16 << 10];
        // SAFETY: every pointer is to this frame's own, and `buffer` is as long as it says.
        let failed = unsafe {
            libc::getpwnam_r(
                name.as_ptr(),
                &mut entry,
                buffer.as_mut_ptr().cast(),
                buffer.len(),
                &mut found,
            )
        };
        if failed != 0 {
            return Err(Error::from_raw_os_error(failed));
        }
        if found.is_null() {
            return Err(Error::new(
                ErrorKind::NotFound,
                "the host knows no such user",
            ));
        }
        Ok(User {
            uid: entry.pw_uid,
            gid: entry.pw_gid,
        })
    }
}

pub(crate) struct Container {
    name: String,
    user: User,
    folders: Mutex<Vec<(PathBuf, Right)>>,
    /// The program of its guest processes, once it is told of.
    guests_run: Mutex<Option<PathBuf>>,
    /// The folders that come and go, and the containers that run which hold what they are in.
    later: later::Later,
}

impl Container {
    pub(crate) fn open(name: &str) -> Result<Self> {
        Ok(Container {
            name: name.to_string(),
            user: User::this(),
            folders: Mutex::new(Vec::new()),
            guests_run: Mutex::new(None),
            later: later::Later::default(),
        })
    }

    pub(crate) fn open_for(name: &str, user: &str) -> Result<Self> {
        let user = User::named(user)?;
        if user != User::this() && User::this().uid != 0 {
            // Only the host's administrator may start a program as another user.
            return Err(ErrorKind::PermissionDenied.into());
        }
        Ok(Container {
            name: name.to_string(),
            user,
            folders: Mutex::new(Vec::new()),
            guests_run: Mutex::new(None),
            later: later::Later::default(),
        })
    }

    /// Nothing outlives the programs of a container on Linux, so there is nothing to forget.
    pub(crate) fn remove(_name: &str) -> Result<()> {
        Ok(())
    }

    pub(crate) fn leave(&self, name: &str) -> Result<()> {
        Self::remove(name)
    }

    /// Who is let in is of this container alone, whatever others of its name were let into.
    pub(crate) fn dismiss(&self, folder: &Path) -> Result<()> {
        self.expel(folder)
    }

    pub(crate) fn expel(&self, folder: &Path) -> Result<()> {
        self.admit(folder, Right::None)
    }

    /// What the host sees a program inside as: the user it runs as, whose id is the same inside
    /// and outside.
    pub(crate) fn identity(_name: &str) -> Result<String> {
        Ok(User::this().uid.to_string())
    }

    pub(crate) fn admit(&self, folder: &Path, right: Right) -> Result<()> {
        let folder = std::fs::canonicalize(folder)?;
        let mut folders = self.folders.lock().unwrap_or_else(|held| held.into_inner());
        folders.retain(|(known, _)| *known != folder);
        if right != Right::None {
            folders.push((folder, right));
        }
        Ok(())
    }

    pub(crate) fn comes_and_goes(&self, above: &Path) -> Result<()> {
        self.later.below(std::fs::canonicalize(above)?)
    }

    pub(crate) fn let_in_now(&self, folder: &Path) -> Result<()> {
        let folder = std::fs::canonicalize(folder)?;
        self.later.show(&folder, self.user)?;
        self.admit(&folder, Right::Write)
    }

    pub(crate) fn let_out_now(&self, folder: &Path) -> Result<()> {
        let folder = std::fs::canonicalize(folder)?;
        self.later.hide(&folder, self.user)?;
        self.admit(&folder, Right::None)
    }

    pub(crate) fn guests_run(&self, program: &Path) -> Result<()> {
        // As the host's kernel names it, which follows every link.
        let program = std::fs::canonicalize(program)?;
        *(self.guests_run.lock()).unwrap_or_else(|held| held.into_inner()) = Some(program);
        Ok(())
    }

    /// Lets the programs inside into the folder of the socket `place`: to connect, and to make
    /// the one beside it that says when its program listens again. One that an earlier container
    /// left there goes first, as the programs inside may remove nothing.
    pub(crate) fn admit_connecting(&self, place: &Path) -> Result<()> {
        let (Some(folder), Some(name)) = (place.parent(), place.file_name()) else {
            return Err(ErrorKind::InvalidInput.into());
        };
        let mut listens = name.to_owned();
        listens.push(".listens");
        match std::fs::remove_file(folder.join(listens)) {
            Err(why) if why.kind() != ErrorKind::NotFound => Err(why),
            _ => self.admit(folder, Right::Connect),
        }
    }

    pub(crate) fn start(
        &self,
        program: &Path,
        arguments: &[&str],
        io: Option<(&File, &File)>,
    ) -> Result<Contained> {
        let folders = self
            .folders
            .lock()
            .unwrap_or_else(|held| held.into_inner())
            .clone();
        // Both are made before the container, so nothing the host does meanwhile is missed.
        let devices = outside::watch_devices()
            .map_err(|why| eprintln!("cameras the host gains are not shown to the guest: {why}"))
            .ok();
        let (inner, outer) = outside::opener()
            .map_err(|why| eprintln!("the guest's pressure files cannot be opened for it: {why}"))
            .ok()
            .unzip();
        // The desktop's proxy settings, which the container cannot read where the desktop
        // keeps them. Another user's are in that user's session, which is not this program's:
        // a program of that session keeps them there.
        let (proxy, session) = if self.user == User::this() {
            (outside::publish_proxy(), None)
        } else {
            (None, Some(session::Session::of(self.user, &self.name)?))
        };
        // Heard from before the plan looks at the session, so nothing it gains is missed.
        let changes = session.as_ref().and_then(|session| {
            session
                .changes()
                .map_err(|why| {
                    eprintln!("a session the user begins anew is not shown to the guest: {why}")
                })
                .ok()
        });
        let plan = Plan::new(
            program,
            arguments,
            &folders,
            self.user,
            io,
            inner.as_ref().map(|inner| inner.as_raw_fd()),
            proxy.as_ref(),
            session.as_ref(),
            self.later.plan(Path::new(ROOT))?,
        )?;
        let shown = plan.session.as_ref().map(|planned| planned.shown.clone());
        let session = match (session, changes, shown) {
            (Some(session), Some(changes), Some(shown)) => Some(session.follow(changes, shown)),
            _ => None,
        };
        let (mut contained, group, guard) = plan.start()?;
        drop(inner);
        self.later.runs(&contained.process)?;
        contained.outside = Some(outside::follow(
            &contained.process,
            self.user,
            devices,
            outer,
            group,
            guard,
            proxy,
            session,
            (self.guests_run.lock())
                .unwrap_or_else(|held| held.into_inner())
                .clone(),
        ));
        Ok(contained)
    }
}

/// A program running inside a container, as a descriptor of its process (a pidfd), which names
/// that process alone for as long as it is kept.
pub(crate) struct Contained {
    /// The container's first process, which this program made: the program itself, or, where
    /// the container's namespaces were made by a process of its own, that one, which ends as
    /// the program does.
    process: OwnedFd,
    /// The program's own number, which its connections to the host's programs come from.
    id: u32,
    /// The user it runs as.
    user: User,
    ended: Mutex<Option<u32>>,
    /// What is done for it from outside until it ends.
    outside: Option<outside::Outside>,
}

impl Contained {
    pub(crate) fn wait(&self) -> Result<u32> {
        let mut ended = self.ended.lock().unwrap_or_else(|held| held.into_inner());
        if let Some(code) = *ended {
            return Ok(code);
        }
        let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
        loop {
            // SAFETY: `info` is this frame's own; the descriptor is a pidfd of a child.
            let done = unsafe {
                libc::waitid(
                    libc::P_PIDFD,
                    self.process.as_raw_fd() as libc::id_t,
                    &mut info,
                    libc::WEXITED,
                )
            };
            if done == 0 {
                break;
            }
            let error = Error::last_os_error();
            if error.kind() != ErrorKind::Interrupted {
                return Err(error);
            }
        }
        // SAFETY: waitid filled the child's part of `info`.
        let (code, status) = unsafe { (info.si_code, info.si_status()) };
        // A program ended by a signal ends with 128 and the signal, as a shell says it.
        let code = if code == libc::CLD_EXITED {
            status as u32
        } else {
            128 + status as u32
        };
        *ended = Some(code);
        Ok(code)
    }

    pub(crate) fn id(&self) -> u32 {
        self.id
    }

    pub(crate) fn end(&self) -> Result<()> {
        let end = || {
            // SAFETY: plain values; the descriptor names the program's process alone.
            let done = unsafe {
                libc::syscall(
                    libc::SYS_pidfd_send_signal,
                    self.process.as_raw_fd(),
                    libc::SIGKILL,
                    std::ptr::null::<libc::siginfo_t>(),
                    0,
                )
            };
            match done {
                0 => Ok(()),
                _ => Err(Error::last_os_error()),
            }
        };
        match self.as_its_user(end) {
            // One that has ended already is ended.
            Err(error) if error.raw_os_error() != Some(libc::ESRCH) => Err(error),
            _ => Ok(()),
        }
    }

    /// Runs `work` in this thread as the user the program runs as, who made its namespaces: the
    /// host lets that user end it and those it started, and look into them, and an administrator
    /// only with capabilities (`CAP_KILL`, `CAP_SYS_PTRACE`) that a service does not need for this.
    pub(crate) fn as_its_user<T>(&self, work: impl FnOnce() -> Result<T>) -> Result<T> {
        if self.user == User::this() {
            return work();
        }
        as_user(self.user, self.user.uid, work)
    }
}

impl Drop for Contained {
    fn drop(&mut self) {
        // The host ends the program when this is let go of, as it would on Windows when the
        // job's last handle closes; the PID namespace takes what it started with it.
        let _ = self.end();
        let _ = self.wait();
    }
}

/// The access rights of Landlock's file rules (`LANDLOCK_ACCESS_FS_*`), as its ABI numbers them.
mod landlock {
    pub const EXECUTE: u64 = 1 << 0;
    pub const WRITE_FILE: u64 = 1 << 1;
    pub const READ_FILE: u64 = 1 << 2;
    pub const READ_DIR: u64 = 1 << 3;
    pub const MAKE_SOCK: u64 = 1 << 9;
    /// Every right of the first ABI: removing and making each kind of file.
    pub const ABI_1: u64 = (1 << 13) - 1;
    pub const REFER: u64 = 1 << 13;
    pub const TRUNCATE: u64 = 1 << 14;
    pub const IOCTL_DEV: u64 = 1 << 15;
    /// The rights that a rule for a file, not a folder, may name.
    pub const OF_A_FILE: u64 = EXECUTE | WRITE_FILE | READ_FILE | TRUNCATE | IOCTL_DEV;
    pub const SCOPE_ABSTRACT_UNIX_SOCKET: u64 = 1 << 0;
    pub const SCOPE_SIGNAL: u64 = 1 << 1;
    pub const CREATE_RULESET_VERSION: u32 = 1 << 0;
    pub const RULE_PATH_BENEATH: u32 = 1;

    #[repr(C)]
    pub struct RulesetAttr {
        pub handled_access_fs: u64,
        pub handled_access_net: u64,
        pub scoped: u64,
    }

    #[repr(C, packed)]
    pub struct PathBeneath {
        pub allowed_access: u64,
        pub parent_fd: i32,
    }

    /// Every file right that the host's Landlock of ABI `abi` knows.
    pub fn handled(abi: i64) -> u64 {
        let mut handled = ABI_1;
        if abi >= 2 {
            handled |= REFER;
        }
        if abi >= 3 {
            handled |= TRUNCATE;
        }
        if abi >= 5 {
            handled |= IOCTL_DEV;
        }
        handled
    }

    /// How many bytes of the ruleset's attributes the host's Landlock of ABI `abi` reads.
    pub fn attr_size(abi: i64) -> usize {
        if abi >= 6 {
            24
        } else if abi >= 4 {
            16
        } else {
            8
        }
    }
}

/// What a path in the container is, and where it comes from.
enum Place {
    /// The host's folder or file at `from` (a descriptor of it), shown at the same path inside.
    Bound {
        from: OwnedFd,
        /// The same file opened again by the container's process in its own mount namespace,
        /// which it binds: `from` is on a mount of the host's namespace, and the kernel refuses
        /// to bind a mount of another namespace (EINVAL). Set in that process only.
        opened: Cell<libc::c_int>,
        writable: bool,
        /// A folder of the host's sockets ([`Right::Connect`]).
        sockets: bool,
        /// The flags the host's mount of it has that a mount namespace may not drop, for a
        /// bind that is made read only.
        locked: libc::c_ulong,
        file: bool,
    },
    /// A symbolic link of the host's, made again inside: `/lib` on a host whose `/lib` is
    /// `usr/lib`.
    Link(CString),
}

/// Everything a program's container takes, prepared before the program's process is made: the
/// process copies none of it, and makes no allocation.
struct Plan {
    program: CString,
    /// The strings `argv` and `envp` point into.
    _arguments: Vec<CString>,
    argv: Vec<*const libc::c_char>,
    _environment: Vec<CString>,
    envp: Vec<*const libc::c_char>,
    /// The new root's folders to make, from the top, and every path the container has: inside
    /// the new root while it is built, and as the program sees it.
    folders: Vec<CString>,
    places: Vec<(CString, CString, Place)>,
    /// What `/proc` and `/tmp` of the container are mounted at while the root is built.
    proc_at: CString,
    tmp_at: CString,
    /// Where the folder for the kernel's memory is ([`KERNEL_MEMORY`]), for a container that has a
    /// device of the host's shown to it by name.
    memory_at: Option<CString>,
    root: CString,
    /// Where the program starts: its own folder.
    folder: CString,
    uid_map: Vec<u8>,
    gid_map: Vec<u8>,
    user: User,
    groups: Vec<libc::gid_t>,
    abi: i64,
    /// The seccomp filter of a container with a network of its own, and of one on the host's.
    filter: Vec<libc::sock_filter>,
    host_filter: Vec<libc::sock_filter>,
    io: Option<(i32, i32)>,
    /// The container's `/dev`, a folder of its own, while the root is built.
    devices_at: CString,
    /// Where the host's `/dev` is held, while the root is built.
    host_devices_at: CString,
    /// The container's end of the socket over which pressure files are opened for it.
    opener: Option<i32>,
    /// The session of the user the program runs as, where it is not the starter's.
    session: Option<session::Planned>,
    /// The folder that those which come and go are in, where there is one.
    later: Option<later::Planned>,
}

/// Where the new root is built: a tmpfs over the host's `/tmp`, in the container's own mount
/// namespace, which the host's own `/tmp` never sees.
const ROOT: &str = "/tmp";

/// The environment's word to a program started in a container that it is.
const INSIDE: &str = "DSX_CONTAINED";

/// Whether this process was started in a container, or by a program that was.
pub(crate) fn contained() -> bool {
    std::env::var_os(INSIDE).is_some()
}

/// The folder of a container for the kernel's physical memory, where the container was let into a
/// device ([`Container::admit_writing`]): a file system in memory of its own, as large as is asked
/// of it, which has every page by itself. The host may have memory outside it in large pages, and
/// does not take one page back out of a large one that the device's driver holds.
pub const KERNEL_MEMORY: &str = "/kernel-memory";
const MEMORY_PLACE: &std::ffi::CStr = c"/kernel-memory";

/// The host's files a dynamically linked program needs, read only, where the host has them.
const SYSTEM: &[&str] = &[
    "/usr",
    "/lib",
    "/lib64",
    "/lib32",
    "/bin",
    "/sbin",
    "/etc/ld.so.cache",
    "/etc/ld.so.conf",
    "/etc/ld.so.conf.d",
    "/etc/localtime",
    // Who the user is, by name: the kernel's process acts as them for the host's folders.
    "/etc/passwd",
    "/etc/group",
    "/etc/nsswitch.conf",
];

/// The host's files that say how names are resolved, read only, where the host has them, for a
/// container on the host's network: the resolver's settings and the folder of systemd-resolved,
/// whose socket the name service switch asks and whose files `/etc/resolv.conf` often links to.
const NETWORK: &[&str] = &[
    "/etc/resolv.conf",
    "/etc/hosts",
    "/etc/host.conf",
    "/etc/gai.conf",
    "/etc/services",
    "/etc/protocols",
    "/run/systemd/resolve",
];

/// The Landlock ABI that keeps a program from reaching an abstract Unix socket outside its
/// domain (`LANDLOCK_SCOPE_ABSTRACT_UNIX_SOCKET`), and from signalling outside it. The network
/// namespace keeps the host's abstract sockets out of reach on every kernel; this holds them
/// back a second time where the host has it.
const SCOPED_ABI: i64 = 6;

/// Which ABI the host's Landlock has. The container needs one.
fn landlock_abi() -> Result<i64> {
    // SAFETY: a query with no ruleset: the host says which ABI its Landlock has.
    let abi = unsafe {
        libc::syscall(
            libc::SYS_landlock_create_ruleset,
            std::ptr::null::<landlock::RulesetAttr>(),
            0usize,
            landlock::CREATE_RULESET_VERSION,
        )
    };
    if abi < 1 {
        return Err(Error::new(
            ErrorKind::Unsupported,
            "the host's kernel has no Landlock, which the container needs",
        ));
    }
    Ok(abi)
}

/// The devices every program may use.
const DEVICES: &[&str] = &[
    "/dev/null",
    "/dev/zero",
    "/dev/full",
    "/dev/random",
    "/dev/urandom",
];

/// The host's description of its devices and its control groups, read only.
const DESCRIBED: &str = "/sys";

/// The host's devices that the kernel's process serves the guest's from, as the host has them
/// when the container starts: the GPU's nodes, which a folder holds, and each Video4Linux2 and
/// media controller node, which `/dev` holds beside every other device and so are shown one
/// by one. A node the host makes or removes later is shown or taken away as it happens
/// (`outside.linux.rs`).
fn served_devices() -> Vec<PathBuf> {
    let mut found = vec![PathBuf::from("/dev/dri")];
    if let Ok(dev) = std::fs::read_dir("/dev") {
        let mut nodes: Vec<PathBuf> = dev
            .flatten()
            .filter(|entry| {
                let name = entry.file_name();
                let name = name.to_string_lossy();
                served_node(&name)
            })
            .map(|entry| entry.path())
            .collect();
        nodes.sort();
        found.extend(nodes);
    }
    found.retain(|path| path.exists());
    found
}

/// Whether `/dev/<name>` is a Video4Linux2 or media controller node.
fn served_node(name: &str) -> bool {
    ["video", "media"].into_iter().any(|kind| {
        name.strip_prefix(kind)
            .is_some_and(|number| !number.is_empty() && number.bytes().all(|b| b.is_ascii_digit()))
    })
}

/// The system bus's socket, which the sensors' proxy answers on.
fn system_bus() -> PathBuf {
    std::env::var("DBUS_SYSTEM_BUS_ADDRESS")
        .ok()
        .and_then(|bus| unix_path(&bus))
        .unwrap_or_else(|| PathBuf::from("/run/dbus/system_bus_socket"))
}

/// The sockets of the services the guest's devices use, where this user's session has them:
/// the sound server's (PipeWire's PulseAudio server), PipeWire's own, the session bus (the
/// portals, the service manager) and the system bus. Another user's are [`session`]'s.
fn service_sockets() -> Vec<PathBuf> {
    let runtime = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from);
    let mut found = Vec::new();
    match std::env::var("PULSE_SERVER")
        .ok()
        .and_then(|server| unix_path(&server))
    {
        Some(server) => found.push(server),
        None => found.extend(runtime.as_ref().map(|run| run.join("pulse/native"))),
    }
    match std::env::var_os("PIPEWIRE_RUNTIME_DIR").map(PathBuf::from) {
        Some(pipewire) => found.push(pipewire.join("pipewire-0")),
        None => found.extend(runtime.as_ref().map(|run| run.join("pipewire-0"))),
    }
    match std::env::var("DBUS_SESSION_BUS_ADDRESS")
        .ok()
        .and_then(|bus| unix_path(&bus))
    {
        Some(bus) => found.push(bus),
        None => found.extend(runtime.as_ref().map(|run| run.join("bus"))),
    }
    found.push(system_bus());
    found.retain(|path| path.is_absolute() && path.exists());
    found.dedup();
    found
}

/// The socket path of a D-Bus or PulseAudio address (`unix:path=<path>`, `unix:<path>`), if it
/// names one.
fn unix_path(address: &str) -> Option<PathBuf> {
    let first = address.split(';').next()?.trim();
    let rest = first.strip_prefix("unix:")?;
    let path = rest
        .split(',')
        .find_map(|pair| pair.strip_prefix("path="))
        .unwrap_or(rest);
    path.starts_with('/').then(|| PathBuf::from(path))
}

fn c_path(path: &Path) -> Result<CString> {
    CString::new(path.as_os_str().as_bytes()).map_err(|_| Error::from(ErrorKind::InvalidInput))
}

fn c_text(text: &OsStr) -> Result<CString> {
    CString::new(text.as_bytes()).map_err(|_| Error::from(ErrorKind::InvalidInput))
}

/// A descriptor of the path itself (`O_PATH`), closed when the program starts.
fn open_path(path: &Path) -> Result<OwnedFd> {
    let path = c_path(path)?;
    // SAFETY: a string that ends in a zero byte; the flags are plain values.
    let fd = unsafe { libc::open(path.as_ptr(), libc::O_PATH | libc::O_CLOEXEC) };
    if fd < 0 {
        return Err(Error::last_os_error());
    }
    // SAFETY: the descriptor was made just now and is this function's own.
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

/// The flags of the host's mount of `fd` that a bind of it inside a user namespace has to keep.
fn locked_flags(fd: &OwnedFd) -> Result<libc::c_ulong> {
    let mut stat: libc::statvfs = unsafe { std::mem::zeroed() };
    // SAFETY: `stat` is this frame's own; the descriptor is open.
    if unsafe { libc::fstatvfs(fd.as_raw_fd(), &mut stat) } != 0 {
        return Err(Error::last_os_error());
    }
    let mut flags = libc::MS_NOSUID | libc::MS_NODEV;
    for (st, ms) in [
        (libc::ST_NOEXEC, libc::MS_NOEXEC),
        (libc::ST_NOATIME, libc::MS_NOATIME),
        (libc::ST_NODIRATIME, libc::MS_NODIRATIME),
        (libc::ST_RELATIME, libc::MS_RELATIME),
    ] {
        if stat.f_flag & st != 0 {
            flags |= ms;
        }
    }
    Ok(flags)
}

impl Plan {
    #[allow(clippy::too_many_arguments)]
    fn new(
        program: &Path,
        arguments: &[&str],
        folders: &[(PathBuf, Right)],
        user: User,
        io: Option<(&File, &File)>,
        opener: Option<i32>,
        proxy: Option<&dsx_proxy::host::Published>,
        session: Option<&session::Session>,
        later: Option<later::Planned>,
    ) -> Result<Self> {
        let program = std::fs::canonicalize(program)?;
        let abi = landlock_abi()?;
        let own = program
            .parent()
            .ok_or_else(|| Error::from(ErrorKind::InvalidInput))?
            .to_path_buf();
        let mut wanted: Vec<(PathBuf, Option<bool>)> = Vec::new();
        // Shown whether or not the container gets the host's network, which is known only once
        // its control group is: without it they name a resolver nothing inside reaches.
        for system in (SYSTEM.iter().chain(NETWORK).chain(DEVICES)).chain([&DESCRIBED]) {
            wanted.push((PathBuf::from(system), None));
        }
        // Found where they are a moment ago: one that went since is left out like a system
        // file the host does not have.
        let sockets = match session {
            None => service_sockets(),
            Some(_) => vec![system_bus()],
        };
        for served in served_devices().into_iter().chain(sockets) {
            wanted.push((served, Some(true)));
        }
        // What the user's session has now of what the container is shown of it.
        let shown = session.map_or_else(Vec::new, session::Session::now);
        if let Some(session) = session {
            for (part, _) in shown.iter().filter(|(_, is)| is.is_some()) {
                wanted.push((session.folder().join(&part.name), Some(!part.folder)));
            }
        }
        // The folder the desktop's proxy settings are kept in, read only.
        if let Some(proxy) = proxy {
            wanted.push((proxy.folder().to_path_buf(), Some(false)));
        }
        wanted.push((own.clone(), Some(false)));
        for (folder, right) in folders {
            wanted.push((folder.clone(), Some(*right != Right::Read)));
        }
        let mut places = Vec::new();
        let mut made = Vec::<PathBuf>::new();
        let root = Path::new(ROOT);
        let make = |path: &Path, made: &mut Vec<PathBuf>| {
            let mut at = PathBuf::new();
            for part in path.components().skip(1) {
                at.push(part);
                if !made.contains(&at) {
                    made.push(at.clone());
                }
            }
        };
        let device = folders.iter().any(|(path, _)| {
            use std::os::unix::fs::FileTypeExt;
            std::fs::metadata(path).is_ok_and(|meta| meta.file_type().is_char_device())
        });
        let optional = wanted.len() - folders.len() - 1;
        for (index, (path, writable)) in wanted.into_iter().enumerate() {
            let Ok(meta) = std::fs::symlink_metadata(&path) else {
                // The host has no such file: a folder it was let into is checked when admitted,
                // and the system files and devices are those the host has.
                if index >= optional {
                    return Err(Error::new(
                        ErrorKind::NotFound,
                        format!("{} is not there", path.display()),
                    ));
                }
                continue;
            };
            let inside = root.join(path.strip_prefix("/").unwrap_or(&path));
            if let Some(parent) = path.parent() {
                make(parent, &mut made);
            }
            let place = if meta.file_type().is_symlink() && writable.is_none() {
                Place::Link(c_path(&std::fs::read_link(&path)?)?)
            } else {
                let from = open_path(&path)?;
                let file = !std::fs::metadata(&path)?.is_dir();
                if !file {
                    make(&path, &mut made);
                }
                Place::Bound {
                    locked: locked_flags(&from)?,
                    from,
                    opened: Cell::new(-1),
                    writable: writable == Some(true)
                        || DEVICES.contains(&path.to_str().unwrap_or("")),
                    sockets: folders.contains(&(path.clone(), Right::Connect)),
                    file,
                }
            };
            places.push((c_path(&inside)?, c_path(&path)?, place));
        }
        for path in ["/proc", "/tmp"] {
            make(Path::new(path), &mut made);
        }
        // There whether or not the user is signed in now.
        if let Some(session) = session {
            make(session.folder(), &mut made);
        }
        // First of all below it, as each folder is made after the one it is in.
        if let Some(later) = &later {
            make(&later.above, &mut made);
            made.sort_by_key(|path| path.components().count());
        }
        if device {
            make(Path::new(KERNEL_MEMORY), &mut made);
        }
        let folders = made
            .iter()
            .map(|path| c_path(&root.join(path)))
            .collect::<Result<Vec<_>>>()?;
        let program_c = c_path(&program)?;
        let mut argument_list = vec![program_c.clone()];
        for argument in arguments {
            argument_list
                .push(CString::new(*argument).map_err(|_| Error::from(ErrorKind::InvalidInput))?);
        }
        let argv = argument_list
            .iter()
            .map(|argument| argument.as_ptr())
            .chain(std::iter::once(std::ptr::null()))
            .collect();
        let starter = std::env::vars_os();
        let environment: Vec<_> = match session {
            None => starter.collect(),
            Some(session) => session.environment(starter),
        };
        let mut environment = environment
            .into_iter()
            .filter(|(name, _)| {
                name != dsx_kernel::pressure::OPENER
                    && name != dsx_proxy::host::PUBLISHED
                    && name != INSIDE
            })
            .map(|(name, value)| {
                let mut pair = name;
                pair.push("=");
                pair.push(value);
                c_text(&pair)
            })
            .collect::<Result<Vec<_>>>()?;
        environment.push(c_text(OsStr::new(&format!("{INSIDE}=1")))?);
        if let Some(opener) = opener {
            environment.push(c_text(OsStr::new(&format!(
                "{}={opener}",
                dsx_kernel::pressure::OPENER
            )))?);
        }
        let settings = proxy
            .map(|proxy| proxy.file())
            .or_else(|| session.and_then(session::Session::proxy_file));
        if let Some(settings) = settings {
            let mut pair = std::ffi::OsString::from(format!("{}=", dsx_proxy::host::PUBLISHED));
            pair.push(settings);
            environment.push(c_text(&pair)?);
        }
        let envp = environment
            .iter()
            .map(|pair| pair.as_ptr())
            .chain(std::iter::once(std::ptr::null()))
            .collect();
        let this = User::this();
        // The user's own ids, the same inside: files they own look theirs there too.
        let uid_map = format!("{0} {0} 1\n", user.uid).into_bytes();
        let gid_map = format!("{0} {0} 1\n", user.gid).into_bytes();
        let groups = if user == this {
            Vec::new()
        } else {
            groups_of(user)?
        };
        Ok(Plan {
            program: program_c,
            _arguments: argument_list,
            argv,
            _environment: environment,
            envp,
            folders,
            places,
            proc_at: c_path(&root.join("proc"))?,
            tmp_at: c_path(&root.join("tmp"))?,
            memory_at: device
                .then(|| c_path(&root.join(KERNEL_MEMORY.trim_start_matches('/'))))
                .transpose()?,
            root: c_path(root)?,
            folder: c_path(&own)?,
            uid_map,
            gid_map,
            user,
            groups,
            abi,
            filter: allowlist(false),
            host_filter: allowlist(true),
            io: io.map(|(input, output)| (input.as_raw_fd(), output.as_raw_fd())),
            devices_at: c_path(&root.join("dev"))?,
            host_devices_at: c_path(
                &root.join(
                    outside::HOST_DEVICES
                        .strip_prefix('/')
                        .unwrap_or(outside::HOST_DEVICES),
                ),
            )?,
            opener,
            session: session
                .map(|session| session.plan(root, shown))
                .transpose()?,
            later,
        })
    }

    /// The descriptors of this program that the container's process builds the container from.
    fn descriptors(&self) -> Vec<i32> {
        let places = self.places.iter().filter_map(|(_, _, place)| match place {
            Place::Bound { from, .. } => Some(from.as_raw_fd()),
            Place::Link(_) => None,
        });
        let io = self
            .io
            .into_iter()
            .flat_map(|(input, output)| [input, output]);
        places.chain(io).chain(self.opener).collect()
    }

    /// Starts the program in its container: its process, and the container's control group
    /// where it has one.
    fn start(self) -> Result<(Contained, Option<PathBuf>, Option<keeper::Kept>)> {
        // The process says where it failed, and why, over this pipe; it closes when the program
        // starts.
        let mut pipe = [0; 2];
        // SAFETY: `pipe` has room for both ends.
        if unsafe { libc::pipe2(pipe.as_mut_ptr(), libc::O_CLOEXEC) } != 0 {
            return Err(Error::last_os_error());
        }
        // SAFETY: both ends were made just now and are this function's own.
        let (reading, writing) =
            unsafe { (OwnedFd::from_raw_fd(pipe[0]), OwnedFd::from_raw_fd(pipe[1])) };
        // The process waits on this one until it is in the container's control group, and reads
        // the group's folder from it.
        let mut go = [0; 2];
        // SAFETY: `go` has room for both ends.
        if unsafe { libc::pipe2(go.as_mut_ptr(), libc::O_CLOEXEC) } != 0 {
            return Err(Error::last_os_error());
        }
        // SAFETY: both ends were made just now and are this function's own.
        let (waiting, letting) =
            unsafe { (OwnedFd::from_raw_fd(go[0]), OwnedFd::from_raw_fd(go[1])) };
        let mut pidfd: i32 = -1;
        let other_user = self.user != User::this();
        // Another user's process asks over this socket for its ids once it made its user
        // namespace, and this program gives them (`give_ids`).
        let asking = if other_user {
            let mut ends = [-1; 2];
            // SAFETY: `ends` has room for both ends.
            if unsafe {
                libc::socketpair(
                    libc::AF_UNIX,
                    libc::SOCK_SEQPACKET | libc::SOCK_CLOEXEC,
                    0,
                    ends.as_mut_ptr(),
                )
            } != 0
            {
                return Err(Error::last_os_error());
            }
            // SAFETY: both ends were made just now and are this function's own.
            Some(unsafe { (OwnedFd::from_raw_fd(ends[0]), OwnedFd::from_raw_fd(ends[1])) })
        } else {
            None
        };
        // Where the guard can be attached, the container may be on the host's network, and its
        // first process stays out of its network namespace to make the host's sockets.
        let keeper = keeper::Keeper::find();
        let split = other_user || keeper.is_some();
        let namespaces = libc::CLONE_NEWUSER
            | libc::CLONE_NEWNS
            | libc::CLONE_NEWPID
            | libc::CLONE_NEWIPC
            | libc::CLONE_NEWNET;
        let args = CloneArgs {
            // Another user's container, and one that may be on the host's network, is made by a
            // process that is the user first and makes the namespaces itself.
            flags: (libc::CLONE_PIDFD | if split { 0 } else { namespaces }) as u64,
            pidfd: std::ptr::from_mut(&mut pidfd) as u64,
            child_tid: 0,
            parent_tid: 0,
            exit_signal: libc::SIGCHLD as u64,
            stack: 0,
            stack_size: 0,
            tls: 0,
        };
        // The descriptors the container's process works with, of all this program has.
        let mut kept = self.descriptors();
        kept.extend([writing.as_raw_fd(), waiting.as_raw_fd()]);
        kept.extend(asking.as_ref().map(|(_, theirs)| theirs.as_raw_fd()));
        kept.sort_unstable();
        // SAFETY: `args` is a whole clone_args of its first version. Without CLONE_VM the child
        // is a copy of this process, as after fork, and runs only `child` below.
        let pid = unsafe {
            libc::syscall(
                libc::SYS_clone3,
                std::ptr::from_ref(&args),
                std::mem::size_of::<CloneArgs>(),
            )
        };
        if pid < 0 {
            return Err(Error::last_os_error());
        }
        if pid == 0 {
            // SAFETY: the child of a clone without CLONE_VM, which runs nothing of the parent's
            // afterwards.
            unsafe {
                child(
                    &self,
                    &kept,
                    writing.as_raw_fd(),
                    waiting.as_raw_fd(),
                    split,
                    asking.as_ref().map_or(-1, |(_, theirs)| theirs.as_raw_fd()),
                )
            };
        }
        drop(writing);
        drop(waiting);
        let asking = asking.map(|(ours, _)| ours);
        // SAFETY: the kernel wrote the pidfd of the new process.
        let process = unsafe { OwnedFd::from_raw_fd(pidfd) };
        let mut contained = Contained {
            process,
            id: pid as u32,
            user: self.user,
            ended: Mutex::new(None),
            outside: None,
        };
        // A host with no service manager on the bus keeps the container in this program's own
        // control group, which counts its memory with this program's. The host's administrator
        // has its containers in the system's service manager.
        let folder = scope::enter(pid as u32, other_user || User::this().uid == 0).ok();
        // The guard is in place before anything runs in the group, or the container stays off
        // the host's network.
        let guard = match (&folder, &keeper) {
            (Some(folder), Some(keeper)) => match keeper.attach(folder) {
                Ok(guard) => Some(guard),
                Err(why) => {
                    eprintln!("{NO_NETWORK}: {why}");
                    None
                }
            },
            (None, Some(_)) => {
                eprintln!("{NO_NETWORK}: the container has no control group of its own");
                None
            }
            (_, None) => {
                eprintln!(
                    "{NO_NETWORK}: attaching the guard needs the host's administrator \
                     (CAP_NET_ADMIN and CAP_BPF), which this program does not have, or the \
                     program dsx-process-guard beside it"
                );
                None
            }
        };
        let network = guard.is_some();
        let group = folder
            .as_ref()
            .and_then(|folder| c_path(folder).ok())
            .filter(|folder| folder.as_bytes_with_nul().len() < GO_ROOM);
        let group = group
            .as_ref()
            .map_or(&[][..], |folder| folder.as_bytes_with_nul());
        // Whether the container is on the host's network, then its group's folder.
        let mut word = vec![u8::from(network)];
        word.extend_from_slice(group);
        // SAFETY: `word` is as long as it says; the end closes right after.
        let told = unsafe { libc::write(letting.as_raw_fd(), word.as_ptr().cast(), word.len()) };
        drop(letting);
        if told < 0 || told as usize != word.len() {
            return Err(Error::last_os_error());
        }
        if let Some(asking) = asking {
            let mut byte = 0u8;
            let asked = loop {
                // SAFETY: `byte` has room for the one byte asked for.
                let got = unsafe {
                    libc::read(asking.as_raw_fd(), std::ptr::from_mut(&mut byte).cast(), 1)
                };
                if got >= 0 || Error::last_os_error().kind() != ErrorKind::Interrupted {
                    break got == 1;
                }
            };
            // A process that ended before it asked says why over the report pipe below.
            if asked {
                if let Err(why) = give_ids(pid as libc::pid_t, &self) {
                    // The process ends as it reads the socket's end.
                    drop(asking);
                    let _ = contained.wait();
                    return Err(step_failed(Step::Maps as i32, why));
                }
                // SAFETY: one byte from a live value; the process reads it.
                let sent = unsafe { libc::write(asking.as_raw_fd(), [1u8].as_ptr().cast(), 1) };
                if sent != 1 {
                    let why = Error::last_os_error();
                    drop(asking);
                    let _ = contained.wait();
                    return Err(step_failed(Step::Maps as i32, why));
                }
            }
        }
        // The program's number, where it is not the process made here, and then the end of the
        // pipe as the program starts, or the step that failed.
        while let Some([step, value]) = next_word(&reading) {
            if step == PROGRAM {
                contained.id = value as u32;
                continue;
            }
            let _ = contained.wait();
            return Err(step_failed(step, Error::from_raw_os_error(value)));
        }
        let folder = folder.filter(|_| !group.is_empty());
        Ok((contained, folder, guard))
    }
}

/// The next word of a container's processes over the report pipe `reading`, or `None` at its
/// end, which comes as the program starts. Each is written at once and read at once.
fn next_word(reading: &OwnedFd) -> Option<[i32; 2]> {
    let mut words = [0i32; 2];
    loop {
        // SAFETY: `words` has room for the bytes asked for.
        let got = unsafe {
            libc::read(
                reading.as_raw_fd(),
                words.as_mut_ptr().cast(),
                std::mem::size_of_val(&words),
            )
        };
        if got < 0 && Error::last_os_error().kind() == ErrorKind::Interrupted {
            continue;
        }
        return (got == std::mem::size_of_val(&words) as isize).then_some(words);
    }
}

/// The error of a step of making a container that failed with `why`.
fn step_failed(step: i32, why: Error) -> Error {
    let what = STEPS.get(step as usize).copied().unwrap_or("the container");
    // Ubuntu 23.10 and later give a program without an AppArmor profile that allows user
    // namespaces one with no privilege in it, so writing its maps fails with EACCES; other
    // hosts refuse the namespace itself with EPERM.
    let refused = matches!(why.raw_os_error(), Some(libc::EPERM | libc::EACCES));
    let hint = if refused && step <= Step::Root as i32 {
        " (the host may keep this program from making user namespaces: on Ubuntu 23.10 and \
         later, AppArmor allows them only to a program whose profile says so, as the profile \
         DSA's package installs for its service does)"
    } else {
        ""
    };
    Error::new(why.kind(), format!("{what} failed: {why}{hint}"))
}

/// Gives the user namespace of another user's container process `pid` the user's own ids,
/// from this program, which is the host's administrator.
///
/// The process cannot write its maps itself: it became the user from root, which makes it
/// not dumpable, as it still holds a copy of this program's memory, and the files of a
/// process that is not dumpable in `/proc` are root's. Making it dumpable would let the user
/// read this program's memory through it until it runs a program again. The kernel lets the
/// maps be written from outside by the namespace's owner, or by a process with
/// `CAP_SYS_ADMIN`, which the service is not given. So this thread opens the three files as
/// the owner: the user as effective ids, whose namespace it is, and root as file system id,
/// whose files they are. The kernel checks the writes against whoever opened the files, so
/// the thread is itself again before it writes.
fn give_ids(pid: libc::pid_t, plan: &Plan) -> Result<()> {
    let folder = PathBuf::from(format!("/proc/{pid}"));
    let [setgroups, uid_map, gid_map] = as_user(plan.user, 0, || {
        let open = |name: &str| {
            std::fs::OpenOptions::new()
                .write(true)
                .open(folder.join(name))
        };
        Ok([open("setgroups")?, open("uid_map")?, open("gid_map")?])
    })?;
    // The user's groups stay as the host gave them: nothing inside may drop one to reach what
    // a group is refused. The group map is written after this, as the kernel asks.
    let write = |mut file: File, bytes: &[u8]| {
        use std::io::Write;
        file.write_all(bytes)
    };
    write(setgroups, b"deny")?;
    write(uid_map, &plan.uid_map)?;
    write(gid_map, &plan.gid_map)
}

/// The header of `capget` and `capset`.
#[repr(C)]
struct CapabilityHeader {
    version: u32,
    pid: libc::c_int,
}

/// One word of each capability set of `capget` and `capset`.
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct CapabilityWords {
    effective: u32,
    permitted: u32,
    inheritable: u32,
}

/// The version of `capget` and `capset` with two words for each set.
const CAPABILITY_VERSION: u32 = 0x2008_0522;

/// Runs `work` in this thread with `user`'s effective ids and `files` as file system id, and makes
/// the thread what it was afterwards. So it is the owner of a namespace `user` made, and may end
/// `user`'s programs.
///
/// The calls are the kernel's own, which change only the calling thread, where the C
/// library's would change every thread of the program. This program is root here, as only
/// the host's administrator starts another user's container.
fn as_user<T>(user: User, files: libc::uid_t, work: impl FnOnce() -> Result<T>) -> Result<T> {
    let header = CapabilityHeader {
        version: CAPABILITY_VERSION,
        pid: 0,
    };
    let mut capabilities = [CapabilityWords::default(); 2];
    // SAFETY: a whole header and room for both words of each set.
    if unsafe {
        libc::syscall(
            libc::SYS_capget,
            std::ptr::from_ref(&header),
            capabilities.as_mut_ptr(),
        )
    } != 0
    {
        return Err(Error::last_os_error());
    }
    // SAFETY: plain calls about this thread.
    let (uid, gid) = unsafe { (libc::geteuid(), libc::getegid()) };
    let keep = libc::uid_t::MAX;
    // SAFETY: plain calls about this thread. The group goes first, while the thread may still
    // change it.
    if unsafe { libc::syscall(libc::SYS_setresgid, keep, user.gid, keep) } != 0 {
        return Err(Error::last_os_error());
    }
    // SAFETY: as above.
    let became = unsafe { libc::syscall(libc::SYS_setresuid, keep, user.uid, keep) } == 0;
    // SAFETY: as above. The call answers with the file system id the thread had, so the second
    // one, which changes nothing, says the id it has now.
    let files_as_said = became
        && unsafe {
            libc::syscall(libc::SYS_setfsuid, files);
            libc::syscall(libc::SYS_setfsuid, keep) == libc::c_long::from(files)
        };
    let result = if !became {
        Err(Error::last_os_error())
    } else if !files_as_said {
        Err(Error::new(
            ErrorKind::PermissionDenied,
            "this thread could not take the file system id it needs",
        ))
    } else {
        work()
    };
    // SAFETY: plain calls about this thread, which takes back the ids and capabilities it had.
    // Its real and saved ids stayed root's, which lets it.
    let back = unsafe {
        libc::syscall(libc::SYS_setresuid, keep, uid, keep) == 0
            && libc::syscall(libc::SYS_setresgid, keep, gid, keep) == 0
            && libc::syscall(
                libc::SYS_capset,
                std::ptr::from_ref(&header),
                capabilities.as_ptr(),
            ) == 0
    };
    if !back {
        // A thread of the host's service left as another user is worse than no service.
        eprintln!(
            "this thread could not become the host's administrator again after acting as a \
             container's user: {}",
            Error::last_os_error()
        );
        std::process::abort();
    }
    result
}

/// `struct clone_args` of its first version.
#[repr(C)]
struct CloneArgs {
    flags: u64,
    pidfd: u64,
    child_tid: u64,
    parent_tid: u64,
    exit_signal: u64,
    stack: u64,
    stack_size: u64,
    tls: u64,
}

/// The groups the host gives `user`.
fn groups_of(user: User) -> Result<Vec<libc::gid_t>> {
    // SAFETY: plain values; the entry is read before any other call of this thread's.
    let entry = unsafe { libc::getpwuid(user.uid) };
    if entry.is_null() {
        return Err(Error::new(
            ErrorKind::NotFound,
            "the host knows no such user",
        ));
    }
    // SAFETY: the entry the call above gave.
    let name = unsafe { (*entry).pw_name };
    let mut count: libc::c_int = 64;
    loop {
        let mut groups = vec![0 as libc::gid_t; count as usize];
        // SAFETY: `groups` has room for `count` ids.
        let found = unsafe { libc::getgrouplist(name, user.gid, groups.as_mut_ptr(), &mut count) };
        if found >= 0 {
            groups.truncate(count as usize);
            return Ok(groups);
        }
        if count > 65_536 {
            return Err(Error::other("the user is in too many groups"));
        }
    }
}

/// The steps of making a container, in order, by what the process tells when one fails.
#[derive(Clone, Copy)]
enum Step {
    User,
    Namespaces,
    Maps,
    Root,
    Places,
    Proc,
    Pivot,
    Rules,
    Filter,
    Io,
    Exec,
    Group,
}

const STEPS: &[&str] = &[
    "taking the container's user",
    "making the container's namespaces",
    "giving the container the user's ids",
    "making the container's root",
    "showing the container its files",
    "giving the container its own /proc",
    "entering the container's root",
    "setting the container's Landlock rules",
    "setting the container's calls",
    "giving the program its input and output",
    "starting the program",
    "waiting to join the container's control group",
];

/// In place of a step, for the word that says the program's number as the host's programs know
/// it: the program itself, in a PID namespace of its own, only knows that it is 1 there.
const PROGRAM: i32 = -1;

/// Tells the parent which step failed, with the host's error, and ends the process.
///
/// # Safety
///
/// Called in the container's process only.
unsafe fn fail(report: i32, step: Step) -> ! {
    // SAFETY: plain calls of a process that ends here.
    unsafe {
        let words = [step as i32, *libc::__errno_location()];
        libc::write(report, words.as_ptr().cast(), std::mem::size_of_val(&words));
        libc::_exit(127)
    }
}

fn check(result: libc::c_long) -> bool {
    result >= 0
}

/// Writes `bytes` into the file `path`, as the process makes its maps.
///
/// # Safety
///
/// Called in the container's process only.
unsafe fn write_file(path: &[u8], bytes: &[u8]) -> bool {
    // SAFETY: `path` ends in a zero byte; the caller's contract.
    unsafe {
        let fd = libc::open(path.as_ptr().cast(), libc::O_WRONLY | libc::O_CLOEXEC);
        if fd < 0 {
            return false;
        }
        let done = libc::write(fd, bytes.as_ptr().cast(), bytes.len()) == bytes.len() as isize;
        libc::close(fd);
        done
    }
}

/// Closes every descriptor of this process but its input and outputs and those in `kept`, which
/// are in order.
///
/// # Safety
///
/// Nothing in this process uses any other descriptor afterwards. Only plain calls.
unsafe fn close_others(kept: &[i32]) {
    let close = |from: i32, to: libc::c_uint| {
        if from as libc::c_uint <= to {
            // SAFETY: the caller's contract.
            unsafe { libc::syscall(libc::SYS_close_range, from, to, 0) };
        }
    };
    let mut from = 3;
    for &fd in kept.iter().filter(|&&fd| fd >= 3) {
        close(from, fd as libc::c_uint - 1);
        from = fd + 1;
    }
    close(from, libc::c_uint::MAX);
}

/// A copy of this process with this thread alone, made by the kernel's own call: 0 in the copy,
/// below 0 where there is none.
///
/// The C library's `fork` first takes every lock of its allocator. In the container's process,
/// itself a copy of the starter with one of its threads, a lock that another thread held at that
/// moment is never let go.
///
/// # Safety
///
/// As [`child`].
unsafe fn forked() -> libc::pid_t {
    let args = CloneArgs {
        flags: 0,
        pidfd: 0,
        child_tid: 0,
        parent_tid: 0,
        exit_signal: libc::SIGCHLD as u64,
        stack: 0,
        stack_size: 0,
        tls: 0,
    };
    // SAFETY: `args` is a whole clone_args of its first version; the caller's contract.
    unsafe {
        libc::syscall(
            libc::SYS_clone3,
            std::ptr::from_ref(&args),
            std::mem::size_of::<CloneArgs>(),
        ) as libc::pid_t
    }
}

/// The new process: it becomes the user, makes the namespaces where it did not get them from
/// clone (`split`), and builds the container around itself, then runs the program.
///
/// Where it makes them, the program is a process of its own, and this one waits for it. On the
/// host's network it is the one that stays in the host's network namespace and makes the
/// program's sockets there.
///
/// Another user's process (`asking` is a socket) asks the starter for its ids over `asking`
/// once it made its user namespace, as it cannot write them itself (`give_ids`).
///
/// It is a copy of the starter, with a copy of each descriptor the starter has, and keeps those
/// in `kept` alone, in order.
///
/// # Safety
///
/// Called in the child of `clone3` without `CLONE_VM` only. Everything it uses was made before.
/// Until it runs a program, nothing here or in what it calls may allocate, format, log or call
/// anything of the C library that takes a lock: any other thread of the starter may have held that
/// lock when this copy was made, and is not in it to let go.
unsafe fn child(
    plan: &Plan,
    kept: &[i32],
    report: i32,
    waiting: i32,
    split: bool,
    asking: i32,
) -> ! {
    let other_user = asking >= 0;
    // SAFETY: the caller's contract; every call below is a plain system call.
    unsafe {
        // The program ends when whoever started it does.
        libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL, 0, 0, 0);
        // The starter's other threads may be starting containers now, and each of them waits
        // for the end of a pipe or a socket that this process has a copy of.
        close_others(kept);
        // Nothing runs until the process is in the container's control group, so everything it
        // starts is born there. The word to go says whether the container is on the host's
        // network, then the folder of the group. It is one read, and the pipe's end is not
        // waited for: another container that is started now may have a copy of the other end.
        let mut word = [0u8; GO_ROOM];
        let got = loop {
            let read = libc::read(waiting, word.as_mut_ptr().cast(), word.len());
            if read >= 0 {
                break read as usize;
            }
            if *libc::__errno_location() != libc::EINTR {
                fail(report, Step::Group);
            }
        };
        libc::close(waiting);
        let network = split && got > 0 && word[0] == 1;
        // A whole path ends in its zero byte; anything else is no group.
        let group = if got > 1 && word[got - 1] == 0 {
            &word[1..got]
        } else {
            &[][..]
        };
        // The program's end of the socket its filter's listener goes over.
        let mut handoff = -1;
        if split {
            // This process's own program, which it runs again once the program is forked from
            // it, so that it holds nothing of the starter's memory.
            let exe = libc::open(c"/proc/self/exe".as_ptr(), libc::O_PATH | libc::O_CLOEXEC);
            if other_user {
                let User { uid, gid } = plan.user;
                let groups = &plan.groups;
                // The kernel's own calls: the C library's would have its other threads change
                // too, whose list another thread of the starter may have locked.
                if libc::syscall(libc::SYS_setgroups, groups.len(), groups.as_ptr()) != 0
                    || libc::syscall(libc::SYS_setresgid, gid, gid, gid) != 0
                    || libc::syscall(libc::SYS_setresuid, uid, uid, uid) != 0
                {
                    fail(report, Step::User);
                }
                // A change of user forgets the signal asked for at the parent's end.
                libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL, 0, 0, 0);
            }
            // On the host's network, this process stays in the host's network namespace and
            // the program makes one of its own.
            let own_network = if network { 0 } else { libc::CLONE_NEWNET };
            if libc::unshare(
                libc::CLONE_NEWUSER | libc::CLONE_NEWNS | libc::CLONE_NEWIPC | own_network,
            ) != 0
            {
                fail(report, Step::Namespaces);
            }
            if other_user {
                ask_ids(asking, report);
            } else {
                maps(plan, report);
            }
            let mut ends = [-1; 2];
            if network
                && libc::socketpair(
                    libc::AF_UNIX,
                    libc::SOCK_SEQPACKET | libc::SOCK_CLOEXEC,
                    0,
                    ends.as_mut_ptr(),
                ) != 0
            {
                fail(report, Step::Namespaces);
            }
            // Closed by this process once it runs again, which the program waits for.
            let mut ready = [-1; 2];
            if libc::pipe2(ready.as_mut_ptr(), libc::O_CLOEXEC) != 0 {
                fail(report, Step::Namespaces);
            }
            // The PID namespace holds the processes made after it: the program is the first.
            if libc::unshare(libc::CLONE_NEWPID) != 0 {
                fail(report, Step::Namespaces);
            }
            let program = forked();
            if program < 0 {
                fail(report, Step::Namespaces);
            }
            if program > 0 {
                // This process makes the program's sockets, where it is on the host's network,
                // and ends as the program does, as a program of its own.
                //
                // It is outside the PID namespace the program is the first of, so the number it
                // has for the program is the host's. The starter reads it before anything the
                // program says, which waits for this process.
                let words = [PROGRAM, program];
                libc::write(report, words.as_ptr().cast(), std::mem::size_of_val(&words));
                libc::close(report);
                libc::close(ready[0]);
                if network {
                    libc::close(ends[1]);
                }
                first::become_first(exe, if network { ends[0] } else { -1 }, ready[1], program);
            }
            libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL, 0, 0, 0);
            // The container's root is built once the first process started again, as it needs
            // the host's files for that, and this process's root becomes the container's for
            // every process of their mount namespace.
            libc::close(ready[1]);
            if exe >= 0 {
                libc::close(exe);
            }
            let mut byte = 0u8;
            while libc::read(ready[0], std::ptr::from_mut(&mut byte).cast(), 1) < 0
                && *libc::__errno_location() == libc::EINTR
            {}
            libc::close(ready[0]);
            if network {
                libc::close(ends[0]);
                handoff = ends[1];
                if libc::unshare(libc::CLONE_NEWNET) != 0 {
                    fail(report, Step::Namespaces);
                }
            }
        } else {
            maps(plan, report);
        }
        build(plan, report, group, handoff)
    }
}

/// Gives the user namespace the user's own ids.
///
/// # Safety
///
/// Called in the container's process only, right after it made its user namespace.
unsafe fn maps(plan: &Plan, report: i32) {
    // SAFETY: the caller's contract.
    unsafe {
        if !write_file(b"/proc/self/setgroups\0", b"deny")
            || !write_file(b"/proc/self/uid_map\0", &plan.uid_map)
            || !write_file(b"/proc/self/gid_map\0", &plan.gid_map)
        {
            fail(report, Step::Maps);
        }
    }
}

/// Asks the starter over `asking` to give the user namespace the user's ids, and waits until
/// it did. The starter closes the socket instead where it could not.
///
/// # Safety
///
/// Called in another user's container process only, right after it made its user namespace.
unsafe fn ask_ids(asking: i32, report: i32) {
    // SAFETY: the caller's contract; one byte each way over a socket of the process's own.
    unsafe {
        let mut byte = 1u8;
        if libc::write(asking, std::ptr::from_ref(&byte).cast(), 1) != 1 {
            fail(report, Step::Maps);
        }
        let answered = loop {
            let got = libc::read(asking, std::ptr::from_mut(&mut byte).cast(), 1);
            if got >= 0 || *libc::__errno_location() != libc::EINTR {
                break got == 1;
            }
        };
        if !answered {
            fail(report, Step::Maps);
        }
        libc::close(asking);
    }
}

/// Builds the container's root, enters it, sets the rules and runs the program. On the host's
/// network (`handoff` is a socket), the filter's listener goes over `handoff` to the process
/// that makes the program's sockets.
///
/// # Safety
///
/// Called in the container's process only, in its namespaces.
unsafe fn build(plan: &Plan, report: i32, group: &[u8], handoff: i32) -> ! {
    // SAFETY: the caller's contract; every pointer is into `plan`, which lives until execve.
    unsafe {
        let none = std::ptr::null::<libc::c_char>();
        // Nothing done here reaches the host's mounts, and a drive that the host mounts later in
        // a folder that is shown is shown too.
        if libc::mount(
            none,
            c"/".as_ptr(),
            none,
            libc::MS_REC | libc::MS_SLAVE,
            std::ptr::null(),
        ) != 0
        {
            fail(report, Step::Root);
        }
        // Each file to show, opened again on this namespace's own copy of the host's mounts,
        // before the new root covers any of them. It has to be the file the plan opened.
        for (_, path, place) in &plan.places {
            if let Place::Bound { from, opened, .. } = place {
                let fd = libc::open(path.as_ptr(), libc::O_PATH | libc::O_CLOEXEC);
                if fd < 0 {
                    fail(report, Step::Places);
                }
                let mut was: libc::stat = std::mem::zeroed();
                let mut is: libc::stat = std::mem::zeroed();
                if libc::fstat(from.as_raw_fd(), &mut was) != 0 || libc::fstat(fd, &mut is) != 0 {
                    fail(report, Step::Places);
                }
                if was.st_dev != is.st_dev || was.st_ino != is.st_ino {
                    // Another file took its place since the plan was made.
                    *libc::__errno_location() = libc::ESTALE;
                    fail(report, Step::Places);
                }
                opened.set(fd);
            }
        }
        if let Some(later) = &plan.later {
            if !later.open() {
                fail(report, Step::Places);
            }
        }
        if libc::mount(
            c"dsx".as_ptr(),
            plan.root.as_ptr(),
            c"tmpfs".as_ptr(),
            libc::MS_NOSUID | libc::MS_NODEV,
            c"mode=0755".as_ptr().cast(),
        ) != 0
        {
            fail(report, Step::Root);
        }
        for folder in &plan.folders {
            if libc::mkdir(folder.as_ptr(), 0o755) != 0 && *libc::__errno_location() != libc::EEXIST
            {
                fail(report, Step::Root);
            }
            // `/dev` is a folder of its own, which stays writable when the root is made read
            // only: a node the host makes later is shown there.
            if folder.as_bytes() == plan.devices_at.as_bytes()
                && libc::mount(
                    c"dsx".as_ptr(),
                    folder.as_ptr(),
                    c"tmpfs".as_ptr(),
                    libc::MS_NOSUID | libc::MS_NOEXEC,
                    c"mode=0755".as_ptr().cast(),
                ) != 0
            {
                fail(report, Step::Root);
            }
            // The user's runtime folder is one of its own too, for what their next session has.
            if let Some(session) = &plan.session {
                if folder.as_bytes() == session.folder_at.as_bytes()
                    && libc::mount(
                        c"dsx".as_ptr(),
                        folder.as_ptr(),
                        c"tmpfs".as_ptr(),
                        libc::MS_NOSUID | libc::MS_NODEV | libc::MS_NOEXEC,
                        c"mode=0700".as_ptr().cast(),
                    ) != 0
                {
                    fail(report, Step::Root);
                }
            }
            if let Some(later) = &plan.later {
                if folder.as_bytes() == later.above_at.as_bytes() && !later.make() {
                    fail(report, Step::Root);
                }
            }
        }
        let mut source = [0u8; 32];
        for (inside, _, place) in &plan.places {
            match place {
                Place::Link(to) => {
                    if libc::symlink(to.as_ptr(), inside.as_ptr()) != 0 {
                        fail(report, Step::Places);
                    }
                }
                Place::Bound {
                    opened,
                    writable,
                    locked,
                    file,
                    ..
                } => {
                    if *file {
                        let fd = libc::open(
                            inside.as_ptr(),
                            libc::O_CREAT | libc::O_WRONLY | libc::O_CLOEXEC,
                            0o644,
                        );
                        if fd < 0 {
                            fail(report, Step::Places);
                        }
                        libc::close(fd);
                    }
                    fd_path(&mut source, opened.get());
                    if libc::mount(
                        source.as_ptr().cast(),
                        inside.as_ptr(),
                        none,
                        libc::MS_BIND | libc::MS_REC,
                        std::ptr::null(),
                    ) != 0
                    {
                        fail(report, Step::Places);
                    }
                    if !*writable
                        && libc::mount(
                            none,
                            inside.as_ptr(),
                            none,
                            libc::MS_REMOUNT | libc::MS_BIND | libc::MS_RDONLY | locked,
                            std::ptr::null(),
                        ) != 0
                    {
                        fail(report, Step::Places);
                    }
                }
            }
        }
        // The host's `/dev`, which a node the host makes later is shown from. No Landlock rule
        // lets a program inside open or list anything there. Its own mounts come with it, as a
        // user namespace may not bind a mount without the mounts it holds.
        let host_devices = libc::open(c"/dev".as_ptr(), libc::O_PATH | libc::O_CLOEXEC);
        fd_path(&mut source, host_devices);
        if host_devices < 0
            || libc::mkdir(plan.host_devices_at.as_ptr(), 0o700) != 0
            || libc::mount(
                source.as_ptr().cast(),
                plan.host_devices_at.as_ptr(),
                none,
                libc::MS_BIND | libc::MS_REC,
                std::ptr::null(),
            ) != 0
        {
            fail(report, Step::Places);
        }
        libc::close(host_devices);
        // The host's runtime folders, which what a session gains later is shown from.
        if let Some(session) = &plan.session {
            if !session.hold() {
                fail(report, Step::Places);
            }
        }
        if let Some(later) = &plan.later {
            if !later.hold() {
                fail(report, Step::Places);
            }
        }
        // Mounted while the host's /proc is still there to show the host lets it be.
        if libc::mount(
            c"proc".as_ptr(),
            plan.proc_at.as_ptr(),
            c"proc".as_ptr(),
            libc::MS_NOSUID | libc::MS_NODEV | libc::MS_NOEXEC,
            std::ptr::null(),
        ) != 0
        {
            fail(report, Step::Proc);
        }
        if libc::mount(
            c"dsx".as_ptr(),
            plan.tmp_at.as_ptr(),
            c"tmpfs".as_ptr(),
            libc::MS_NOSUID | libc::MS_NODEV,
            c"mode=1777".as_ptr().cast(),
        ) != 0
        {
            fail(report, Step::Root);
        }
        if let Some(memory_at) = &plan.memory_at {
            if libc::mount(
                c"dsx".as_ptr(),
                memory_at.as_ptr(),
                c"tmpfs".as_ptr(),
                libc::MS_NOSUID | libc::MS_NODEV,
                c"mode=0700,size=0,huge=never".as_ptr().cast(),
            ) != 0
            {
                fail(report, Step::Root);
            }
        }
        // The root becomes the container's, and the host's goes from the namespace.
        if libc::chdir(plan.root.as_ptr()) != 0
            || !check(libc::syscall(
                libc::SYS_pivot_root,
                c".".as_ptr(),
                c".".as_ptr(),
            ))
            || libc::umount2(c".".as_ptr(), libc::MNT_DETACH) != 0
            || libc::mount(
                none,
                c"/".as_ptr(),
                none,
                libc::MS_REMOUNT
                    | libc::MS_BIND
                    | libc::MS_RDONLY
                    | libc::MS_NOSUID
                    | libc::MS_NODEV,
                std::ptr::null(),
            ) != 0
            || libc::chdir(plan.folder.as_ptr()) != 0
        {
            fail(report, Step::Pivot);
        }
        if libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) != 0 {
            fail(report, Step::Rules);
        }
        rules(plan, report, group);
        let network = handoff >= 0;
        let filter = if network {
            &plan.host_filter
        } else {
            &plan.filter
        };
        let program = libc::sock_fprog {
            len: filter.len() as u16,
            filter: filter.as_ptr().cast_mut(),
        };
        let flags = if network { sockets::NEW_LISTENER } else { 0 };
        let listener = libc::syscall(
            libc::SYS_seccomp,
            libc::SECCOMP_SET_MODE_FILTER,
            flags,
            std::ptr::from_ref(&program),
        );
        if listener < 0 {
            fail(report, Step::Filter);
        }
        if network {
            // The listener is the other process's alone: this one and the program let it go.
            if !sockets::send(handoff, listener as i32) {
                fail(report, Step::Filter);
            }
            libc::close(listener as i32);
            libc::close(handoff);
        }
        if let Some((input, output)) = plan.io {
            if libc::dup2(input, 0) < 0 || libc::dup2(output, 1) < 0 || libc::dup2(output, 2) < 0 {
                fail(report, Step::Io);
            }
        }
        // No descriptor of this process's but the three, and the socket pressure files are
        // opened over, goes into the program.
        libc::syscall(
            libc::SYS_close_range,
            3u32,
            u32::MAX,
            libc::CLOSE_RANGE_CLOEXEC,
        );
        if let Some(opener) = plan.opener {
            if libc::fcntl(opener, libc::F_SETFD, 0) != 0 {
                fail(report, Step::Io);
            }
        }
        libc::execve(
            plan.program.as_ptr(),
            plan.argv.as_ptr(),
            plan.envp.as_ptr(),
        );
        fail(report, Step::Exec)
    }
}

/// Writes `/proc/self/fd/<fd>` and a zero byte into `into`.
fn fd_path(into: &mut [u8; 32], fd: i32) {
    let prefix = b"/proc/self/fd/";
    into[..prefix.len()].copy_from_slice(prefix);
    let mut digits = [0u8; 10];
    let mut count = 0;
    let mut left = fd.max(0) as u32;
    loop {
        digits[count] = b'0' + (left % 10) as u8;
        count += 1;
        left /= 10;
        if left == 0 {
            break;
        }
    }
    for (place, digit) in digits[..count].iter().rev().enumerate() {
        into[prefix.len() + place] = *digit;
    }
    into[prefix.len() + count] = 0;
}

/// Sets the container's Landlock rules: what was shown inside may be read, or written where the
/// container was let in to write, and nothing else; no signal and no abstract socket reaches out.
///
/// # Safety
///
/// Called in the container's process only, inside its root.
unsafe fn rules(plan: &Plan, report: i32, group: &[u8]) {
    use landlock::*;
    // SAFETY: the caller's contract; the structures are this frame's own.
    unsafe {
        let handled = handled(plan.abi);
        let attr = RulesetAttr {
            handled_access_fs: handled,
            handled_access_net: 0,
            scoped: if plan.abi >= SCOPED_ABI {
                SCOPE_ABSTRACT_UNIX_SOCKET | SCOPE_SIGNAL
            } else {
                0
            },
        };
        let ruleset = libc::syscall(
            libc::SYS_landlock_create_ruleset,
            std::ptr::from_ref(&attr),
            attr_size(plan.abi),
            0u32,
        ) as i32;
        if ruleset < 0 {
            fail(report, Step::Rules);
        }
        let add = |path: *const libc::c_char, rights: u64, report: i32| {
            let fd = libc::open(path, libc::O_PATH | libc::O_CLOEXEC);
            if fd < 0 {
                fail(report, Step::Rules);
            }
            let mut stat: libc::stat = std::mem::zeroed();
            libc::fstat(fd, &mut stat);
            let file = stat.st_mode & libc::S_IFMT != libc::S_IFDIR;
            let rule = PathBeneath {
                allowed_access: rights & handled & if file { OF_A_FILE } else { u64::MAX },
                parent_fd: fd,
            };
            if libc::syscall(
                libc::SYS_landlock_add_rule,
                ruleset,
                RULE_PATH_BENEATH,
                std::ptr::from_ref(&rule),
                0u32,
            ) != 0
            {
                fail(report, Step::Rules);
            }
            libc::close(fd);
        };
        let read = EXECUTE | READ_FILE | READ_DIR;
        for (_, path, place) in &plan.places {
            match place {
                Place::Bound {
                    writable: true,
                    file: true,
                    ..
                } => add(
                    path.as_ptr(),
                    READ_FILE | WRITE_FILE | TRUNCATE | IOCTL_DEV,
                    report,
                ),
                // Whom a socket lets in is its program's to say; Landlock has no rule for it.
                Place::Bound { sockets: true, .. } => add(path.as_ptr(), MAKE_SOCK, report),
                Place::Bound { writable: true, .. } => add(path.as_ptr(), u64::MAX, report),
                Place::Bound { .. } => add(path.as_ptr(), read, report),
                Place::Link(_) => {}
            }
        }
        // The devices of `/dev`, those shown at the start and those the host makes later: used,
        // and listed, but nothing made or removed there.
        add(
            c"/dev".as_ptr(),
            READ_FILE | WRITE_FILE | READ_DIR | TRUNCATE | IOCTL_DEV,
            report,
        );
        // The user's runtime folder, which holds only what is shown of their session: a rule
        // for it holds for what is shown there later too.
        if let Some(session) = &plan.session {
            add(session.folder.as_ptr(), READ_FILE | READ_DIR, report);
        }
        // What the folders that come and go are in, which holds only those: a rule for it holds for
        // what is shown there later too. The host lets nobody change the folder itself.
        if let Some(later) = &plan.later {
            add(later.path.as_ptr(), u64::MAX, report);
        }
        add(c"/proc".as_ptr(), READ_FILE | READ_DIR, report);
        add(c"/tmp".as_ptr(), u64::MAX, report);
        if plan.memory_at.is_some() {
            add(MEMORY_PLACE.as_ptr(), u64::MAX, report);
        }
        // The container's control group, whose pressure file the kernel's process writes its
        // trigger to: shown read only with the rest of `/sys`, written to here alone.
        if !group.is_empty() {
            add(
                group.as_ptr().cast(),
                READ_FILE | READ_DIR | WRITE_FILE,
                report,
            );
        }
        if libc::syscall(libc::SYS_landlock_restrict_self, ruleset, 0u32) != 0 {
            fail(report, Step::Rules);
        }
        libc::close(ruleset);
    }
}

/// The calls a program inside makes: the kernel's process and every guest process. A call not
/// named fails with ENOSYS, as one the host's kernel does not have; a program that tries a newer
/// one first (clone3) goes on with the older. A call that may make namespaces (clone with
/// CLONE_NEW*), inject input into a terminal (TIOCSTI) or open a socket other than a local, IPv4
/// or IPv6 one fails the same way.
///
/// On the host's network (`host_network`), the making of an IPv4, IPv6 or routing socket waits
/// for the process outside the network namespace to make it ([`sockets`]), which refuses a
/// routing socket of another protocol the same way. A multicast datagram is never looped back
/// to the host's sockets ([`sockets::serve`] turns that off), so the option is refused.
fn allowlist(host_network: bool) -> Vec<libc::sock_filter> {
    #[cfg(target_arch = "x86_64")]
    const ARCH: u32 = 0xc000_003e;
    #[cfg(target_arch = "aarch64")]
    const ARCH: u32 = 0xc000_00b7;
    const RET_ALLOW: u32 = 0x7fff_0000;
    const RET_ENOSYS: u32 = 0x0005_0000 | libc::ENOSYS as u32;
    const RET_KILL_PROCESS: u32 = 0x8000_0000;
    const RET_NO_OPTION: u32 = 0x0005_0000 | libc::ENOPROTOOPT as u32;
    const NR: u32 = 0;
    const ARCH_AT: u32 = 4;
    const ARG0: u32 = 16;
    const ARG1: u32 = 24;
    const ARG2: u32 = 32;
    let ld = |at: u32| libc::sock_filter {
        code: (libc::BPF_LD | libc::BPF_W | libc::BPF_ABS) as u16,
        jt: 0,
        jf: 0,
        k: at,
    };
    let ret = |verdict: u32| libc::sock_filter {
        code: (libc::BPF_RET | libc::BPF_K) as u16,
        jt: 0,
        jf: 0,
        k: verdict,
    };
    let jump = |op: u32, k: u32, jt: u8, jf: u8| libc::sock_filter {
        code: (libc::BPF_JMP | op | libc::BPF_K) as u16,
        jt,
        jf,
        k,
    };
    let mut filter = vec![
        ld(ARCH_AT),
        jump(libc::BPF_JEQ, ARCH, 1, 0),
        ret(RET_KILL_PROCESS),
        ld(NR),
    ];
    #[cfg(target_arch = "x86_64")]
    {
        // x32's calls: none.
        filter.push(jump(libc::BPF_JSET, 0x4000_0000, 0, 1));
        filter.push(ret(RET_ENOSYS));
    }
    for &number in ALLOWED {
        filter.push(jump(libc::BPF_JEQ, number as u32, 0, 1));
        filter.push(ret(RET_ALLOW));
    }
    // clone, with no flag that makes a namespace.
    let namespaces = (libc::CLONE_NEWUSER
        | libc::CLONE_NEWNS
        | libc::CLONE_NEWPID
        | libc::CLONE_NEWNET
        | libc::CLONE_NEWIPC
        | libc::CLONE_NEWUTS
        | libc::CLONE_NEWCGROUP) as u32;
    filter.extend([
        jump(libc::BPF_JEQ, libc::SYS_clone as u32, 0, 4),
        ld(ARG0),
        jump(libc::BPF_JSET, namespaces, 0, 1),
        ret(RET_ENOSYS),
        ret(RET_ALLOW),
    ]);
    // ioctl, but not TIOCSTI.
    filter.extend([
        jump(libc::BPF_JEQ, libc::SYS_ioctl as u32, 0, 4),
        ld(ARG1),
        jump(libc::BPF_JEQ, libc::TIOCSTI as u32, 0, 1),
        ret(RET_ENOSYS),
        ret(RET_ALLOW),
    ]);
    // userfaultfd, for the faults of the program's own code alone: a guest process gives the kernel's
    // its memory with it before the guest's code runs. A fault of the host's kernel never waits for
    // whoever has it.
    let user_mode_only = libc::O_CLOEXEC | dsx_memory::outside::USER_MODE_ONLY;
    filter.extend([
        jump(libc::BPF_JEQ, libc::SYS_userfaultfd as u32, 0, 4),
        ld(ARG0),
        jump(libc::BPF_JEQ, user_mode_only as u32, 0, 1),
        ret(RET_ALLOW),
        ret(RET_ENOSYS),
    ]);
    // setsockopt, but not to loop multicast back (IP_MULTICAST_LOOP, IPV6_MULTICAST_LOOP).
    filter.extend([
        jump(libc::BPF_JEQ, libc::SYS_setsockopt as u32, 0, 9),
        ld(ARG1),
        jump(libc::BPF_JEQ, libc::IPPROTO_IP as u32, 0, 2),
        ld(ARG2),
        jump(libc::BPF_JEQ, libc::IP_MULTICAST_LOOP as u32, 4, 3),
        jump(libc::BPF_JEQ, libc::IPPROTO_IPV6 as u32, 0, 2),
        ld(ARG2),
        jump(libc::BPF_JEQ, libc::IPV6_MULTICAST_LOOP as u32, 1, 0),
        ret(RET_ALLOW),
        ret(RET_NO_OPTION),
    ]);
    // socket on the host's network: a local one here, an IPv4, IPv6 or routing one made
    // outside.
    if host_network {
        filter.extend([
            jump(libc::BPF_JEQ, libc::SYS_socket as u32, 0, 8),
            ld(ARG0),
            jump(libc::BPF_JEQ, libc::AF_UNIX as u32, 4, 0),
            jump(libc::BPF_JEQ, libc::AF_INET as u32, 4, 0),
            jump(libc::BPF_JEQ, libc::AF_INET6 as u32, 3, 0),
            jump(libc::BPF_JEQ, libc::AF_NETLINK as u32, 2, 0),
            ret(RET_ENOSYS),
            ret(RET_ALLOW),
            ret(sockets::RET_USER_NOTIF),
        ]);
    }
    // socket (with a network of its own) and socketpair, of the local, IPv4 and IPv6 families.
    for number in [libc::SYS_socket, libc::SYS_socketpair] {
        filter.extend([
            jump(libc::BPF_JEQ, number as u32, 0, 6),
            ld(ARG0),
            jump(libc::BPF_JEQ, libc::AF_UNIX as u32, 2, 0),
            jump(libc::BPF_JEQ, libc::AF_INET as u32, 1, 0),
            jump(libc::BPF_JEQ, libc::AF_INET6 as u32, 0, 1),
            ret(RET_ALLOW),
            ret(RET_ENOSYS),
        ]);
    }
    filter.push(ret(RET_ENOSYS));
    filter
}

/// Every call a program inside may make whatever its arguments.
const ALLOWED: &[libc::c_long] = &[
    // Files and descriptors.
    libc::SYS_read,
    libc::SYS_write,
    libc::SYS_readv,
    libc::SYS_writev,
    libc::SYS_pread64,
    libc::SYS_pwrite64,
    libc::SYS_preadv,
    libc::SYS_pwritev,
    libc::SYS_preadv2,
    libc::SYS_pwritev2,
    libc::SYS_close,
    libc::SYS_close_range,
    libc::SYS_openat,
    libc::SYS_openat2,
    libc::SYS_lseek,
    libc::SYS_fstat,
    libc::SYS_newfstatat,
    libc::SYS_statx,
    libc::SYS_statfs,
    libc::SYS_fstatfs,
    libc::SYS_faccessat,
    libc::SYS_faccessat2,
    libc::SYS_getdents64,
    libc::SYS_readlinkat,
    libc::SYS_mkdirat,
    libc::SYS_unlinkat,
    // The C library makes renameat of a renameat2 without flags.
    libc::SYS_renameat,
    libc::SYS_renameat2,
    libc::SYS_linkat,
    libc::SYS_symlinkat,
    libc::SYS_fchmod,
    libc::SYS_fchmodat,
    libc::SYS_fchown,
    libc::SYS_fchownat,
    libc::SYS_utimensat,
    libc::SYS_ftruncate,
    libc::SYS_truncate,
    libc::SYS_fadvise64,
    libc::SYS_readahead,
    libc::SYS_getxattr,
    libc::SYS_lgetxattr,
    libc::SYS_fgetxattr,
    libc::SYS_listxattr,
    libc::SYS_llistxattr,
    libc::SYS_flistxattr,
    libc::SYS_setxattr,
    libc::SYS_lsetxattr,
    libc::SYS_fsetxattr,
    libc::SYS_removexattr,
    libc::SYS_lremovexattr,
    libc::SYS_fremovexattr,
    libc::SYS_fallocate,
    libc::SYS_fsync,
    libc::SYS_fdatasync,
    libc::SYS_sync_file_range,
    libc::SYS_flock,
    libc::SYS_fcntl,
    libc::SYS_dup,
    libc::SYS_dup3,
    libc::SYS_pipe2,
    libc::SYS_copy_file_range,
    libc::SYS_sendfile,
    libc::SYS_splice,
    libc::SYS_tee,
    libc::SYS_getcwd,
    libc::SYS_chdir,
    libc::SYS_fchdir,
    libc::SYS_umask,
    libc::SYS_memfd_create,
    libc::SYS_inotify_init1,
    libc::SYS_inotify_add_watch,
    libc::SYS_inotify_rm_watch,
    libc::SYS_eventfd2,
    libc::SYS_timerfd_create,
    libc::SYS_timerfd_settime,
    libc::SYS_timerfd_gettime,
    libc::SYS_signalfd4,
    libc::SYS_epoll_create1,
    libc::SYS_epoll_ctl,
    libc::SYS_epoll_pwait,
    libc::SYS_epoll_pwait2,
    libc::SYS_ppoll,
    libc::SYS_pselect6,
    // Acting as the user for a file of a host folder.
    libc::SYS_setfsuid,
    libc::SYS_setfsgid,
    libc::SYS_setgroups,
    libc::SYS_getgroups,
    // Memory.
    libc::SYS_mmap,
    libc::SYS_munmap,
    libc::SYS_mprotect,
    libc::SYS_mremap,
    libc::SYS_madvise,
    libc::SYS_process_madvise,
    libc::SYS_mincore,
    libc::SYS_msync,
    libc::SYS_brk,
    libc::SYS_membarrier,
    libc::SYS_mlock,
    libc::SYS_mlock2,
    libc::SYS_munlock,
    libc::SYS_mbind,
    libc::SYS_get_mempolicy,
    libc::SYS_set_mempolicy,
    libc::SYS_process_vm_readv,
    libc::SYS_process_vm_writev,
    // Threads, processes and signals, all inside: the PID namespace shows no other.
    libc::SYS_execve,
    libc::SYS_exit,
    libc::SYS_exit_group,
    libc::SYS_wait4,
    libc::SYS_waitid,
    libc::SYS_kill,
    libc::SYS_tkill,
    libc::SYS_tgkill,
    libc::SYS_pidfd_open,
    libc::SYS_pidfd_send_signal,
    libc::SYS_pidfd_getfd,
    libc::SYS_rt_sigaction,
    libc::SYS_rt_sigprocmask,
    libc::SYS_rt_sigreturn,
    libc::SYS_rt_sigsuspend,
    libc::SYS_rt_sigtimedwait,
    libc::SYS_rt_sigpending,
    libc::SYS_rt_sigqueueinfo,
    libc::SYS_rt_tgsigqueueinfo,
    libc::SYS_sigaltstack,
    libc::SYS_futex,
    libc::SYS_futex_waitv,
    libc::SYS_set_robust_list,
    libc::SYS_get_robust_list,
    libc::SYS_set_tid_address,
    libc::SYS_rseq,
    libc::SYS_restart_syscall,
    libc::SYS_prctl,
    libc::SYS_seccomp,
    libc::SYS_landlock_create_ruleset,
    libc::SYS_landlock_add_rule,
    libc::SYS_landlock_restrict_self,
    libc::SYS_getpid,
    libc::SYS_gettid,
    libc::SYS_getppid,
    libc::SYS_getuid,
    libc::SYS_geteuid,
    libc::SYS_getgid,
    libc::SYS_getegid,
    libc::SYS_getresuid,
    libc::SYS_getresgid,
    libc::SYS_getpgid,
    libc::SYS_getsid,
    libc::SYS_setsid,
    libc::SYS_setpgid,
    libc::SYS_capget,
    libc::SYS_getrlimit,
    libc::SYS_setrlimit,
    libc::SYS_prlimit64,
    libc::SYS_getrusage,
    libc::SYS_times,
    libc::SYS_uname,
    libc::SYS_sysinfo,
    libc::SYS_getrandom,
    // The scheduler.
    libc::SYS_sched_yield,
    libc::SYS_sched_getaffinity,
    libc::SYS_sched_setaffinity,
    libc::SYS_sched_getparam,
    libc::SYS_sched_setparam,
    libc::SYS_sched_getscheduler,
    libc::SYS_sched_setscheduler,
    libc::SYS_sched_getattr,
    libc::SYS_sched_setattr,
    libc::SYS_sched_get_priority_max,
    libc::SYS_sched_get_priority_min,
    libc::SYS_getpriority,
    libc::SYS_setpriority,
    libc::SYS_ioprio_get,
    libc::SYS_ioprio_set,
    libc::SYS_getcpu,
    // Time: read, and waited on, never set.
    libc::SYS_clock_gettime,
    libc::SYS_clock_getres,
    libc::SYS_clock_nanosleep,
    libc::SYS_nanosleep,
    libc::SYS_gettimeofday,
    libc::SYS_timer_create,
    libc::SYS_timer_settime,
    libc::SYS_timer_gettime,
    libc::SYS_timer_getoverrun,
    libc::SYS_timer_delete,
    libc::SYS_getitimer,
    libc::SYS_setitimer,
    // Sockets: local ones, and those the host hands in.
    libc::SYS_connect,
    libc::SYS_bind,
    libc::SYS_listen,
    libc::SYS_accept4,
    libc::SYS_shutdown,
    libc::SYS_sendto,
    libc::SYS_recvfrom,
    libc::SYS_sendmsg,
    libc::SYS_recvmsg,
    libc::SYS_sendmmsg,
    libc::SYS_recvmmsg,
    libc::SYS_getsockname,
    libc::SYS_getpeername,
    libc::SYS_getsockopt,
    // The older forms of the calls above, which x86-64 programs still make.
    #[cfg(target_arch = "x86_64")]
    libc::SYS_open,
    #[cfg(target_arch = "x86_64")]
    libc::SYS_stat,
    #[cfg(target_arch = "x86_64")]
    libc::SYS_lstat,
    #[cfg(target_arch = "x86_64")]
    libc::SYS_access,
    #[cfg(target_arch = "x86_64")]
    libc::SYS_readlink,
    #[cfg(target_arch = "x86_64")]
    libc::SYS_mkdir,
    #[cfg(target_arch = "x86_64")]
    libc::SYS_rmdir,
    #[cfg(target_arch = "x86_64")]
    libc::SYS_unlink,
    #[cfg(target_arch = "x86_64")]
    libc::SYS_rename,
    #[cfg(target_arch = "x86_64")]
    libc::SYS_dup2,
    #[cfg(target_arch = "x86_64")]
    libc::SYS_pipe,
    #[cfg(target_arch = "x86_64")]
    libc::SYS_poll,
    #[cfg(target_arch = "x86_64")]
    libc::SYS_select,
    #[cfg(target_arch = "x86_64")]
    libc::SYS_epoll_wait,
    #[cfg(target_arch = "x86_64")]
    libc::SYS_epoll_create,
    #[cfg(target_arch = "x86_64")]
    libc::SYS_eventfd,
    #[cfg(target_arch = "x86_64")]
    libc::SYS_accept,
    #[cfg(target_arch = "x86_64")]
    libc::SYS_arch_prctl,
    #[cfg(target_arch = "x86_64")]
    libc::SYS_time,
    #[cfg(target_arch = "x86_64")]
    libc::SYS_vfork,
    #[cfg(target_arch = "x86_64")]
    libc::SYS_fork,
    #[cfg(target_arch = "x86_64")]
    libc::SYS_getpgrp,
    #[cfg(target_arch = "x86_64")]
    libc::SYS_getdents,
    #[cfg(target_arch = "x86_64")]
    libc::SYS_chmod,
    #[cfg(target_arch = "x86_64")]
    libc::SYS_chown,
    #[cfg(target_arch = "x86_64")]
    libc::SYS_lchown,
    #[cfg(target_arch = "x86_64")]
    libc::SYS_creat,
    #[cfg(target_arch = "x86_64")]
    libc::SYS_link,
    #[cfg(target_arch = "x86_64")]
    libc::SYS_symlink,
    #[cfg(target_arch = "x86_64")]
    libc::SYS_alarm,
    #[cfg(target_arch = "x86_64")]
    libc::SYS_pause,
];

#[cfg(test)]
mod tests {
    use super::*;

    /// Nothing asks the host beforehand whether it allows user namespaces, so what a start that
    /// was refused says is all its user hears of it.
    #[test]
    fn fr2_a_host_that_refuses_user_namespaces_is_named_with_what_allows_them() {
        for (step, refusal) in [
            (Step::Maps, libc::EACCES),
            (Step::Maps, libc::EPERM),
            (Step::Root, libc::EPERM),
        ] {
            let why = step_failed(step as i32, Error::from_raw_os_error(refusal));
            assert_eq!(why.kind(), ErrorKind::PermissionDenied);
            let text = why.to_string();
            assert!(text.contains(STEPS[step as usize]), "{text}");
            assert!(text.contains("making user namespaces"), "{text}");
            assert!(
                text.contains("the profile DSA's package installs"),
                "{text}"
            );
        }
        // Another failure is not said to be the host's refusal.
        let full = step_failed(Step::Maps as i32, Error::from_raw_os_error(libc::ENOSPC));
        assert!(!full.to_string().contains("AppArmor"), "{full}");
    }

    /// What a container's process that did not run its program yet has of the starter's.
    #[test]
    fn fr49_a_containers_process_keeps_none_of_the_starters_other_descriptors() {
        let null = File::open("/dev/null").unwrap();
        // Places far from every other descriptor, two of them side by side.
        let at = [700, 701, 704, 705, 710];
        let had = at.map(|place| {
            // SAFETY: a copy of a descriptor of this test's, at a place nothing else has.
            let got = unsafe { libc::fcntl(null.as_raw_fd(), libc::F_DUPFD_CLOEXEC, place) };
            // SAFETY: made just now, and this test's own.
            unsafe { OwnedFd::from_raw_fd(got) }
        });
        assert_eq!(had.each_ref().map(|it| it.as_raw_fd()), at);
        let kept = [0, 701, 705];
        // SAFETY: the child runs only plain calls and ends.
        let pid = unsafe { libc::fork() };
        assert!(pid >= 0);
        if pid == 0 {
            // SAFETY: as above.
            unsafe {
                close_others(&kept);
                let mut left = 0;
                for (which, place) in at.iter().chain([&null.as_raw_fd()]).enumerate() {
                    if libc::fcntl(*place, libc::F_GETFD) >= 0 {
                        left |= 1 << which;
                    }
                }
                libc::_exit(left)
            }
        }
        let mut status = 0;
        // SAFETY: this test's own child.
        assert_eq!(unsafe { libc::waitpid(pid, &mut status, 0) }, pid);
        assert!(libc::WIFEXITED(status));
        assert_eq!(libc::WEXITSTATUS(status), 0b01010, "701 and 705 alone");
    }

    #[test]
    fn fr49_the_program_of_the_guest_processes_is_known_through_a_link() {
        let root = std::env::temp_dir().join(format!("dsx-guests-run-{}", std::process::id()));
        let (own, link) = (root.join("own"), root.join("link"));
        std::fs::create_dir_all(&own).unwrap();
        std::os::unix::fs::symlink(&own, &link).unwrap();
        std::fs::write(own.join("guest"), "").unwrap();
        let container = Container::open("dsx-test-guests-run").unwrap();
        container.guests_run(&link.join("guest")).unwrap();
        // As the host's kernel says in /proc what a process runs.
        let known = container.guests_run.lock().unwrap().clone();
        assert_eq!(known, Some(own.canonicalize().unwrap().join("guest")));
        // One that is not there is no program to trace the threads of.
        assert!(container.guests_run(&own.join("none")).is_err());
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn fr52_the_container_allows_no_call_that_reaches_past_it() {
        for denied in [
            libc::SYS_unshare,
            libc::SYS_setns,
            libc::SYS_mount,
            libc::SYS_umount2,
            libc::SYS_pivot_root,
            libc::SYS_chroot,
            libc::SYS_ptrace,
            libc::SYS_init_module,
            libc::SYS_finit_module,
            libc::SYS_bpf,
            libc::SYS_perf_event_open,
            libc::SYS_keyctl,
            libc::SYS_add_key,
            libc::SYS_request_key,
            libc::SYS_clock_settime,
            libc::SYS_settimeofday,
            libc::SYS_adjtimex,
            libc::SYS_userfaultfd,
            libc::SYS_open_by_handle_at,
            libc::SYS_personality,
            libc::SYS_clone3,
            libc::SYS_io_uring_setup,
            libc::SYS_kexec_load,
            libc::SYS_reboot,
            libc::SYS_swapon,
            libc::SYS_fsopen,
            libc::SYS_move_mount,
            libc::SYS_open_tree,
        ] {
            assert!(!ALLOWED.contains(&denied), "{denied} is allowed");
        }
    }

    #[test]
    fn fr52_every_jump_of_the_allowlist_stays_inside_it() {
        for host_network in [false, true] {
            let filter = allowlist(host_network);
            assert!(filter.len() <= 4096);
            for (at, instruction) in filter.iter().enumerate() {
                if u32::from(instruction.code) & 0x07 == libc::BPF_JMP {
                    let far = at + 1 + usize::from(instruction.jt.max(instruction.jf));
                    assert!(far < filter.len(), "a jump at {at} leaves the filter");
                }
            }
            let last = filter.last().unwrap();
            assert_eq!(u32::from(last.code), libc::BPF_RET | libc::BPF_K);
        }
    }

    /// What the allowlist answers a call of `number` with `arguments`, run as the host's kernel
    /// runs a classic BPF filter, for the operations it uses.
    fn verdict(filter: &[libc::sock_filter], number: libc::c_long, arguments: [u64; 6]) -> u32 {
        #[cfg(target_arch = "x86_64")]
        const ARCH: u32 = 0xc000_003e;
        #[cfg(target_arch = "aarch64")]
        const ARCH: u32 = 0xc000_00b7;
        let word = |at: u32| -> u32 {
            match at {
                0 => number as u32,
                4 => ARCH,
                16..=63 => {
                    let argument = arguments[((at - 16) / 8) as usize];
                    if at % 8 == 0 {
                        argument as u32
                    } else {
                        (argument >> 32) as u32
                    }
                }
                other => panic!("the filter reads {other}"),
            }
        };
        let mut accumulator = 0u32;
        let mut at = 0usize;
        loop {
            let instruction = filter[at];
            let code = u32::from(instruction.code);
            at += 1;
            match code & 0x07 {
                class if class == libc::BPF_LD => accumulator = word(instruction.k),
                class if class == libc::BPF_RET => return instruction.k,
                class if class == libc::BPF_JMP => {
                    let taken = match code & 0xf0 {
                        op if op == libc::BPF_JEQ => accumulator == instruction.k,
                        op if op == libc::BPF_JSET => accumulator & instruction.k != 0,
                        other => panic!("the filter jumps by {other:#x}"),
                    };
                    at += usize::from(if taken {
                        instruction.jt
                    } else {
                        instruction.jf
                    });
                }
                other => panic!("the filter has a class {other:#x}"),
            }
        }
    }

    #[test]
    fn fr52_a_process_offers_its_memory_only_for_the_faults_of_its_own_code() {
        const ALLOW: u32 = 0x7fff_0000;
        const NONE: u32 = 0x0005_0000 | libc::ENOSYS as u32;
        let own = libc::O_CLOEXEC as u64 | 1;
        for host_network in [false, true] {
            let filter = allowlist(host_network);
            let answer = |flags| verdict(&filter, libc::SYS_userfaultfd, [flags, 0, 0, 0, 0, 0]);
            assert_eq!(answer(own), ALLOW);
            for flags in [0, 1, libc::O_CLOEXEC as u64, own | libc::O_NONBLOCK as u64] {
                assert_eq!(answer(flags), NONE, "{flags:#x}");
            }
        }
    }

    #[test]
    fn fr28_the_hosts_network_sockets_are_made_outside_and_no_multicast_loops_back() {
        const ALLOW: u32 = 0x7fff_0000;
        let refused = 0x0005_0000 | libc::ENOSYS as u32;
        let own = allowlist(false);
        let host = allowlist(true);
        let socket = |family: i32, protocol: i32| [family as u64, 1, protocol as u64, 0, 0, 0];
        for family in [libc::AF_INET, libc::AF_INET6] {
            assert_eq!(verdict(&own, libc::SYS_socket, socket(family, 0)), ALLOW);
            assert_eq!(
                verdict(&host, libc::SYS_socket, socket(family, 0)),
                sockets::RET_USER_NOTIF
            );
        }
        // A routing socket is the host's networks' news on the host's network, and nothing in
        // a network of its own.
        let route = socket(libc::AF_NETLINK, libc::NETLINK_ROUTE);
        assert_eq!(verdict(&own, libc::SYS_socket, route), refused);
        assert_eq!(
            verdict(&host, libc::SYS_socket, route),
            sockets::RET_USER_NOTIF
        );
        for filter in [&own, &host] {
            assert_eq!(
                verdict(filter, libc::SYS_socket, socket(libc::AF_UNIX, 0)),
                ALLOW
            );
            assert_eq!(
                verdict(filter, libc::SYS_socket, socket(libc::AF_PACKET, 0)),
                refused
            );
            assert_eq!(
                verdict(filter, libc::SYS_socketpair, socket(libc::AF_UNIX, 0)),
                ALLOW
            );
            let option = |level: i32, name: i32| [3, level as u64, name as u64, 0, 4, 0];
            let no_option = 0x0005_0000 | libc::ENOPROTOOPT as u32;
            for (level, name) in [
                (libc::IPPROTO_IP, libc::IP_MULTICAST_LOOP),
                (libc::IPPROTO_IPV6, libc::IPV6_MULTICAST_LOOP),
            ] {
                assert_eq!(
                    verdict(filter, libc::SYS_setsockopt, option(level, name)),
                    no_option
                );
            }
            for (level, name) in [
                (libc::IPPROTO_IP, libc::IP_MULTICAST_TTL),
                (libc::IPPROTO_IPV6, libc::IPV6_MULTICAST_HOPS),
                (libc::SOL_SOCKET, libc::SO_BROADCAST),
                (libc::IPPROTO_IP, libc::IP_ADD_MEMBERSHIP),
            ] {
                assert_eq!(
                    verdict(filter, libc::SYS_setsockopt, option(level, name)),
                    ALLOW
                );
            }
        }
    }

    #[test]
    fn fr52_a_descriptor_is_named_by_its_path_in_proc() {
        let mut path = [0u8; 32];
        fd_path(&mut path, 1234);
        assert_eq!(&path[..19], b"/proc/self/fd/1234\0");
        fd_path(&mut path, 0);
        assert_eq!(&path[..16], b"/proc/self/fd/0\0");
    }
    #[test]
    fn fr49_the_container_shows_the_nodes_the_devices_are_served_from() {
        for name in ["video0", "video12", "media3"] {
            assert!(served_node(name), "{name}");
        }
        for name in ["video", "videox", "media", "sda", "input", "video0p"] {
            assert!(!served_node(name), "{name}");
        }
    }

    #[test]
    fn fr49_the_services_sockets_are_found_by_their_addresses() {
        assert_eq!(
            unix_path("unix:path=/run/user/1000/bus"),
            Some(PathBuf::from("/run/user/1000/bus"))
        );
        assert_eq!(
            unix_path("unix:path=/run/dbus/system_bus_socket,guid=abc;tcp:host=x"),
            Some(PathBuf::from("/run/dbus/system_bus_socket"))
        );
        assert_eq!(
            unix_path("unix:/run/user/1000/pulse/native"),
            Some(PathBuf::from("/run/user/1000/pulse/native"))
        );
        // An abstract socket or a network address names no file to show.
        assert_eq!(unix_path("unix:abstract=/tmp/dbus-x"), None);
        assert_eq!(unix_path("tcp:host=localhost,port=4713"), None);
    }
}
