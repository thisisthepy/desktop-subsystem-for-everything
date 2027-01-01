//! `libcudart.so.12` of DSL's guest: the CUDA runtime, which PyTorch and what the compiler makes of
//! a program stand on.
//!
//! The runtime of the host does it, NVIDIA's own of the same version, beside the host's driver. A
//! program's kernels are registered there, under the addresses the program knows them by. What the
//! runtime and the driver have in common (streams, events, memory, copies, graphs, and a kernel
//! once it is known) goes to the driver as the program's own calls of the driver API do
//! (`libcuda.so.1`), so that memory of the program is used where it is.
//!
//! Loading this library asks nobody for anything. The host hears of a program with its first call.
//!
//! - [`parts`]: the program's kernels and variables;
//! - [`launch`]: running them;
//! - [`nodes`]: what a graph is told of its nodes;
//! - [`api`]: the rest.

// Programs made with CUDA 13 have another library, `libcudart.so.13`, which is this code too: some of
// its functions have names there that older ones had, and those are not there.
#![allow(dead_code)]

// What a program has in `libcuda.so.1`, a test has in itself.
#[cfg(test)]
use cuda as _;

mod api;
mod driver;
mod launch;
mod nodes;
mod parts;

use dsl_cuda_calls::wire::{Reader, Writer};
use dsl_cuda_calls::OF_RUNTIME;
use dsl_cuda_joined::{give, Bytes, Export, Lines};
use std::cell::Cell;
use std::sync::atomic::AtomicBool;

/// The library's calls. The numbers of its errors are the driver's.
static LINES: Lines = Lines::new(OF_RUNTIME, |error| error);

/// The program registered kernels the host does not know yet.
static WAITING: AtomicBool = AtomicBool::new(false);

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

/// What the exported functions are made of, by their names.
#[allow(non_snake_case)]
mod own {
    pub use crate::api::exports::*;
}

/// `cudaError_t`, as far as this library says one by itself. The numbers are the driver's.
mod error {
    pub const INVALID_VALUE: i32 = 1;
    pub const INVALID_IMAGE: i32 = 200;
    pub const MISSING_CONFIGURATION: i32 = 52;
    pub const NOT_READY: i32 = 600;
}

thread_local! {
    /// The error of an earlier call, for who asks for it later.
    static LAST: Cell<i32> = const { Cell::new(0) };
    /// The runtime has a device on this thread.
    static BEGUN: Cell<bool> = const { Cell::new(false) };
    /// The context of a device that this thread began to use.
    static DEVICE: Cell<Option<(u64, i32)>> = const { Cell::new(None) };
}

/// Keeps an error for `cudaGetLastError`. That a stream is still at work is none.
fn noted(result: i32) -> i32 {
    if result != 0 && result != error::NOT_READY {
        let _ = LAST.try_with(|last| last.set(result));
    }
    result
}

fn context() -> u64 {
    let mut context = 0;
    // SAFETY: a word to write.
    let result = unsafe { driver::cuCtxGetCurrent(&mut context) };
    if result == 0 {
        context
    } else {
        0
    }
}

/// Has the runtime use `device` on this thread, or for -1 the one it would.
fn use_device(device: i32) -> Result<(), i32> {
    // SAFETY: a number.
    match unsafe { wire::begin(device) } {
        0 => {}
        error => return Err(error),
    }
    let _ = BEGUN.try_with(|begun| begun.set(true));
    let mut used = device;
    if device < 0 {
        // SAFETY: a word to write.
        let result = unsafe { wire::cudaGetDevice((&raw mut used).cast()) };
        if result != 0 {
            return Err(result);
        }
    }
    let _ = DEVICE.try_with(|kept| kept.set(Some((context(), used))));
    Ok(())
}

/// What is before a call that works on a device: the host knows this program's kernels, and the
/// runtime has a device on this thread.
fn begin() -> Result<(), i32> {
    parts::tell()?;
    if BEGUN.try_with(Cell::get) == Ok(true) {
        return Ok(());
    }
    use_device(-1)
}

/// The device this thread uses.
fn device() -> Result<i32, i32> {
    if let Ok(Some((of, device))) = DEVICE.try_with(Cell::get) {
        // The driver API may have changed the context.
        if of != 0 && of == context() {
            return Ok(device);
        }
    }
    let mut device = 0;
    // SAFETY: a word to write.
    match unsafe { wire::cudaGetDevice((&raw mut device).cast()) } {
        0 => Ok(device),
        error => Err(error),
    }
}
