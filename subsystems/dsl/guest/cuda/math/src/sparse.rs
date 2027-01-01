//! `libcusparse`: matrices that are mostly zeros.

use crate::Streams;
use dsl_cuda_calls::wire::{Reader, Writer};
use dsl_cuda_calls::OF_SPARSE;
use dsl_cuda_joined::{give, version, Export, Lines};
use std::collections::BTreeSet;
use std::ffi::CStr;
use std::sync::{PoisonError, RwLock};

/// Its own numbers for a function that is not there, and for one that did not come through.
static LINES: Lines = Lines::new(OF_SPARSE, |error| crate::status(error, 10, 7));

static STREAMS: Streams = Streams::new();

/// Handles whose numbers the device has.
static THERE: RwLock<BTreeSet<u64>> = RwLock::new(BTreeSet::new());

/// Whether the numbers of a call with `handle` are the device's.
fn on_device(handle: u64) -> bool {
    let there = THERE.read().unwrap_or_else(PoisonError::into_inner);
    there.contains(&handle)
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
    include!(concat!(env!("OUT_DIR"), "/sparse.rs"));
}

use calls::wire;

/// What the exported functions of this module's own are made of, by their names.
#[allow(non_snake_case, clippy::missing_safety_doc, unsafe_op_in_unsafe_fn)]
mod own {
    use super::*;

    pub unsafe fn cusparseSetStream(handle: u64, stream: u64) -> i32 {
        STREAMS.set(handle, stream, || wire::cusparseSetStream(handle, stream))
    }

    pub unsafe fn cusparseSetPointerMode(handle: u64, mode: u32) -> i32 {
        /// `CUSPARSE_POINTER_MODE_DEVICE`.
        const DEVICE: u32 = 1;
        let result = wire::cusparseSetPointerMode(handle, mode);
        if result == 0 {
            let mut there = THERE.write().unwrap_or_else(PoisonError::into_inner);
            if mode == DEVICE {
                there.insert(handle);
            } else {
                there.remove(&handle);
            }
        }
        result
    }

    pub unsafe fn cusparseDestroy(handle: u64) -> i32 {
        STREAMS.forget(handle);
        let mut there = THERE.write().unwrap_or_else(PoisonError::into_inner);
        there.remove(&handle);
        drop(there);
        wire::cusparseDestroy(handle)
    }

    pub unsafe fn cusparseGetProperty(which: u32, value: u64) -> i32 {
        /// `CUSPARSE_STATUS_INVALID_VALUE`.
        const INVALID: i32 = 3;
        match version(OF_SPARSE).get(which as usize) {
            Some(&number) if value != 0 => {
                give(value, number as i32);
                0
            }
            _ => INVALID,
        }
    }

    pub unsafe fn cusparseGetErrorString(status: u32) -> *const u8 {
        let text: &CStr = match status {
            0 => c"success",
            1 => c"not initialized",
            2 => c"out of memory",
            3 => c"invalid value",
            4 => c"architecture mismatch",
            5 => c"mapping error",
            6 => c"execution failed",
            7 => c"internal error",
            8 => c"matrix type not supported",
            9 => c"zero pivot",
            10 => c"not supported",
            11 => c"insufficient resources",
            _ => c"unknown error",
        };
        text.as_ptr().cast()
    }
}
