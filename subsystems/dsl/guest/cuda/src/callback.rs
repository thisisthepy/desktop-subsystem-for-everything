//! Functions of the program that the driver calls.
//!
//! The host knows each by a number and asks for it over the process's own connection. They run on
//! one thread of the library's, one after another, which CUDA leaves open.

use crate::{done, either, error, give, wire, LINES};
use dsl_cuda_calls::Ask;
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

/// A function, with what it is given.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Callback {
    /// A graph's host node: the function and its data. It runs each time the graph does.
    Node(u64, u64),
    /// `cuLaunchHostFunc`.
    Once(u64, u64),
    /// `cuStreamAddCallback`, with the stream.
    Stream(u64, u64, u64),
    /// What a user object's end calls.
    Object(u64, u64),
    /// How much shared memory a block of some size needs.
    Shared(u64),
}

static CALLBACKS: Mutex<BTreeMap<u64, Callback>> = Mutex::new(BTreeMap::new());

fn callbacks() -> MutexGuard<'static, BTreeMap<u64, Callback>> {
    CALLBACKS.lock().unwrap_or_else(|held| held.into_inner())
}

/// Gives a function a number the host can ask for.
pub fn number(callback: Callback) -> Result<u64, i32> {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    LINES.listen(|| Arc::new(answer))?;
    let mut callbacks = callbacks();
    // A graph's node that is made again and again with the same function needs one number.
    if let Callback::Node(..) = callback {
        if let Some((&id, _)) = callbacks.iter().find(|(_, had)| **had == callback) {
            return Ok(id);
        }
    }
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    callbacks.insert(id, callback);
    Ok(id)
}

/// The function of a number.
pub fn of(id: u64) -> Option<Callback> {
    callbacks().get(&id).copied()
}

/// The host will not ask for it any more.
fn forget(id: u64) {
    callbacks().remove(&id);
}

fn answer(ask: Ask) -> u64 {
    let callback = {
        let mut callbacks = callbacks();
        match callbacks.get(&ask.id).copied() {
            Some(once @ (Callback::Once(..) | Callback::Stream(..) | Callback::Object(..))) => {
                callbacks.remove(&ask.id);
                Some(once)
            }
            other => other,
        }
    };
    // SAFETY: each is the function the program gave for this, with the arguments it takes.
    unsafe {
        match callback {
            Some(
                Callback::Node(function, data)
                | Callback::Once(function, data)
                | Callback::Object(function, data),
            ) => {
                let function: unsafe extern "C" fn(u64) = std::mem::transmute(function as usize);
                function(data);
                0
            }
            Some(Callback::Stream(function, stream, data)) => {
                let function: unsafe extern "C" fn(u64, i32, u64) =
                    std::mem::transmute(function as usize);
                function(stream, ask.given[0] as i32, data);
                0
            }
            Some(Callback::Shared(function)) => {
                let function: unsafe extern "C" fn(i32) -> usize =
                    std::mem::transmute(function as usize);
                function(ask.given[0] as i32) as u64
            }
            None => 0,
        }
    }
}

/// The exported functions.
#[allow(
    non_snake_case,
    clippy::missing_safety_doc,
    clippy::too_many_arguments,
    unsafe_op_in_unsafe_fn
)]
pub mod exports {
    use super::*;

    /// Has the host ask for the function, unless it cannot.
    unsafe fn with(callback: Callback, call: impl FnOnce(u64) -> i32) -> i32 {
        let id = match number(callback) {
            Ok(id) => id,
            Err(error) => return error,
        };
        let result = call(id);
        if result != 0 {
            // An error of an earlier call says nothing about this one, whose number the host may
            // still ask for. One that was never sent leaves only its number behind.
            if matches!(callback, Callback::Shared(_) | Callback::Object(..)) {
                forget(id);
            }
        }
        result
    }

    /// How the driver's thread waits for the function is the host driver's own matter.
    pub unsafe fn cuLaunchHostFunc_v2(
        hStream: u64,
        fn_: u64,
        userData: u64,
        _mode: u32,
        own: bool,
    ) -> i32 {
        cuLaunchHostFunc(hStream, fn_, userData, own)
    }

