//! `libcublas.so.12` and `libcublasLt.so.12` of DSL's guest: NVIDIA's cuBLAS, done by the host's.
//!
//! The host has NVIDIA's own for Windows, of the version the program came with. A call is written
//! into the thread's ring as the driver API's are, so it is after the copies and launches before it
//! and before those after it. Matrices are where the device has them: only their addresses go over.
//!
//! What this side has to know is which numbers of a call are the program's and which the device's
//! (`cublasSetPointerMode`), and for a few functions how long they are.

// What a program has in `libcuda.so.1`, a test has in itself.
#[cfg(test)]
use cuda as _;

mod api;

use dsl_cuda_calls::wire::{Reader, Writer};
use dsl_cuda_calls::OF_BLAS;
use dsl_cuda_joined::{give, Export, Lines};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{RwLock, RwLockReadGuard, RwLockWriteGuard};

static LINES: Lines = Lines::new(OF_BLAS, status);

/// `cublasStatus_t`, as far as this library says one by itself.
mod error {
    pub const INVALID_VALUE: i32 = 7;
    pub const INTERNAL: i32 = 14;
    pub const NOT_SUPPORTED: i32 = 15;
}

/// The driver's errors, which the way to the host has, as a status. cuBLAS's own are below them.
fn status(error: i32) -> i32 {
    const LAST: i32 = 16;
    /// `CUDA_ERROR_NOT_SUPPORTED`.
    const UNSUPPORTED: i32 = 801;
    match error {
        0..=LAST => error,
        UNSUPPORTED => error::NOT_SUPPORTED,
        _ => error::INTERNAL,
    }
}

/// What was said of handles and descriptions, of those that are not as they are made.
struct Said {
    /// Handles whose numbers the device has.
    there: BTreeMap<u64, ()>,
    /// Descriptions of products: what kind the numbers are, and who has them.
    products: BTreeMap<u64, (u32, u32)>,
    /// The stream each handle was given. A program gives the same one again before every product.
    streams: BTreeMap<u64, u64>,
}

static SAID: RwLock<Said> = RwLock::new(Said {
    there: BTreeMap::new(),
    products: BTreeMap::new(),
    streams: BTreeMap::new(),
});
/// Some handle has its numbers on the device. Most programs never have one.
static ANY: AtomicBool = AtomicBool::new(false);

fn said() -> RwLockReadGuard<'static, Said> {
    SAID.read().unwrap_or_else(|held| held.into_inner())
}

fn said_mut() -> RwLockWriteGuard<'static, Said> {
    SAID.write().unwrap_or_else(|held| held.into_inner())
}

/// Whether the numbers of a call with `handle` are the device's.
fn on_device(handle: u64) -> bool {
    ANY.load(Ordering::Acquire) && said().there.contains_key(&handle)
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
    pub use crate::api::exports::*;
}
