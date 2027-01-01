//! A guest process as a host process.
//!
//! Every process of the guest is one host process. It holds the process's compartment and runs
//! the guest's code there; whatever the code needs from the kernel leaves the compartment and
//! goes to the kernel's process, which decides, and the guest process carries the decision
//! out. The host sees an ordinary process: its memory, its processor time and its name are
//! the guest process's own.
//!
//! - [`admissions`]: which folders a user's service has the container let into while it runs.
//! - `ahead`: which host processes are made before the guest asks for them, and when they go.
//! - [`answers`]: who asks the host for names and the ways of proxies for a guest process.
//! - [`awake`]: the time the computer was awake, which a guest's time follows.
//! - `console`: the terminal a command line runs in: its size, raw input, and its keys and
//!   size changes carried to a shell in the guest.
//! - [`contain`]: the host's container that the kernel's process and the guest processes run in.
//! - [`crash`]: how a program of the guest's that ends wrongly waits until its starter wrote down
//!   what it was doing.
//! - `debug`: a guest thread's breakpoints and watchpoints, on Linux.
//! - [`devices`]: the guest's sound, video codecs, cameras and sensors, which the kernel's
//!   process serves through the host's own interfaces.
//! - `echoes`: the echo requests of ICMP that a guest's programs send, sent beside the container on
//!   a host that lets no program in one send them.
//! - [`ended`]: whether the host ended a process, from the code it left.
//! - `first_to_go`: the process that a Linux host ends first when it has no memory left, so that no
//!   other one ends in the middle of the kernel's work.
//! - [`follower`]: what the host programs that follow a guest share: the wait for the service
//!   to be reachable again, the connection that runs both ways, and their threads.
//! - [`guest`]: what runs inside the host process of a guest process.
//! - `group`: a control group for each app on Linux, whose share of the processors can go down and up
//!   again.
//! - `guests`: the guest's processes as the host of the guest's kernel runs them: what
//!   answers the kernel's calls with host processes, over what each host does to start and
//!   reach one.
//! - `handover`: a descriptor on its way between two processes, on Linux.
//! - `hands`: the two threads of a guest process that map its memory and hold its descriptors for the
//!   kernel's process, on Linux.
//! - [`hypervisor`]: whether this computer lets a program run a guest's code, asked before a start.
//! - [`kernel`]: how the kernel's process starts such a process and reaches it.
//! - [`last_lines`]: the last lines the guest's programs wrote, which outlive the kernel's
//!   process.
//! - `keys`: pointer authentication as Linux gives it to a program on ARM64.
//! - [`layout`]: where everything of a guest process's host process is among the host's own
//!   pages of the process, on a host whose guest processes run with no compartment.
//! - [`orders`]: what the service that started the kernel has it do while it runs.
//! - [`process_end`]: hears of the end of a program of the host's.
//! - [`priority`]: how the host treats the kernel's process and each guest process beside its other
//!   programs, by what the process is to the user.
//! - [`programs`]: the kernel's program and the program of a guest process, as a subsystem
//!   ships them under its own names.
//! - `pipe` (Windows): named pipes, which `link_listener` and every link of the host are made of.
//! - [`link_listener`]: the place where a program of the host answers the guest.
//! - `pseudo_console` (Windows): the console of a host program that a guest's program runs, whose
//!   terminal is the guest's.
//! - `registers`: a guest thread's registers on the processor this is built for, as the kernel
//!   keeps them and as its compartment, or its own host process, does.
//! - [`service_rest`]: what that service gives back of its own once the guest rests.
//! - `service_start` (Windows): a service that is started when it is wanted.
//! - [`session`]: a guest's session as the host sees it: its states and the rules that move it
//!   from one to the next.
//! - `shell_client`: a subsystem's command line at one end of a shell in the guest.
//! - [`terminal`]: the host's terminal: shells in a guest, their profiles in the host's
//!   terminal program, and the path rule between host and guest.
//! - [`sign`]: the user's sign-in for a proxy that asks for it, made beside the container.
//! - `stand_in`: the process beside an app on Linux that finishes the kernel's work in its compartment
//!   when the app has ended or stands still.
//! - [`maintenance`]: one run of a subsystem's program that the host's own scheduler makes, on a day.
//! - [`Start`]: what the kernel's process hands a guest process when it starts it.
//! - [`tie`]: a guest process's life, tied to the kernel's process.

