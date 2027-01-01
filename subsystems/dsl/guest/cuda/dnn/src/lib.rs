//! `libcudnn.so.9` of DSL's guest: NVIDIA's cuDNN, done by the host's.
//!
//! The host has NVIDIA's own for Windows, of the version the program came with. A call is written into
//! the thread's ring as the driver API's are, so it is after the copies and launches before it and
//! before those after it. Tensors are where the device has them: only their addresses go over.
//!
//! What a program only describes stays here until a call uses it (`src/descriptions.rs`), and so do the
//! addresses one execution of a graph is given (`src/graph.rs`). A program makes them anew for every
//! layer it runs.

// What a program has in `libcuda.so.1`, a test has in itself.
#[cfg(test)]
use cuda as _;

mod descriptions;
mod graph;
mod others;

use dsl_cuda_calls::wire::{Reader, Writer};
use dsl_cuda_calls::OF_DNN;
use dsl_cuda_joined::{give, told, Export, Lines};

static LINES: Lines = Lines::new(OF_DNN, status);

/// `cudnnStatus_t`, as far as this library says one by itself.
mod error {
    pub const BAD_PARAM: i32 = 2000;
    pub const NULL_POINTER: i32 = 2002;
    pub const NOT_FINALIZED: i32 = 2004;
    pub const SIZE_INSUFFICIENT: i32 = 2006;
    pub const ATTRIBUTE_TYPE: i32 = 2010;
    pub const NOT_SUPPORTED: i32 = 3000;
    pub const INTERNAL: i32 = 4000;
}

/// The driver's errors, which the way to the host has, as a status. cuDNN's own are above them.
fn status(error: i32) -> i32 {
    const FIRST: i32 = 1000;
    /// `CUDA_ERROR_NOT_SUPPORTED`.
    const UNSUPPORTED: i32 = 801;
    match error {
        0 | FIRST.. => error,
        UNSUPPORTED => error::NOT_SUPPORTED,
        _ => error::INTERNAL,
    }
}

/// What goes to the host of a description: all of it, or nothing for null.
///
/// # Safety
///
/// `at` is null or one of this library's.
unsafe fn described(at: u64) -> Vec<u8> {
    // SAFETY: the caller's contract.
    unsafe { descriptions::at(at) }.map_or(Vec::new(), |it| it.to_bytes().to_vec())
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
    pub use crate::descriptions::exports::*;
    pub use crate::graph::exports::*;
    pub use crate::others::exports::*;
}
