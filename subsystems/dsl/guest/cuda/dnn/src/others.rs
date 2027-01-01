//! What is asked of the library itself, and a handle's stream.

use crate::{error, give, wire};
use std::collections::BTreeMap;
use std::ffi::CStr;
use std::sync::{OnceLock, PoisonError, RwLock};

/// The stream each handle was given. A program gives the same one again before every layer.
static STREAMS: RwLock<BTreeMap<u64, u64>> = RwLock::new(BTreeMap::new());

/// The version of the library that the program came with, which the host's is of too: known without the
/// host, for programs ask it before they know whether they use the library at all.
fn version() -> [u32; 3] {
    static VERSION: OnceLock<[u32; 3]> = OnceLock::new();
    *VERSION.get_or_init(|| dsl_cuda_joined::version(dsl_cuda_calls::OF_DNN))
}

#[allow(non_snake_case, clippy::missing_safety_doc, unsafe_op_in_unsafe_fn)]
pub mod exports {
    use super::*;

    pub unsafe fn cudnnGetVersion() -> usize {
        let [major, minor, patch] = version();
        (major * 10_000 + minor * 100 + patch) as usize
    }

    pub unsafe fn cudnnGetProperty(which: u32, value: u64) -> i32 {
        let Some(&number) = version().get(which as usize) else {
            return error::BAD_PARAM;
        };
        if value == 0 {
            return error::NULL_POINTER;
        }
        give(value, number as i32);
        0
    }

    /// The parts of the host's library are of one package, so they are of one version.
    pub unsafe fn cudnnGraphVersionCheck() -> i32 {
        0
    }

    pub unsafe fn cudnnOpsVersionCheck() -> i32 {
        0
    }

    pub unsafe fn cudnnCnnVersionCheck() -> i32 {
        0
    }

    pub unsafe fn cudnnAdvVersionCheck() -> i32 {
        0
    }

    /// The runtime it was made with.
    pub unsafe fn cudnnGetCudartVersion() -> usize {
        let mut version = 0usize;
        wire::cudart_version((&raw mut version).cast());
        version
    }