pub mod above;
#[cfg(any(
    all(
        any(windows, target_os = "linux"),
        any(target_arch = "x86_64", target_arch = "aarch64")
    ),
    all(target_os = "macos", target_arch = "aarch64")
))]
pub mod admissions;
#[cfg(any(
    all(windows, any(target_arch = "x86_64", target_arch = "aarch64")),
    all(
        target_os = "linux",
        any(target_arch = "x86_64", target_arch = "aarch64")
    ),
    all(target_os = "macos", target_arch = "aarch64")
))]
pub mod ahead;
#[cfg(all(
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
#[path = "alarms.linux.rs"]
mod alarms;
#[cfg(any(
    all(windows, any(target_arch = "x86_64", target_arch = "aarch64")),
    all(
        target_os = "linux",
        any(target_arch = "x86_64", target_arch = "aarch64")
    ),
    all(target_os = "macos", target_arch = "aarch64")
))]
pub mod answers;
#[cfg(any(windows, test))]
mod aside;
pub mod awake;
#[cfg(windows)]
#[path = "beside.mingw.rs"]
mod beside;
#[cfg(windows)]
#[path = "child.mingw.rs"]
pub mod child;
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[path = "child.macos.rs"]
pub mod child;
#[cfg(all(
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
#[path = "clock.linux.rs"]
mod clock;
#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
mod cold;
pub mod console;
#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
pub mod contain;
#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
pub mod crash;
#[cfg(all(
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
#[path = "debug.linux.rs"]
pub(crate) mod debug;
#[cfg(any(
    all(windows, any(target_arch = "x86_64", target_arch = "aarch64")),
    target_os = "linux",
    target_os = "macos"
))]
pub mod devices;
#[cfg(windows)]
#[path = "echoes.mingw.rs"]
pub mod echoes;
#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
pub mod ended;
#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
pub mod ending;
#[cfg(all(
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
#[path = "errands.linux.rs"]
pub mod errands;
pub mod exit_code;
#[cfg(all(target_os = "linux", feature = "compartment-on-linux"))]
#[path = "first_to_go.linux.rs"]
pub mod first_to_go;
pub mod follower;
#[cfg(all(windows, any(target_arch = "x86_64", target_arch = "aarch64")))]
#[path = "follows.mingw.rs"]
pub mod follows;
#[cfg(all(target_os = "linux", feature = "compartment-on-linux"))]
#[path = "group.linux.rs"]
pub mod group;
#[cfg(any(
    all(windows, any(target_arch = "x86_64", target_arch = "aarch64")),
    target_os = "linux",
    all(target_os = "macos", target_arch = "aarch64")
))]
pub mod guest;
#[cfg(any(
    all(windows, any(target_arch = "x86_64", target_arch = "aarch64")),
    all(
        target_os = "linux",
        any(target_arch = "x86_64", target_arch = "aarch64")
    ),
    all(target_os = "macos", target_arch = "aarch64")
))]
pub mod guests;
#[cfg(all(
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
#[path = "handover.linux.rs"]
mod handover;
#[cfg(all(
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
#[path = "hands.linux.rs"]
mod hands;
#[cfg(all(windows, feature = "settle-dump"))]
#[path = "heap_sites.mingw.rs"]
mod heap_sites;
#[cfg(any(windows, test))]
mod held;
#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
pub mod hypervisor;
#[cfg(any(
    all(windows, any(target_arch = "x86_64", target_arch = "aarch64")),
    all(
        target_os = "linux",
        any(target_arch = "x86_64", target_arch = "aarch64")
    ),
    all(target_os = "macos", target_arch = "aarch64")
))]
#[cfg_attr(windows, path = "input.mingw.rs")]
#[cfg_attr(unix, path = "input.posix.rs")]
mod input;
#[cfg(any(windows, all(target_os = "macos", target_arch = "aarch64"), test))]
#[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
mod inputs;
#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
pub mod kernel;
#[cfg(any(
    all(
        any(windows, target_os = "linux"),
        any(target_arch = "x86_64", target_arch = "aarch64")
    ),
    all(target_os = "macos", target_arch = "aarch64")
))]
mod kernel_main;
#[cfg(any(
    all(windows, any(target_arch = "x86_64", target_arch = "aarch64")),
    all(target_os = "macos", target_arch = "aarch64")
))]
mod kernel_place;
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
#[path = "keys.linuxArm64.rs"]
pub mod keys;
#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
pub mod last_lines;
pub mod layout;
#[cfg(windows)]
#[path = "limits.mingw.rs"]
mod limits;
#[cfg(any(
    all(windows, any(target_arch = "x86_64", target_arch = "aarch64")),
    target_os = "linux",
    target_os = "macos"
))]
pub mod link_listener;
#[cfg(all(windows, any(target_arch = "x86_64", target_arch = "aarch64")))]
#[path = "localhost.mingw.rs"]
pub mod localhost;
#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
pub mod localhost_ports;
#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
pub mod maintenance;
#[cfg(any(
    all(windows, any(target_arch = "x86_64", target_arch = "aarch64")),
    all(
        target_os = "linux",
        any(target_arch = "x86_64", target_arch = "aarch64")
    ),
    all(target_os = "macos", target_arch = "aarch64")
))]
pub mod named;
#[cfg(any(
    all(windows, any(target_arch = "x86_64", target_arch = "aarch64")),
    all(
        target_os = "linux",
        any(target_arch = "x86_64", target_arch = "aarch64")
    ),
    all(target_os = "macos", target_arch = "aarch64")
))]
mod names;
#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
pub mod orders;
#[cfg(any(windows, test))]
mod pieces;
#[cfg(all(windows, any(target_arch = "x86_64", target_arch = "aarch64")))]
#[path = "pipe.mingw.rs"]
pub mod pipe;
#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
pub mod priority;
#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
pub mod process_end;
pub mod programs;
#[cfg(any(
    all(windows, any(target_arch = "x86_64", target_arch = "aarch64")),
    all(
        target_os = "linux",
        any(target_arch = "x86_64", target_arch = "aarch64")
    ),
    all(target_os = "macos", target_arch = "aarch64")
))]
mod proxy;
#[cfg(windows)]
#[path = "pseudo_console.mingw.rs"]
pub mod pseudo_console;
#[cfg(all(any(windows, target_os = "linux"), target_arch = "x86_64"))]
#[path = "registers_x86_64.rs"]
mod registers;
#[cfg(all(
    any(windows, target_os = "linux", target_os = "macos"),
    target_arch = "aarch64"
))]
#[path = "registers_aarch64.rs"]
mod registers;
#[cfg(all(windows, any(target_arch = "x86_64", target_arch = "aarch64")))]
#[path = "relay.mingw.rs"]
mod relay;
#[cfg(all(windows, any(target_arch = "x86_64", target_arch = "aarch64")))]
#[path = "service_pipe.mingw.rs"]
mod service_pipe;
#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
pub mod service_rest;
#[cfg(all(windows, any(target_arch = "x86_64", target_arch = "aarch64")))]
#[path = "service_start.mingw.rs"]
pub mod service_start;
pub mod session;
#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
pub mod shell_client;
#[cfg(windows)]
pub mod sign;
#[cfg(any(
    all(windows, any(target_arch = "x86_64", target_arch = "aarch64")),
    all(target_os = "macos", target_arch = "aarch64")
))]
mod socket;
#[cfg(feature = "settle-dump")]
#[cfg(any(
    all(windows, any(target_arch = "x86_64", target_arch = "aarch64")),
    all(
        target_os = "linux",
        any(target_arch = "x86_64", target_arch = "aarch64")
    ),
    all(target_os = "macos", target_arch = "aarch64")
))]
mod spent_running;
#[cfg(feature = "settle-dump")]
#[cfg(any(
    all(windows, any(target_arch = "x86_64", target_arch = "aarch64")),
    all(
        target_os = "linux",
        any(target_arch = "x86_64", target_arch = "aarch64")
    ),
    all(target_os = "macos", target_arch = "aarch64")
))]
mod spent_since;
#[cfg(any(
    all(windows, any(target_arch = "x86_64", target_arch = "aarch64")),
    all(target_os = "macos", target_arch = "aarch64")
))]
mod stack;
#[cfg(all(
    target_os = "linux",
    target_arch = "x86_64",
    feature = "compartment-on-linux"
))]
#[path = "stand_in.linuxX64.rs"]
pub mod stand_in;
#[cfg(all(
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64"),
    feature = "settle-dump"
))]
#[path = "standing.linux.rs"]
mod standing;
mod start;
#[cfg(all(
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
#[path = "stops.linux.rs"]
mod stops;
pub mod terminal;
#[cfg(any(windows, target_os = "macos"))]
pub mod tie;
#[cfg(all(windows, any(target_arch = "x86_64", target_arch = "aarch64")))]
#[path = "told_ends.mingw.rs"]
pub mod told_ends;

pub use start::Start;
