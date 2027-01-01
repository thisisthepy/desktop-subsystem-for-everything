//! The guest's real kernel as a host process.
//!
//! The kernel is built from its own source with one new architecture (`linux/arch/hosted/`),
//! which makes it an ordinary position independent image of the host processor's own code
//! (x86-64 or ARM64) that begins at address 0. The host process puts it wherever its address
//! space has room, applies its relocations, and calls its entry point with a table of what the
//! host gives it.
//!
//! - [`census`]: what the kernel says of the guest's processes and of its own memory.
//! - [`image`]: reading the kernel's image and placing it in memory.
//! - [`fault`]: a fault in the kernel's code, taken and reported instead of ending the process.
//! - `interrupt`: interrupts that reach a processor while it runs the kernel's own code.
//! - [`links`]: connections between programs of the guest and programs of the host, also those
//!   in this process ([`links::served`]).
//! - [`listens`]: where others connect to a program of the guest.
//! - [`lock_wait`]: how the kernel's processors sleep for each other's locks.
//! - [`networks`]: the host's addresses, for the guest's programs that ask.
//! - [`guard`]: what of the host itself the guest's programs may reach over the network.
//! - [`owners`]: which of the kernel's pages live in the memory of a guest process.
//! - [`processors`]: how many processors the host has, and where each of the kernel's runs.
//! - `shown`: the pages of host files that the kernel has among its own.
//! - `time`: the clock, the timer and the waiting that the host gives the kernel.
//! - [`spaces`]: the address spaces of the guest's processes, as the kernel's host keeps them.
//! - [`start`]: placing the kernel, handing it the host's table and entering it.
//!
//! The kernel is code of the host's own processor that runs as it is, so it is entered on
//! x86-64 and ARM64 hosts of Windows and Linux.

/// Writes functions, foreign declarations and function pointer types with the calling
/// convention of the kernel's code: System V on x86-64 on every host, and AAPCS64 on ARM64,
/// which is the C convention of every ARM64 host. Each function or type is written once, and
/// the processor this is built for picks the convention.
///
/// - `kernel_abi! { fn name(...) -> T { ... } }`, several in one, all `unsafe` or none;
/// - `kernel_abi! { extern { fn name(...); } }`;
/// - `kernel_abi!(type unsafe fn(...) -> T)` in place of a type.
#[cfg(target_arch = "x86_64")]
// A macOS host runs no kernel in this process yet, so nothing there uses the convention.
#[cfg_attr(target_os = "macos", allow(unused_macros))]
macro_rules! kernel_abi {
    ($($item:tt)*) => { kernel_abi_with! { "sysv64" $($item)* } };
}

#[cfg(target_arch = "aarch64")]
#[cfg_attr(target_os = "macos", allow(unused_macros))]
macro_rules! kernel_abi {
    ($($item:tt)*) => { kernel_abi_with! { "C" $($item)* } };
}

/// [`kernel_abi!`] with the convention's name first.
#[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
#[cfg_attr(target_os = "macos", allow(unused_macros))]
macro_rules! kernel_abi_with {
    ($abi:tt type unsafe fn ($($argument:tt)*) $(-> $returns:ty)?) => {
        unsafe extern $abi fn($($argument)*) $(-> $returns)?
    };
    ($abi:tt type fn ($($argument:tt)*) $(-> $returns:ty)?) => {
        extern $abi fn($($argument)*) $(-> $returns)?
    };
    ($abi:tt extern { $($declaration:tt)* }) => {
        extern $abi { $($declaration)* }
    };
    ($abi:tt $(
        $(#[$meta:meta])* $visible:vis fn $name:ident ($($argument:tt)*) $(-> $returns:ty)?
        $body:block
    )+) => {
        $(
            $(#[$meta])* $visible extern $abi fn $name($($argument)*) $(-> $returns)? $body
        )+
    };
    ($abi:tt $(
        $(#[$meta:meta])* $visible:vis unsafe fn $name:ident ($($argument:tt)*)
        $(-> $returns:ty)? $body:block
    )+) => {
        $(
            $(#[$meta])* $visible unsafe extern $abi fn $name($($argument)*) $(-> $returns)?
            $body
        )+
    };
}

pub mod apart;
pub mod census;
pub mod datagrams;
pub mod echoes;
pub mod gpu;
pub mod guard;
pub mod image;
pub mod links;
pub mod listens;
pub mod localhost;
pub mod networks;
pub mod nvidia;
#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
pub mod owners;
#[cfg(unix)]
#[cfg_attr(target_os = "linux", path = "poll.linux.rs")]
#[cfg_attr(target_os = "macos", path = "poll.macos.rs")]
mod poll;
pub mod pressure;
#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
pub mod processors;
mod ruled;
#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
pub mod shown;
#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
pub mod spaces;
pub mod tally;
pub mod waits;

#[cfg(all(
    any(target_arch = "x86_64", target_arch = "aarch64"),
    any(windows, target_os = "linux", target_os = "macos")
))]
mod aside;
#[cfg(all(
    any(target_arch = "x86_64", target_arch = "aarch64"),
    any(windows, target_os = "linux", target_os = "macos")
))]
mod asks;
#[cfg(all(
    target_arch = "aarch64",
    any(windows, target_os = "linux", target_os = "macos")
))]
mod code;
#[cfg(all(
    any(target_arch = "x86_64", target_arch = "aarch64"),
    any(windows, target_os = "linux", target_os = "macos")
))]
mod counter;
#[cfg(all(
    any(target_arch = "x86_64", target_arch = "aarch64"),
    any(windows, target_os = "linux", target_os = "macos")
))]
pub mod fault;
#[cfg(all(
    target_arch = "aarch64",
    any(windows, target_os = "linux", target_os = "macos")
))]
mod ids;
#[cfg(all(
    any(target_arch = "x86_64", target_arch = "aarch64"),
    any(windows, target_os = "linux", target_os = "macos")
))]
mod interrupt;
#[cfg(all(
    any(target_arch = "x86_64", target_arch = "aarch64"),
    any(windows, target_os = "linux", target_os = "macos")
))]
pub mod lock_wait;
#[cfg(all(
    any(target_arch = "x86_64", target_arch = "aarch64"),
    any(windows, target_os = "linux", target_os = "macos")
))]
pub mod start;
#[cfg(all(
    any(target_arch = "x86_64", target_arch = "aarch64"),
    any(windows, target_os = "linux", target_os = "macos")
))]
mod time;
