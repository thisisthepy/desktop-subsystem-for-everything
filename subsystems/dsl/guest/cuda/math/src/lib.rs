//! cuFFT, cuSPARSE and the dense part of cuSOLVER of DSL's guest, done by the host's.
//!
//! As with cuBLAS, the host has NVIDIA's own for Windows, of the version the program came with, and a
//! call is after the copies and launches before it. What they work on is where the device has it: only
//! addresses go over. Each is a library of its own for programs, and nearly all of it comes from the
//! definition of its calls. What is written here is what a library has to know by itself:
//!
//! - the stream a handle has, which programs give it again before every call ([`Streams`]);
//! - whose the numbers of a handle's calls are ([`sparse`]);
//! - the words for its errors.

// What a program has in `libcuda.so.1`, a test has in itself.
#[cfg(test)]
use cuda as _;

use std::collections::BTreeMap;
use std::sync::{PoisonError, RwLock};

pub mod fft;
pub mod solver;
pub mod sparse;

/// The driver's errors, which the way to the host has, as the library's own. Its own are below 100.
fn status(error: i32, unsupported: i32, internal: i32) -> i32 {
    /// `CUDA_ERROR_NOT_SUPPORTED`.
    const UNSUPPORTED: i32 = 801;
    match error {
        0..=99 => error,
        UNSUPPORTED => unsupported,
        _ => internal,
    }
}

/// The stream each handle was given.
struct Streams(RwLock<BTreeMap<u64, u64>>);

impl Streams {
    const fn new() -> Self {
        Self(RwLock::new(BTreeMap::new()))
    }

    /// Gives a handle its stream by `tell`, unless it is the one it has.
    fn set(&self, handle: u64, stream: u64, tell: impl FnOnce() -> i32) -> i32 {
        let known = self.0.read().unwrap_or_else(PoisonError::into_inner);
        let is_same = known.get(&handle) == Some(&stream);
        drop(known);
        if is_same {
            return 0;
        }
        let result = tell();
        if result == 0 {
            let mut known = self.0.write().unwrap_or_else(PoisonError::into_inner);
            known.insert(handle, stream);
        }
        result
    }

    /// The handle is gone, and its number may be another's.
    fn forget(&self, handle: u64) {
        let mut known = self.0.write().unwrap_or_else(PoisonError::into_inner);
        known.remove(&handle);
    }
}