    pub unsafe fn cuLaunchHostFunc(hStream: u64, fn_: u64, userData: u64, own: bool) -> i32 {
        if fn_ == 0 {
            return error::INVALID_VALUE;
        }
        // In a graph it runs as often as that does.
        let callback = if crate::copy::capturing(hStream, own) {
            Callback::Node(fn_, userData)
        } else {
            Callback::Once(fn_, userData)
        };
        with(callback, |id| {
            wire::host_function(hStream, u32::from(own), id)
        })
    }

    pub unsafe fn cuStreamAddCallback(
        hStream: u64,
        callback: u64,
        userData: u64,
        flags: u32,
        own: bool,
    ) -> i32 {
        if callback == 0 {
            return error::INVALID_VALUE;
        }
        with(Callback::Stream(callback, hStream, userData), |id| {
            wire::stream_callback(hStream, u32::from(own), id, flags)
        })
    }

    pub unsafe fn cuUserObjectCreate(
        object_out: u64,
        ptr: u64,
        destroy: u64,
        initialRefcount: u32,
        flags: u32,
    ) -> i32 {
        if destroy == 0 || object_out == 0 {
            return error::INVALID_VALUE;
        }
        with(Callback::Object(destroy, ptr), |id| {
            wire::user_object(object_out as *mut u8, id, initialRefcount, flags)
        })
    }

    pub unsafe fn cuOccupancyMaxPotentialBlockSizeWithFlags(
        minGridSize: u64,
        blockSize: u64,
        func: u64,
        blockSizeToDynamicSMemSize: u64,
        dynamicSMemSize: usize,
        blockSizeLimit: i32,
        flags: u32,
    ) -> i32 {
        let (mut grid, mut block) = (0i32, 0i32);
        let mut ask = |id: u64| {
            wire::best_block(
                (&raw mut grid).cast(),
                (&raw mut block).cast(),
                func,
                id,
                dynamicSMemSize,
                blockSizeLimit,
                flags,
            )
        };
        if blockSizeToDynamicSMemSize == 0 {
            done!(ask(0));
        } else {
            let mut number = 0;
            let result = with(Callback::Shared(blockSizeToDynamicSMemSize), |id| {
                number = id;
                ask(id)
            });
            forget(number);
            done!(result);
        }
        give(minGridSize as *mut u8, grid);
        give(blockSize as *mut u8, block);
        0
    }

    pub unsafe fn cuOccupancyMaxPotentialBlockSize(
        minGridSize: u64,
        blockSize: u64,
        func: u64,
        blockSizeToDynamicSMemSize: u64,
        dynamicSMemSize: usize,
        blockSizeLimit: i32,
    ) -> i32 {
        cuOccupancyMaxPotentialBlockSizeWithFlags(
            minGridSize,
            blockSize,
            func,
            blockSizeToDynamicSMemSize,
            dynamicSMemSize,
            blockSizeLimit,
            0,
        )
    }

    pub unsafe fn cuStreamBeginCapture_v2(hStream: u64, mode: u32, own: bool) -> i32 {
        began(either!(
            own,
            cuStreamBeginCapture_v2,
            cuStreamBeginCapture_v2_ptsz,
            (hStream, mode)
        ))
    }

    pub unsafe fn cuStreamBeginCapture(hStream: u64, own: bool) -> i32 {
        began(either!(
            own,
            cuStreamBeginCapture,
            cuStreamBeginCapture_ptsz,
            (hStream)
        ))
    }

    pub unsafe fn cuStreamBeginCaptureToGraph(
        hStream: u64,
        hGraph: u64,
        dependencies: *const u8,
        dependencyData: *const u8,
        numDependencies: usize,
        mode: u32,
        own: bool,
    ) -> i32 {
        began(either!(
            own,
            cuStreamBeginCaptureToGraph,
            cuStreamBeginCaptureToGraph_ptsz,
            (
                hStream,
                hGraph,
                dependencies,
                dependencyData,
                numDependencies,
                mode
            )
        ))
    }

    fn began(result: i32) -> i32 {
        if result == 0 {
            crate::copy::capture(true);
        }
        result
    }

    pub unsafe fn cuStreamEndCapture(hStream: u64, phGraph: *mut u8, own: bool) -> i32 {
        let result = either!(
            own,
            cuStreamEndCapture,
            cuStreamEndCapture_ptsz,
            (hStream, phGraph)
        );
        if result == 0 {
            crate::copy::capture(false);
        }
        result
    }
}
