//! A guest process's isolation compartment, and the delivery of its system calls to the
//! guest's kernel.
//!
//! Each guest process is one host process, and its code runs unmodified inside a compartment
//! the host's hypervisor keeps: the Windows Hypervisor Platform on Windows,
//! Hypervisor.framework on macOS. The compartment sees only the memory attached to it. When
//! the code makes a system call, the processor leaves the compartment and the call goes to the
//! guest's kernel, which runs as a host process of its own.
//!
//! - `bare` (x86-64): the compartment of a kernel that is run as its maker built it, for what is no
//!   program's.
//! - [`channel`]: the way a call takes from the guest process to the kernel's process and
//!   back.
//! - [`compartment`]: a compartment, the memory attached to it, and the threads that run in
//!   it.
//! - [`inside`]: the guest's kernel inside a compartment: where its memory is there, and its page
//!   tables.
//! - `door`: the way of a thread into the kernel's code there, and back.
//! - [`pass`]: the calls a host whose kernel is Linux carries out itself, once the guest's kernel
//!   allowed what they use, and the filters that send every other call to the guest's kernel.
//! - [`stop`]: the way the kernel's process asks a guest process to stop some of its threads.
//! - [`trap`]: a guest thread's calls on a host with no compartment: what reaches the guest's
//!   kernel, and how its answers are carried out.
//! - [`x86_64`]: what an x86-64 processor needs before it runs 64-bit user code with no
//!   kernel beside it, the same under every hypervisor.
//! - [`aarch64`]: the same for an ARM64 processor.

// A compartment exists on the hosts whose hypervisor this package drives: the Windows
// Hypervisor Platform on x86-64 and ARM64 processors, and Hypervisor.framework on Apple silicon. Each
// processor has a compartment of its own (`compartment` is the one of the processor this is
// built for), since an ARM64 processor starts, traps and describes itself otherwise. A Linux
// host needs none for a guest whose kernel is Linux: there the guest's kernel checks each call, and
// the host's kernel carries out those it allows (`pass`, `trap`). For a guest with another kernel it
// has one of KVM's, which only the programs of such a guest are built with (`compartment-on-linux`).
// What a compartment is and how its threads take turns is the
// same under every hypervisor and on every processor (`partition`, `processors`, `tables`,
// `blocks`); each host's file holds only its hypervisor's calls.
// The channel and the line of stops are memory two processes share, the same on every processor,
// so they are built and tested on ARM64 too, which orders what others see of it less strictly.
pub mod aarch64;
pub mod bare;
#[cfg(any(
    all(windows, any(target_arch = "x86_64", target_arch = "aarch64")),
    all(target_os = "macos", target_arch = "aarch64")
))]
mod blocks;
#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
pub mod channel;
#[cfg(all(windows, target_arch = "x86_64"))]
pub mod compartment;
#[cfg(all(target_arch = "aarch64", any(windows, target_os = "macos")))]
#[path = "compartment_aarch64.rs"]
pub mod compartment;
#[cfg(all(
    target_os = "linux",
    target_arch = "x86_64",
    feature = "compartment-on-linux"
))]
#[path = "compartment.linuxX64.rs"]
pub mod compartment;
pub mod counter;
#[path = "defences_x86_64.rs"]
pub mod defences;
#[path = "defences_aarch64.rs"]
pub mod defences_arm64;
// The instructions of the ARM64 way are built and tested on every ARM64 host.
#[cfg(any(all(windows, target_arch = "x86_64"), target_arch = "aarch64"))]
#[cfg_attr(target_arch = "aarch64", allow(dead_code))]
pub mod door;
pub mod extended;
#[cfg(any(
    all(windows, any(target_arch = "x86_64", target_arch = "aarch64")),
    all(target_os = "macos", target_arch = "aarch64")
))]
mod folded;
#[cfg(all(windows, target_arch = "x86_64"))]
#[path = "host_calls.mingw.rs"]
pub mod host_calls;
#[cfg(any(
    all(windows, any(target_arch = "x86_64", target_arch = "aarch64")),
    all(target_os = "macos", target_arch = "aarch64")
))]
mod kernel_memory;
// The kernel's code runs in a compartment of an x86-64 processor's so far. What it finds there is built
// for both kinds of processor, and tested, everywhere.
#[cfg_attr(not(all(windows, target_arch = "x86_64")), allow(dead_code))]
pub mod inside;
#[cfg(target_os = "linux")]
#[path = "own_call.linux.rs"]
mod own_call;
#[cfg(any(
    all(windows, any(target_arch = "x86_64", target_arch = "aarch64")),
    all(target_os = "macos", target_arch = "aarch64")
))]
mod packed;
#[cfg(any(
    all(windows, any(target_arch = "x86_64", target_arch = "aarch64")),
    all(target_os = "macos", target_arch = "aarch64")
))]
mod pages;
#[cfg(any(
    all(windows, any(target_arch = "x86_64", target_arch = "aarch64")),
    all(target_os = "macos", target_arch = "aarch64")
))]
mod partition;
pub mod pass;
#[cfg(any(
    all(windows, any(target_arch = "x86_64", target_arch = "aarch64")),
    all(target_os = "macos", target_arch = "aarch64")
))]
mod processors;
#[cfg(target_os = "macos")]
#[path = "shared.macos.rs"]
mod shared;
#[path = "step_aarch64.rs"]
pub mod step;
#[cfg(all(windows, any(target_arch = "x86_64", target_arch = "aarch64")))]
#[path = "steps.mingw.rs"]
mod steps;
#[cfg(any(windows, target_os = "macos"))]
pub mod stop;
#[cfg(any(
    all(windows, any(target_arch = "x86_64", target_arch = "aarch64")),
    all(target_os = "macos", target_arch = "aarch64")
))]
mod tables;
#[cfg(any(windows, target_os = "linux"))]
pub mod trap;
pub mod x86_64;

#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
pub use channel::{Call, Channel, Frame, Reply, Request, ALL_WENT, DEBUG_PAIRS, KEYS};
#[cfg(feature = "counts")]
#[cfg(any(
    all(windows, any(target_arch = "x86_64", target_arch = "aarch64")),
    all(target_os = "macos", target_arch = "aarch64")
))]
pub use compartment::Settling;
#[cfg(any(
    all(windows, any(target_arch = "x86_64", target_arch = "aarch64")),
    all(target_os = "macos", target_arch = "aarch64")
))]
pub use compartment::{Access, Compartment, Error, Exit, Pages, SyscallTrap, Thread};
#[cfg(any(windows, target_os = "macos"))]
pub use stop::Stops;
