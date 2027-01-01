//! `libcuda.so.1` of DSL's guest: the CUDA driver API, done by the driver of the host's GPU.
//!
//! The memory of a program of the guest is memory of a host process, so the host's driver uses
//! the very same pages: memory a program allocates or registers for the device is lent to the
//! host once ([`memory`]) and copied by the device alone from then on. A call that gives nothing
//! back (a launch, an asynchronous copy, an event) is written into the thread's ring and
//! returns; only waiting leaves the guest's compartment (`dsl_cuda_link`).
//!
//! The exported functions are made from `calls/cuda.calls`. Those with more to them than an
//! argument list are here:
//!
//! - [`memory`]: memory both sides have, and whose an address is;
//! - [`context`]: the thread's context, and what the program keeps with one;
//! - [`copy`]: copies that have memory of the program on one side;
//! - [`image`]: modules, libraries and the linker;
//! - [`launch`]: kernels and their arguments;
//! - [`graph`]: nodes of graphs, and streams that are being captured;
//! - [`sharing`]: memory and events another program of the guest opens;
//! - [`packages`]: NVIDIA's libraries on the host, for those;
//! - [`joined`]: what the runtime and the libraries on it, files of their own, ask of this one;
//! - [`callback`]: functions of the program that the driver calls;
//! - [`tables`]: `cuGetProcAddress` and `cuGetExportTable`.

mod callback;
mod context;
mod copy;
mod graph;
mod image;
mod joined;
mod launch;
mod memory;
pub mod packages;
mod service;
mod sharing;
mod tables;

use dsl_cuda_calls::wire::Reader;
use dsl_cuda_calls::wire::Writer;
use dsl_cuda_calls::Library;
pub use dsl_cuda_link::{reach, Export};
use dsl_cuda_link::{told, Bytes, Errors, Lines};

/// This process's lines to the host.
pub static LINES: Lines = Lines::new(
    Library::Cuda,
    calls::TOGETHER,
    Errors {
        unsupported: calls::UNSUPPORTED,
        lost: calls::LOST,
        nothing: calls::NOTHING,
        copied: error::NOT_INITIALIZED,
    },
    copied,
);

/// This process was copied from one that used CUDA, which does not work in it. CUDA says the same
/// to such a process without a subsystem.
extern "C" fn copied() {
    LINES.gone();
}

/// The exported functions, and in `wire` what goes to the host for each.
#[allow(
    non_snake_case,
    clippy::all,
    clippy::missing_safety_doc,
    unused_variables
)]
pub mod calls {
    use super::*;
    include!(concat!(env!("OUT_DIR"), "/calls.rs"));
}

use calls::wire;

/// What the exported functions of this crate's own are made of, by their names.
#[allow(non_snake_case)]
mod own {
    pub use crate::callback::exports::*;
    pub use crate::context::exports::*;
    pub use crate::copy::exports::*;
    pub use crate::graph::exports::*;
    pub use crate::image::exports::*;
    pub use crate::launch::exports::*;
    pub use crate::memory::exports::*;
    pub use crate::sharing::exports::*;
    pub use crate::tables::exports::*;
}

/// `CUresult`, as far as this library says one by itself.
mod error {
    pub const INVALID_VALUE: i32 = 1;
    pub const OUT_OF_MEMORY: i32 = 2;
    pub const NOT_INITIALIZED: i32 = 3;
    pub const FILE_NOT_FOUND: i32 = 301;
    pub const INVALID_IMAGE: i32 = 200;
    pub const INVALID_HANDLE: i32 = 400;
    pub const NOT_FOUND: i32 = 500;
    pub const ALREADY_REGISTERED: i32 = 712;
    pub const NOT_REGISTERED: i32 = 713;
    pub const OPERATING_SYSTEM: i32 = 304;
    pub const UNSUPPORTED: i32 = super::calls::UNSUPPORTED;
}

/// Calls the plain function, or the one for a thread's own default stream.
macro_rules! either {
    ($own:expr, $plain:ident, $per_thread:ident, ($($argument:expr),* $(,)?)) => {
        if $own {
            crate::wire::$per_thread($($argument),*)
        } else {
            crate::wire::$plain($($argument),*)
        }
    };
}
use either;

/// Ends the function with the error, if it is one.
macro_rules! done {
    ($result:expr) => {{
        let result: i32 = $result;
        if result != 0 {
            return result;
        }
    }};
}
use done;

/// Gives `value` back through a pointer that may be null.
///
/// # Safety
///
/// `to` is null or can be written.
unsafe fn give<T>(to: *mut u8, value: T) {
    if !to.is_null() {
        // SAFETY: the caller's contract.
        unsafe { to.cast::<T>().write_unaligned(value) };
    }
}

/// `count` elements at `from`, none for null.
///
/// # Safety
///
/// `from` is null or has that many for as long as they are used.
unsafe fn list<'a, T>(from: *const u8, count: usize) -> &'a [T] {
    if from.is_null() || count == 0 {
        &[]
    } else {
        // SAFETY: the caller's contract.
        unsafe { std::slice::from_raw_parts(from.cast(), count) }
    }
}