    pub unsafe fn cudnnGetErrorString(status: u32) -> *const u8 {
        let name: &CStr = match status {
            0 => c"CUDNN_STATUS_SUCCESS",
            1001 => c"CUDNN_STATUS_NOT_INITIALIZED",
            1002 => c"CUDNN_STATUS_SUBLIBRARY_VERSION_MISMATCH",
            1003 => c"CUDNN_STATUS_SERIALIZATION_VERSION_MISMATCH",
            1004 => c"CUDNN_STATUS_DEPRECATED",
            1005 => c"CUDNN_STATUS_LICENSE_ERROR",
            1006 => c"CUDNN_STATUS_RUNTIME_IN_PROGRESS",
            1007 => c"CUDNN_STATUS_RUNTIME_FP_OVERFLOW",
            1008 => c"CUDNN_STATUS_SUBLIBRARY_LOADING_FAILED",
            2000 => c"CUDNN_STATUS_BAD_PARAM",
            2001 => c"CUDNN_STATUS_INVALID_VALUE",
            2002 => c"CUDNN_STATUS_BAD_PARAM_NULL_POINTER",
            2003 => c"CUDNN_STATUS_BAD_PARAM_MISALIGNED_POINTER",
            2004 => c"CUDNN_STATUS_BAD_PARAM_NOT_FINALIZED",
            2005 => c"CUDNN_STATUS_BAD_PARAM_OUT_OF_BOUND",
            2006 => c"CUDNN_STATUS_BAD_PARAM_SIZE_INSUFFICIENT",
            2007 => c"CUDNN_STATUS_BAD_PARAM_STREAM_MISMATCH",
            2008 => c"CUDNN_STATUS_BAD_PARAM_SHAPE_MISMATCH",
            2009 => c"CUDNN_STATUS_BAD_PARAM_DUPLICATED_ENTRIES",
            2010 => c"CUDNN_STATUS_BAD_PARAM_ATTRIBUTE_TYPE",
            2011 => c"CUDNN_STATUS_BAD_PARAM_CUDA_GRAPH_MISMATCH",
            2012 => c"CUDNN_STATUS_BAD_PARAM_DESCRIPTOR_TYPE",
            3000 => c"CUDNN_STATUS_NOT_SUPPORTED",
            3001 => c"CUDNN_STATUS_NOT_SUPPORTED_GRAPH_PATTERN",
            3002 => c"CUDNN_STATUS_NOT_SUPPORTED_SHAPE",
            3003 => c"CUDNN_STATUS_NOT_SUPPORTED_DATA_TYPE",
            3004 => c"CUDNN_STATUS_NOT_SUPPORTED_LAYOUT",
            3005 => c"CUDNN_STATUS_NOT_SUPPORTED_INCOMPATIBLE_CUDA_DRIVER",
            3006 => c"CUDNN_STATUS_NOT_SUPPORTED_INCOMPATIBLE_CUDART",
            3007 => c"CUDNN_STATUS_NOT_SUPPORTED_ARCH_MISMATCH",
            3008 => c"CUDNN_STATUS_NOT_SUPPORTED_RUNTIME_PREREQUISITE_MISSING",
            3009 => c"CUDNN_STATUS_NOT_SUPPORTED_SUBLIBRARY_UNAVAILABLE",
            3010 => c"CUDNN_STATUS_NOT_SUPPORTED_SHARED_MEMORY_INSUFFICIENT",
            3011 => c"CUDNN_STATUS_NOT_SUPPORTED_PADDING",
            3012 => c"CUDNN_STATUS_NOT_SUPPORTED_BAD_LAUNCH_PARAM",
            3013 => c"CUDNN_STATUS_NOT_SUPPORTED_CUDA_GRAPH_NATIVE_API",
            4000 => c"CUDNN_STATUS_INTERNAL_ERROR",
            4001 => c"CUDNN_STATUS_INTERNAL_ERROR_COMPILATION_FAILED",
            4002 => c"CUDNN_STATUS_INTERNAL_ERROR_UNEXPECTED_VALUE",
            4003 => c"CUDNN_STATUS_INTERNAL_ERROR_HOST_ALLOCATION_FAILED",
            4004 => c"CUDNN_STATUS_INTERNAL_ERROR_DEVICE_ALLOCATION_FAILED",
            4005 => c"CUDNN_STATUS_INTERNAL_ERROR_BAD_LAUNCH_PARAM",
            4006 => c"CUDNN_STATUS_INTERNAL_ERROR_TEXTURE_CREATION_FAILED",
            5000 => c"CUDNN_STATUS_EXECUTION_FAILED",
            5001 => c"CUDNN_STATUS_EXECUTION_FAILED_CUDA_DRIVER",
            5002 => c"CUDNN_STATUS_EXECUTION_FAILED_CUBLAS",
            5003 => c"CUDNN_STATUS_EXECUTION_FAILED_CUDART",
            5004 => c"CUDNN_STATUS_EXECUTION_FAILED_CURAND",
            _ => c"CUDNN_UNKNOWN_STATUS",
        };
        name.as_ptr().cast()
    }

    pub unsafe fn cudnnGetLastErrorString(message: u64, size: usize) -> i32 {
        if message == 0 || size == 0 {
            return error::BAD_PARAM;
        }
        give(message, 0u8);
        wire::last_error(message as *mut u8, size)
    }

    pub unsafe fn cudnnSetStream(handle: u64, stream: u64) -> i32 {
        let known = STREAMS.read().unwrap_or_else(PoisonError::into_inner);
        let is_same = known.get(&handle) == Some(&stream);
        drop(known);
        if is_same {
            return 0;
        }
        let result = wire::cudnnSetStream(handle, stream);
        if result == 0 {
            let mut known = STREAMS.write().unwrap_or_else(PoisonError::into_inner);
            known.insert(handle, stream);
        }
        result
    }

    pub unsafe fn cudnnDestroy(handle: u64) -> i32 {
        let mut known = STREAMS.write().unwrap_or_else(PoisonError::into_inner);
        known.remove(&handle);
        drop(known);
        wire::cudnnDestroy(handle)
    }
}
