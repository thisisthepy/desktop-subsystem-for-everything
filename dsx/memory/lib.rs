//! A guest's memory: the pool its kernel hands out pages from, and each process's address
//! space.
//!
//! The guest's kernel decides everything about memory, as it does on real hardware: which page
//! a process gets, when two processes share one, when a write makes a private copy. What it
//! calls physical memory is a [`Pool`], host memory that the kernel's process and every guest
//! process reach. Where the kernel would write a page table entry, it sends a [`Change`]
//! instead, and the guest process's [`AddressSpace`] puts that page of the pool at the address
//! the kernel chose: in its compartment on a host with compartments, at its own address on
//! Linux, where the address space is in the kernel's process and acts on the guest's from
//! outside.
//!
//! - `calls`: what a Linux host's kernel does in a guest process for its address space.
//! - [`changes`]: the queue that carries the kernel's changes to a process.
//! - [`code`]: the kernel's image file, whose code and read-only data the pool shows as pages of
//!   the host's cache of the file.
//! - [`file`]: a host file as memory, for a process that maps the file.
//! - [`gather`]: pieces of the pool side by side in one more view, for a device of the host.
//! - [`host_facts`]: what the host computer says about its own memory, read by each host.
//! - [`lent`]: memory of a guest's program that a program of the host uses where it is.
//! - `own`: the pages of a guest process that live in its own host process.
//! - `outside`: what the kernel's process on a Linux host changes in a guest process's private
//!   memory by itself, and `looked`, the calls of an address space with it.
//! - [`peer`]: a process the kernel's process started, to hand it what both share and to reach
//!   its own pages.
//! - [`pool`]: the pool, and a process's view of it.
//! - `attach`: what a compartment must be able to do to take an address space's changes, on
//!   every host.
//! - [`refusal`]: whether the host has more memory to give.
//! - [`shown_file`]: a file of the host that this process reads as memory.
//! - [`table`]: a table of the kernel's process that holds memory only where it is in use.
//! - [`space`]: an address space, the changes the kernel sends for it, and what a compartment
//!   must be able to do to take them.

mod access;
mod attach;
#[cfg(target_os = "linux")]
#[path = "calls.linux.rs"]
pub mod calls;
#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
pub mod changes;
#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
pub mod code;
#[cfg(windows)]
#[path = "elsewhere.mingw.rs"]
pub mod elsewhere;
#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
pub mod file;
#[cfg(target_os = "linux")]
#[path = "fixed.linux.rs"]
mod fixed;
#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
pub mod gather;
#[cfg(any(windows, target_os = "macos"))]
mod gone;
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
mod groups;
#[cfg_attr(windows, path = "held.mingw.rs")]
#[cfg_attr(unix, path = "held.posix.rs")]
mod held;
pub mod host_facts;
#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
#[cfg_attr(target_os = "linux", allow(dead_code))]
mod leaves;
#[cfg(windows)]
#[path = "lent.mingw.rs"]
pub mod lent;
#[cfg(target_os = "linux")]
#[path = "looked.linux.rs"]
mod looked;
#[cfg(target_os = "macos")]
#[path = "mach.macos.rs"]
mod mach;
#[cfg(target_os = "linux")]
#[path = "outside.linux.rs"]
pub mod outside;
#[cfg(any(windows, target_os = "macos"))]
mod own;
#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
pub mod peer;
#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
pub mod pool;
pub mod refusal;
#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
pub mod shown_file;
pub mod slots;
#[cfg(target_os = "linux")]
#[path = "small.linux.rs"]
mod small;
#[cfg_attr(windows, path = "soon.mingw.rs")]
#[cfg_attr(unix, path = "soon.posix.rs")]
mod soon;
#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
pub mod space;
#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
pub mod table;
#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
pub mod window;

pub use access::Access;
pub use attach::{Attach, Memory, Step};
#[cfg(target_os = "linux")]
pub use calls::{Calls, Empties, Shows};
#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
pub use changes::{Changes, Opens, Taken};
#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
pub use code::{CodeFile, CodePages};
#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
pub use file::FileMemory;
#[cfg(target_os = "linux")]
pub use fixed::fixed_file;
#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
pub use gather::Gathered;
#[cfg(windows)]
pub use lent::{Borrowed, Lent};
#[cfg(target_os = "linux")]
pub use looked::{Looked, Offered};
#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
pub use peer::Peer;
#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
pub use pool::Pool;
#[cfg(target_os = "linux")]
pub use pool::PoolFile;
#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
pub use shown_file::ShownFile;
#[cfg(target_os = "macos")]
pub use space::OwnPages;
#[cfg(target_os = "linux")]
pub use space::Room;
#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
pub use space::{AddressSpace, Change};
#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
pub use window::Window;

/// The size of a page of guest memory, in bytes.
pub const PAGE: u64 = 4096;

/// How much of a file one view shows, and one piece of a pool's room for files. The host places
/// a view only at a multiple of it.
pub const VIEW: u64 = 64 << 10;

/// The piece of its own memory that a process has room for at once ([`Change::Whole`]): `HOSTED_WHOLE_SHIFT`.
#[cfg_attr(target_os = "linux", allow(dead_code))]
pub(crate) const WHOLE: u64 = 64 << 10;
