//! `libcufft`: transforms. A plan is a number that the host's library gives.

use crate::Streams;
use dsl_cuda_calls::wire::{Reader, Writer};
use dsl_cuda_calls::OF_FFT;
use dsl_cuda_joined::{Export, Lines};

/// Its own numbers for a function that is not there, and for one that did not come through.
static LINES: Lines = Lines::new(OF_FFT, |error| crate::status(error, 16, 5));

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
    include!(concat!(env!("OUT_DIR"), "/fft.rs"));
}

use calls::wire;

/// What the exported functions of this module's own are made of, by their names.
#[allow(non_snake_case, clippy::missing_safety_doc, unsafe_op_in_unsafe_fn)]
mod own {
    use super::*;

    pub unsafe fn cufftSetStream(plan: i32, stream: u64) -> i32 {
        STREAMS.set(plan as u64, stream, || wire::cufftSetStream(plan, stream))
    }

    pub unsafe fn cufftDestroy(plan: i32) -> i32 {
        STREAMS.forget(plan as u64);
        wire::cufftDestroy(plan)
    }
}
