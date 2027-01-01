//! `libcusolver`: systems of equations, and what a matrix is made of. Only its dense part is here,
//! which is what programs call.

use crate::Streams;
use dsl_cuda_calls::wire::{Reader, Writer};
use dsl_cuda_calls::OF_SOLVER;
use dsl_cuda_joined::{Export, Lines};

/// Its own numbers for a function that is not there, and for one that did not come through.
static LINES: Lines = Lines::new(OF_SOLVER, |error| crate::status(error, 9, 7));

static STREAMS: Streams = Streams::new();

/// The exported functions, and in `wire` what goes to the host for each.
#[allow(
    non_snake_case,
    clippy::all,
    clippy::missing_safety_doc,
    unused_variables
)]
pub mod calls {
    use super::*;
    include!(concat!(env!("OUT_DIR"), "/solver.rs"));
}

use calls::wire;

/// What the exported functions of this module's own are made of, by their names.
#[allow(non_snake_case, clippy::missing_safety_doc, unsafe_op_in_unsafe_fn)]
mod own {
    use super::*;

    pub unsafe fn cusolverDnSetStream(handle: u64, stream: u64) -> i32 {
        STREAMS.set(handle, stream, || wire::cusolverDnSetStream(handle, stream))
    }

    pub unsafe fn cusolverDnDestroy(handle: u64) -> i32 {
        STREAMS.forget(handle);
        wire::cusolverDnDestroy(handle)
    }
}
