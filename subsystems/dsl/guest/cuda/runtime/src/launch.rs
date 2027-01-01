//! Running a program's kernels.

use crate::{driver, error, noted, parts};
use std::cell::RefCell;

/// `dim3`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Shape {
    pub x: u32,
    pub y: u32,
    pub z: u32,
}

/// What the compiler writes `f<<<grid, block, shared, stream>>>()` down as, before it calls `f`.
#[derive(Clone, Copy, Default)]
struct Configuration {
    grid: Shape,
    block: Shape,
    shared: usize,
    stream: u64,
}

thread_local! {
    static CONFIGURED: RefCell<Vec<Configuration>> = const { RefCell::new(Vec::new()) };
}

#[allow(non_snake_case, clippy::missing_safety_doc)]
mod compiler {
    use super::*;

    #[no_mangle]
    pub extern "C" fn __cudaPushCallConfiguration(
        grid: Shape,
        block: Shape,
        shared: usize,
        stream: u64,
    ) -> i32 {
        let this = Configuration {
            grid,
            block,
            shared,
            stream,
        };
        CONFIGURED.with_borrow_mut(|configured| configured.push(this));
        0
    }

    #[no_mangle]
    pub unsafe extern "C" fn __cudaPopCallConfiguration(
        grid: *mut Shape,
        block: *mut Shape,
        shared: *mut usize,
        stream: *mut u64,
    ) -> i32 {
        let Some(this) = CONFIGURED.with_borrow_mut(Vec::pop) else {
            return noted(error::MISSING_CONFIGURATION);
        };
        // SAFETY: the compiler's own places.
        unsafe {
            grid.write(this.grid);
            block.write(this.block);
            shared.write(this.shared);
            stream.write(this.stream);
        }
        0
    }

    #[no_mangle]
    pub unsafe extern "C" fn cudaLaunchKernel(
        func: u64,
        grid: Shape,
        block: Shape,
        args: u64,
        shared: usize,
        stream: u64,
    ) -> i32 {
        let Ok(shared) = u32::try_from(shared) else {
            return noted(error::INVALID_VALUE);
        };
        noted(match parts::kernel(func) {
            // SAFETY: the driver's handle, and the addresses of the arguments.
            Ok(function) => unsafe {
                driver::cuLaunchKernel(
                    function, grid.x, grid.y, grid.z, block.x, block.y, block.z, shared, stream,
                    args, 0,
                )
            },
            Err(error) => error,
        })
    }

    #[no_mangle]
    pub unsafe extern "C" fn cudaLaunchCooperativeKernel(
        func: u64,
        grid: Shape,
        block: Shape,
        args: u64,
        shared: usize,
        stream: u64,
    ) -> i32 {
        let Ok(shared) = u32::try_from(shared) else {
            return noted(error::INVALID_VALUE);
        };
        noted(match parts::kernel(func) {
            // SAFETY: as above.
            Ok(function) => unsafe {
                driver::cuLaunchCooperativeKernel(
                    function, grid.x, grid.y, grid.z, block.x, block.y, block.z, shared, stream,
                    args,
                )
            },
            Err(error) => error,
        })
    }

    /// What a program compiled by CUDA 13 asks once for each of its kernels.
    #[no_mangle]
    pub unsafe extern "C" fn __cudaGetKernel(to: *mut u64, func: u64) -> i32 {
        noted(match parts::whole_kernel(func) {
            Ok(kernel) => {
                // SAFETY: the compiler's own place.
                unsafe { to.write(kernel) };
                0
            }
            Err(error) => error,
        })
    }

    /// And how it runs them. The driver takes a kernel where it takes a function.
    #[no_mangle]
    pub unsafe extern "C" fn __cudaLaunchKernel(
        kernel: u64,
        grid: Shape,
        block: Shape,
        args: u64,
        shared: usize,
        stream: u64,
    ) -> i32 {
        let Ok(shared) = u32::try_from(shared) else {
            return noted(error::INVALID_VALUE);
        };
        noted(match crate::begin() {
            // SAFETY: the driver's handle, which it looks at, and the addresses of the arguments.
            Ok(()) => unsafe {
                driver::cuLaunchKernel(
                    kernel, grid.x, grid.y, grid.z, block.x, block.y, block.z, shared, stream,
                    args, 0,
                )
            },
            Err(error) => error,
        })
    }

    /// The configuration is the driver's: the shape of the grid and of a block, the bytes of shared
    /// memory, the stream and the attributes are in the same places, and mean the same.
    #[no_mangle]
    pub unsafe extern "C" fn cudaLaunchKernelExC(config: u64, func: u64, args: u64) -> i32 {
        if config == 0 {
            return noted(error::INVALID_VALUE);
        }
        noted(match parts::kernel(func) {
            // SAFETY: as above.
            Ok(function) => unsafe { driver::cuLaunchKernelEx(config, function, args, 0) },
            Err(error) => error,
        })
    }
}
