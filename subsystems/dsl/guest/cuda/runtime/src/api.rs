//! The runtime's functions but for those of a program's kernels.

use crate::{
    begin, device, driver, error, give, noted, parts, use_device, wire, Bytes, BEGUN, LAST,
};
use std::collections::BTreeMap;
use std::ffi::CStr;
use std::sync::Mutex;

/// A version of the runtime, as `cudaRuntimeGetVersion` has it. Asked once.
fn version() -> i32 {
    static VERSION: Mutex<i32> = Mutex::new(0);
    let mut version = VERSION.lock().unwrap_or_else(|held| held.into_inner());
    if *version == 0 {
        // SAFETY: a word to write.
        unsafe { wire::cudaRuntimeGetVersion((&raw mut *version).cast()) };
    }
    *version
}

/// The host's runtime's name (1) or description (0) of an error, which stays.
fn text(which: u32, error: i32) -> *const u8 {
    static TEXTS: Mutex<BTreeMap<(u32, i32), &'static CStr>> = Mutex::new(BTreeMap::new());
    let mut texts = TEXTS.lock().unwrap_or_else(|held| held.into_inner());
    if let Some(text) = texts.get(&(which, error)) {
        return text.as_ptr().cast();
    }
    let (mut room, mut size) = ([0u8; 512], 0usize);
    // SAFETY: room for as many bytes, and a word.
    let told = unsafe {
        wire::runtime_text(
            which,
            error,
            room.as_mut_ptr(),
            room.len(),
            (&raw mut size).cast(),
        )
    };
    if told != 0 {
        // Not kept: the host may be there the next time.
        return c"unrecognized error code".as_ptr().cast();
    }
    let text = std::ffi::CString::new(&room[..size.min(room.len())]).unwrap_or_default();
    let text: &'static CStr = Box::leak(text.into_boxed_c_str());
    texts.insert((which, error), text);
    text.as_ptr().cast()
}

/// Calls the driver once the runtime has a device here, and keeps an error.
macro_rules! on_device {
    ($call:expr) => {
        noted(match begin() {
            // SAFETY: the driver's function of the same meaning takes what this one was given.
            Ok(()) => unsafe { $call },
            Err(error) => error,
        })
    };
}

/// Functions that are the driver's by another name.
macro_rules! the_drivers {
    ($($name:ident($($argument:ident: $kind:ty),*) => $driver:ident($($given:expr),*);)*) => {$(
        pub unsafe fn $name($($argument: $kind),*) -> i32 {
            on_device!(driver::$driver($($given),*))
        }
    )*};
}

/// The context of another device, which it has from here on if it had none.
fn context_of(device: i32) -> Result<u64, i32> {
    let mut context = 0;
    // SAFETY: a word to write. The runtime keeps the context of a device it uses: this only asks.
    unsafe {
        match driver::cuDevicePrimaryCtxRetain(&mut context, device) {
            0 => {
                driver::cuDevicePrimaryCtxRelease_v2(device);
                Ok(context)
            }
            error => Err(error),
        }
    }
}

/// `CUDA_MEMCPY2D` between places of which the driver finds out what they are.
fn plane(to: u64, to_pitch: usize, from: u64, from_pitch: usize, shape: [usize; 2]) -> [u64; 16] {
    /// `CU_MEMORYTYPE_UNIFIED`.
    const ANY: u64 = 4;
    let mut about = [0; 16];
    for (first, at, pitch) in [(0, from, from_pitch), (7, to, to_pitch)] {
        about[first + 2] = ANY;
        about[first + 4] = at;
        about[first + 6] = pitch as u64;
    }
    about[14] = shape[0] as u64;
    about[15] = shape[1] as u64;
    about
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

    pub unsafe fn cudaGetDeviceCount(count: *mut u8) -> i32 {
        noted(wire::cudaGetDeviceCount(count))
    }

    pub unsafe fn cudaGetDevice(to: *mut u8) -> i32 {
        if to.is_null() {
            return noted(error::INVALID_VALUE);
        }
        match device() {
            Ok(device) => {
                give(to as u64, device);
                0
            }
            Err(error) => noted(error),
        }
    }

    pub unsafe fn cudaSetDevice(device: i32) -> i32 {
        noted(match parts::tell().and_then(|()| use_device(device)) {
            Ok(()) => 0,
            Err(error) => error,
        })
    }

    pub unsafe fn cudaDeviceReset() -> i32 {
        let used = match device() {
            Ok(device) => device,
            Err(error) => return noted(error),
        };
        let result = driver::cuDevicePrimaryCtxReset_v2(used);
        parts::forget();
        let _ = BEGUN.try_with(|begun| begun.set(false));
        noted(result)
    }

    pub unsafe fn cudaGetDeviceProperties_v2(prop: *mut u8, device: i32) -> i32 {
        noted(wire::cudaGetDeviceProperties_v2(prop, device))
    }

    pub unsafe fn cudaGetDeviceProperties_in13(prop: *mut u8, device: i32) -> i32 {
        noted(wire::cudaGetDeviceProperties_in13(prop, device))
    }

    pub unsafe fn cudaDeviceGetAttribute(value: *mut u8, attr: u32, device: i32) -> i32 {
        noted(wire::cudaDeviceGetAttribute(value, attr, device))
    }

    pub unsafe fn cudaDeviceCanAccessPeer(to: *mut u8, device: i32, peerDevice: i32) -> i32 {
        noted(wire::cudaDeviceCanAccessPeer(to, device, peerDevice))
    }

    pub unsafe fn cudaDeviceEnablePeerAccess(peerDevice: i32, flags: u32) -> i32 {
        on_device!(wire::cudaDeviceEnablePeerAccess(peerDevice, flags))
    }

    pub unsafe fn cudaDeviceGetPCIBusId(pciBusId: *mut u8, len: i32, device: i32) -> i32 {
        noted(wire::cudaDeviceGetPCIBusId(pciBusId, len, device))
    }

    pub unsafe fn cudaDeviceGetByPCIBusId(device: *mut u8, pciBusId: *const u8) -> i32 {
        noted(wire::cudaDeviceGetByPCIBusId(device, pciBusId))
    }

    pub unsafe fn cudaRuntimeGetVersion(to: *mut u8) -> i32 {
        noted(wire::cudaRuntimeGetVersion(to))
    }

    pub unsafe fn cudaFuncGetAttributes(attr: *mut u8, func: u64) -> i32 {
        on_device!(wire::cudaFuncGetAttributes(attr, func))
    }

    pub unsafe fn cudaFuncSetAttribute(func: u64, attr: u32, value: i32) -> i32 {
        on_device!(wire::cudaFuncSetAttribute(func, attr, value))
    }

    pub unsafe fn cudaOccupancyMaxActiveBlocksPerMultiprocessor(
        numBlocks: *mut u8,
        func: u64,
        blockSize: i32,
        dynamicSMemSize: usize,
    ) -> i32 {
        on_device!(wire::cudaOccupancyMaxActiveBlocksPerMultiprocessor(
            numBlocks,
            func,
            blockSize,
            dynamicSMemSize
        ))
    }

    pub unsafe fn cudaOccupancyMaxActiveBlocksPerMultiprocessorWithFlags(
        numBlocks: *mut u8,
        func: u64,
        blockSize: i32,
        dynamicSMemSize: usize,
        flags: u32,
    ) -> i32 {
        on_device!(
            wire::cudaOccupancyMaxActiveBlocksPerMultiprocessorWithFlags(
                numBlocks,
                func,
                blockSize,
                dynamicSMemSize,
                flags
            )
        )
    }

    pub unsafe fn cudaGetFuncBySymbol(to: u64, key: u64) -> i32 {
        noted(match parts::kernel(key) {
            Ok(function) => {
                give(to, function);
                0
            }
            Err(error) => error,
        })
    }

    pub unsafe fn cudaGetKernel(to: u64, key: u64) -> i32 {
        noted(match parts::whole_kernel(key) {
            Ok(kernel) => {
                give(to, kernel);
                0
            }
            Err(error) => error,
        })
    }

    pub unsafe fn cudaGetSymbolAddress(to: u64, key: u64) -> i32 {
        let mut size = 0usize;
        on_device!(wire::variable(to as *mut u8, (&raw mut size).cast(), key))
    }

    pub unsafe fn cudaGetSymbolSize(to: u64, key: u64) -> i32 {
        let mut at = 0u64;
        on_device!(wire::variable((&raw mut at).cast(), to as *mut u8, key))
    }

    pub unsafe fn cudaGetLastError() -> i32 {
        LAST.try_with(|last| last.replace(0)).unwrap_or(0)
    }

    pub unsafe fn cudaPeekAtLastError() -> i32 {
        LAST.try_with(std::cell::Cell::get).unwrap_or(0)
    }

    pub unsafe fn cudaGetErrorName(error: i32) -> *const u8 {
        text(1, error)
    }

    pub unsafe fn cudaGetErrorString(error: i32) -> *const u8 {
        text(0, error)
    }

    pub unsafe fn cudaDriverGetVersion(to: u64) -> i32 {
        noted(driver::cuDriverGetVersion(to))
    }

    /// The driver's functions are those of `libcuda.so.1`.
    pub unsafe fn cudaGetDriverEntryPoint(symbol: u64, to: u64, flags: u64, status: u64) -> i32 {
        let version = version();
        noted(driver::cuGetProcAddress_v2(
            symbol, to, version, flags, status,
        ))
    }

    pub unsafe fn cudaGetDriverEntryPointByVersion(
        symbol: u64,
        to: u64,
        cudaVersion: u32,
        flags: u64,
        status: u64,
    ) -> i32 {
        let version = cudaVersion as i32;
        noted(driver::cuGetProcAddress_v2(
            symbol, to, version, flags, status,
        ))
    }

    pub unsafe fn cudaGetExportTable(to: u64, name: u64) -> i32 {
        noted(driver::cuGetExportTable(to, name))
    }

    /// Nothing at all is memory too.
    pub unsafe fn cudaMalloc(to: u64, size: usize) -> i32 {
        if size == 0 {
            give(to, 0u64);
            return 0;
        }
        on_device!(driver::cuMemAlloc_v2(to, size))
    }

    pub unsafe fn cudaMallocManaged(to: u64, size: usize, flags: u32) -> i32 {
        on_device!(driver::cuMemAllocManaged(to, size, flags))
    }

    pub unsafe fn cudaFree(at: u64) -> i32 {
        if at == 0 {
            return 0;
        }
        on_device!(driver::cuMemFree_v2(at))
    }

    pub unsafe fn cudaMallocHost(to: u64, size: usize) -> i32 {
        cudaHostAlloc(to, size, 0)
    }

    pub unsafe fn cudaHostAlloc(to: u64, size: usize, flags: u32) -> i32 {
        if size == 0 {
            give(to, 0u64);
            return 0;
        }
        on_device!(driver::cuMemHostAlloc(to, size, flags))
    }

    pub unsafe fn cudaFreeHost(at: u64) -> i32 {
        if at == 0 {
            return 0;
        }
        on_device!(driver::cuMemFreeHost(at))
    }

    /// Where memory is, the driver finds out for every copy: the program's word for it is no more
    /// than a hint.
    pub unsafe fn cudaMemcpy(to: u64, from: u64, count: usize, _kind: u32) -> i32 {
        if count == 0 {
            return 0;
        }
        on_device!(driver::cuMemcpy(to, from, count))
    }

    pub unsafe fn cudaMemcpyAsync(to: u64, from: u64, count: usize, _: u32, stream: u64) -> i32 {
        if count == 0 {
            return 0;
        }
        on_device!(driver::cuMemcpyAsync(to, from, count, stream))
    }

    pub unsafe fn cudaMemcpy2D(
        to: u64,
        dpitch: usize,
        from: u64,
        spitch: usize,
        width: usize,
        height: usize,
        _kind: u32,
    ) -> i32 {
        if width == 0 || height == 0 {
            return 0;
        }
        let about = plane(to, dpitch, from, spitch, [width, height]);
        on_device!(driver::cuMemcpy2DUnaligned_v2(&about))
    }

    pub unsafe fn cudaMemcpy2DAsync(
        to: u64,
        dpitch: usize,
        from: u64,
        spitch: usize,
        width: usize,
        height: usize,
        _kind: u32,
        stream: u64,
    ) -> i32 {
        if width == 0 || height == 0 {
            return 0;
        }
        let about = plane(to, dpitch, from, spitch, [width, height]);
        on_device!(driver::cuMemcpy2DAsync_v2(&about, stream))
    }

    pub unsafe fn cudaMemcpyPeer(to: u64, there: i32, from: u64, here: i32, count: usize) -> i32 {
        if count == 0 {
            return 0;
        }
        on_device!(match (context_of(there), context_of(here)) {
            (Ok(there), Ok(here)) => driver::cuMemcpyPeer(to, there, from, here, count),
            (Err(error), _) | (_, Err(error)) => error,
        })
    }

    pub unsafe fn cudaMemcpyPeerAsync(
        to: u64,
        there: i32,
        from: u64,
        here: i32,
        count: usize,
        stream: u64,
    ) -> i32 {
        if count == 0 {
            return 0;
        }
        on_device!(match (context_of(there), context_of(here)) {
            (Ok(there), Ok(here)) => {
                driver::cuMemcpyPeerAsync(to, there, from, here, count, stream)
            }
            (Err(error), _) | (_, Err(error)) => error,
        })
    }

    pub unsafe fn cudaMemset(at: u64, value: i32, count: usize) -> i32 {
        if count == 0 {
            return 0;
        }
        on_device!(driver::cuMemsetD8_v2(at, value as u8, count))
    }

    pub unsafe fn cudaMemsetAsync(at: u64, value: i32, count: usize, stream: u64) -> i32 {
        if count == 0 {
            return 0;
        }
        on_device!(driver::cuMemsetD8Async(at, value as u8, count, stream))
    }

    /// `cudaPointerAttributes`: what memory it is, whose, and where the device and the program have
    /// it. Memory nobody told the device of is the program's own.
    pub unsafe fn cudaPointerGetAttributes(attributes: u64, at: u64) -> i32 {
        /// `cudaMemoryTypeUnregistered`, `cudaMemoryTypeManaged` and `cudaInvalidDeviceId`.
        const NOBODYS: u32 = 0;
        const MANAGED: u32 = 3;
        const NO_DEVICE: i32 = -2;
        /// The driver's names of what is asked: the memory's type, whether it is managed, the
        /// device, its address there, and that here.
        const WHICH: [u32; 5] = [2, 8, 9, 3, 4];
        if attributes == 0 {
            return noted(error::INVALID_VALUE);
        }
        let (mut kind, mut managed, mut device) = (0u32, 0u32, 0i32);
        let (mut there, mut here) = (0u64, 0u64);
        let to = [
            (&raw mut kind) as u64,
            (&raw mut managed) as u64,
            (&raw mut device) as u64,
            (&raw mut there) as u64,
            (&raw mut here) as u64,
        ];
        let result = on_device!(driver::cuPointerGetAttributes(
            WHICH.len() as u32,
            WHICH.as_ptr() as u64,
            to.as_ptr() as u64,
            at
        ));
        if result != 0 {
            return result;
        }
        if kind == NOBODYS {
            (device, there, here) = (NO_DEVICE, 0, at);
        } else if managed != 0 {
            kind = MANAGED;
        }
        give(attributes, kind);
        give(attributes + 4, device);
        give(attributes + 8, there);
        give(attributes + 16, here);
        if cfg!(feature = "cuda13") {
            // Its structure goes on, with nothing yet.
            give(attributes + 24, [0u64; 8]);
        }
        0
    }

    /// Where `count` bytes of a variable are, from `offset` on.
    unsafe fn within(key: u64, offset: usize, count: usize) -> Result<u64, i32> {
        begin()?;
        let (mut at, mut size) = (0u64, 0usize);
        match wire::variable((&raw mut at).cast(), (&raw mut size).cast(), key) {
            0 if offset.checked_add(count).is_some_and(|end| end <= size) => Ok(at + offset as u64),
            0 => Err(error::INVALID_VALUE),
            error => Err(error),
        }
    }

    pub unsafe fn cudaMemcpyToSymbol(
        key: u64,
        from: u64,
        count: usize,
        offset: usize,
        _kind: u32,
    ) -> i32 {
        noted(match within(key, offset, count) {
            Ok(_) if count == 0 => 0,
            Ok(at) => driver::cuMemcpy(at, from, count),
            Err(error) => error,
        })
    }

    pub unsafe fn cudaMemcpyFromSymbol(
        to: u64,
        key: u64,
        count: usize,
        offset: usize,
        _kind: u32,
    ) -> i32 {
        noted(match within(key, offset, count) {
            Ok(_) if count == 0 => 0,
            Ok(at) => driver::cuMemcpy(to, at, count),
            Err(error) => error,
        })
    }

    /// It has had no effect since CUDA 12.4.
    pub unsafe fn cudaDeviceSetSharedMemConfig(_config: u32) -> i32 {
        0
    }

    pub unsafe fn cudaGraphConditionalHandleCreate(
        to: u64,
        graph: u64,
        value: u32,
        flags: u32,
    ) -> i32 {
        on_device!(driver::cuGraphConditionalHandleCreate(
            to,
            graph,
            crate::context(),
            value,
            flags
        ))
    }

    pub unsafe fn cudaGraphAddNode_v2(
        node: u64,
        graph: u64,
        after: u64,
        edges: u64,
        count: usize,
        params: u64,
    ) -> i32 {
        noted(match crate::nodes::for_driver(params) {
            Ok(mut described) => {
                let at = described.as_mut_ptr() as u64;
                let result = driver::cuGraphAddNode_v2(node, graph, after, edges, count, at);
                if result == 0 {
                    crate::nodes::answer(params, &described);
                }
                result
            }
            Err(error) => error,
        })
    }

    pub unsafe fn cudaIpcOpenEventHandle(event: u64, handle: Bytes<64>) -> i32 {
        on_device!(driver::cuIpcOpenEventHandle(event, handle))
    }

    pub unsafe fn cudaIpcOpenMemHandle(at: u64, handle: Bytes<64>, flags: u32) -> i32 {
        on_device!(driver::cuIpcOpenMemHandle_v2(at, handle, flags))
    }

    /// A profiler that watches starts and stops here. None does.
    pub unsafe fn cudaProfilerStart() -> i32 {
        0
    }

    pub unsafe fn cudaProfilerStop() -> i32 {
        0
    }

    the_drivers! {
        cudaDeviceSynchronize() => cuCtxSynchronize();
        cudaDeviceGetDefaultMemPool(to: u64, device: i32) => cuDeviceGetDefaultMemPool(to, device);
        cudaDeviceGetMemPool(to: u64, device: i32) => cuDeviceGetMemPool(to, device);
        cudaDeviceSetMemPool(device: i32, pool: u64) => cuDeviceSetMemPool(device, pool);
        cudaDeviceGetStreamPriorityRange(least: u64, greatest: u64) =>
            cuCtxGetStreamPriorityRange(least, greatest);
        cudaMemGetInfo(free: u64, total: u64) => cuMemGetInfo_v2(free, total);

        cudaEventCreate(event: u64) => cuEventCreate(event, 0);
        cudaEventCreateWithFlags(event: u64, flags: u32) => cuEventCreate(event, flags);
        cudaEventDestroy(event: u64) => cuEventDestroy_v2(event);
        cudaEventElapsedTime(ms: u64, start: u64, end: u64) => cuEventElapsedTime_v2(ms, start, end);
        cudaEventQuery(event: u64) => cuEventQuery(event);
        cudaEventRecord(event: u64, stream: u64) => cuEventRecord(event, stream);
        cudaEventRecordWithFlags(event: u64, stream: u64, flags: u32) =>
            cuEventRecordWithFlags(event, stream, flags);
        cudaEventSynchronize(event: u64) => cuEventSynchronize(event);

        cudaMallocAsync(to: u64, size: usize, stream: u64) => cuMemAllocAsync(to, size, stream);
        cudaFreeAsync(at: u64, stream: u64) => cuMemFreeAsync(at, stream);
        cudaHostRegister(at: u64, size: usize, flags: u32) => cuMemHostRegister_v2(at, size, flags);
        cudaHostUnregister(at: u64) => cuMemHostUnregister(at);
        cudaHostGetDevicePointer(to: u64, at: u64, flags: u32) =>
            cuMemHostGetDevicePointer_v2(to, at, flags);
        cudaHostGetFlags(to: u64, at: u64) => cuMemHostGetFlags(to, at);

        cudaMemPoolCreate(pool: u64, about: u64) => cuMemPoolCreate(pool, about);
        cudaMemPoolDestroy(pool: u64) => cuMemPoolDestroy(pool);
        cudaMemPoolGetAttribute(pool: u64, which: u32, value: u64) =>
            cuMemPoolGetAttribute(pool, which, value);
        cudaMemPoolSetAttribute(pool: u64, which: u32, value: u64) =>
            cuMemPoolSetAttribute(pool, which, value);
        cudaMemPoolSetAccess(pool: u64, list: u64, count: usize) =>
            cuMemPoolSetAccess(pool, list, count);
        cudaMemPoolTrimTo(pool: u64, keep: usize) => cuMemPoolTrimTo(pool, keep);

        cudaGraphCreate(graph: u64, flags: u32) => cuGraphCreate(graph, flags);
        cudaGraphAddEmptyNode(node: u64, graph: u64, after: u64, count: usize) =>
            cuGraphAddEmptyNode(node, graph, after, count);
        cudaGraphDebugDotPrint(graph: u64, path: u64, flags: u32) =>
            cuGraphDebugDotPrint(graph, path, flags);
        cudaGraphDestroy(graph: u64) => cuGraphDestroy(graph);
        cudaGraphExecDestroy(graph: u64) => cuGraphExecDestroy(graph);
        cudaGraphGetNodes(graph: u64, nodes: u64, count: u64) =>
            cuGraphGetNodes(graph, nodes, count);
        cudaGraphInstantiate(to: u64, graph: u64, flags: u64) =>
            cuGraphInstantiateWithFlags(to, graph, flags);
        cudaGraphInstantiateWithFlags(to: u64, graph: u64, flags: u64) =>
            cuGraphInstantiateWithFlags(to, graph, flags);
        cudaGraphLaunch(graph: u64, stream: u64) => cuGraphLaunch(graph, stream);
        cudaGraphNodeGetDependencies(node: u64, nodes: u64, count: u64) =>
            cuGraphNodeGetDependencies(node, nodes, count);
        cudaGraphNodeGetType(node: u64, kind: u64) => cuGraphNodeGetType(node, kind);

        cudaGraphNodeGetDependencies_v2(node: u64, nodes: u64, edges: u64, count: u64) =>
            cuGraphNodeGetDependencies_v2(node, nodes, edges, count);
        cudaGraphRetainUserObject(graph: u64, object: u64, count: u32, flags: u32) =>
            cuGraphRetainUserObject(graph, object, count, flags);
        cudaGraphReleaseUserObject(graph: u64, object: u64, count: u32) =>
            cuGraphReleaseUserObject(graph, object, count);
        cudaUserObjectCreate(to: u64, data: u64, end: u64, count: u32, flags: u32) =>
            cuUserObjectCreate(to, data, end, count, flags);
        cudaUserObjectRetain(object: u64, count: u32) => cuUserObjectRetain(object, count);
        cudaUserObjectRelease(object: u64, count: u32) => cuUserObjectRelease(object, count);
        cudaDeviceGetGraphMemAttribute(device: i32, which: u32, value: u64) =>
            cuDeviceGetGraphMemAttribute(device, which, value);
        cudaDeviceSetGraphMemAttribute(device: i32, which: u32, value: u64) =>
            cuDeviceSetGraphMemAttribute(device, which, value);

        cudaKernelSetAttributeForDevice(kernel: u64, which: u32, value: i32, device: i32) =>
            cuKernelSetAttribute(which, value, kernel, device);
        cudaLibraryLoadData(
            library: u64, code: u64, options: u64, values: u64, count: u32,
            library_options: u64, library_values: u64, library_count: u32
        ) => cuLibraryLoadData(
            library, code, options, values, count, library_options, library_values, library_count
        );
        cudaLibraryLoadFromFile(
            library: u64, name: u64, options: u64, values: u64, count: u32,
            library_options: u64, library_values: u64, library_count: u32
        ) => cuLibraryLoadFromFile(
            library, name, options, values, count, library_options, library_values, library_count
        );
        cudaLibraryUnload(library: u64) => cuLibraryUnload(library);
        cudaLibraryGetKernel(kernel: u64, library: u64, name: u64) =>
            cuLibraryGetKernel(kernel, library, name);
        cudaLibraryGetKernelCount(count: u64, library: u64) =>
            cuLibraryGetKernelCount(count, library);
        cudaLibraryEnumerateKernels(kernels: u64, count: u32, library: u64) =>
            cuLibraryEnumerateKernels(kernels, count, library);
        cudaLibraryGetGlobal(at: u64, size: u64, library: u64, name: u64) =>
            cuLibraryGetGlobal(at, size, library, name);
        cudaLibraryGetManaged(at: u64, size: u64, library: u64, name: u64) =>
            cuLibraryGetManaged(at, size, library, name);
        cudaLibraryGetUnifiedFunction(at: u64, library: u64, name: u64) =>
            cuLibraryGetUnifiedFunction(at, library, name);

        cudaMemAdvise_v2(at: u64, size: usize, advice: u32, location: u64) =>
            cuMemAdvise_v2(at, size, advice, location);
        cudaMemPrefetchAsync_v2(at: u64, size: usize, location: u64, flags: u32, stream: u64) =>
            cuMemPrefetchAsync_v2(at, size, location, flags, stream);
        cudaMemset2D(at: u64, pitch: usize, value: i32, width: usize, height: usize) =>
            cuMemsetD2D8_v2(at, pitch, value as u8, width, height);
        cudaMemset2DAsync(
            at: u64, pitch: usize, value: i32, width: usize, height: usize, stream: u64
        ) => cuMemsetD2D8Async(at, pitch, value as u8, width, height, stream);

        cudaIpcCloseMemHandle(at: u64) => cuIpcCloseMemHandle(at);
        cudaIpcGetEventHandle(handle: u64, event: u64) => cuIpcGetEventHandle(handle, event);
        cudaIpcGetMemHandle(handle: u64, at: u64) => cuIpcGetMemHandle(handle, at);

        cudaLaunchHostFunc(stream: u64, function: u64, data: u64) =>
            cuLaunchHostFunc(stream, function, data);

        cudaStreamAddCallback(stream: u64, function: u64, data: u64, flags: u32) =>
            cuStreamAddCallback(stream, function, data, flags);
        cudaStreamBeginCapture(stream: u64, mode: u32) => cuStreamBeginCapture_v2(stream, mode);
        cudaStreamBeginCaptureToGraph(
            stream: u64, graph: u64, nodes: u64, edges: u64, count: usize, mode: u32
        ) => cuStreamBeginCaptureToGraph(stream, graph, nodes, edges, count, mode);
        cudaStreamCreate(stream: u64) => cuStreamCreate(stream, 0);
        cudaStreamCreateWithFlags(stream: u64, flags: u32) => cuStreamCreate(stream, flags);
        cudaStreamCreateWithPriority(stream: u64, flags: u32, priority: i32) =>
            cuStreamCreateWithPriority(stream, flags, priority);
        cudaStreamDestroy(stream: u64) => cuStreamDestroy_v2(stream);
        cudaStreamEndCapture(stream: u64, graph: u64) => cuStreamEndCapture(stream, graph);
        cudaStreamGetCaptureInfo_v2(
            stream: u64, status: u64, id: u64, graph: u64, nodes: u64, count: u64
        ) => cuStreamGetCaptureInfo_v2(stream, status, id, graph, nodes, count);
        cudaStreamGetCaptureInfo_v3(
            stream: u64, status: u64, id: u64, graph: u64, nodes: u64, edges: u64, count: u64
        ) => cuStreamGetCaptureInfo_v3(stream, status, id, graph, nodes, edges, count);
        cudaStreamGetFlags(stream: u64, flags: u64) => cuStreamGetFlags(stream, flags);
        cudaStreamGetPriority(stream: u64, priority: u64) => cuStreamGetPriority(stream, priority);
        cudaStreamIsCapturing(stream: u64, status: u64) => cuStreamIsCapturing(stream, status);
        cudaStreamQuery(stream: u64) => cuStreamQuery(stream);
        cudaStreamSynchronize(stream: u64) => cuStreamSynchronize(stream);
        cudaStreamUpdateCaptureDependencies(stream: u64, nodes: u64, count: usize, flags: u32) =>
            cuStreamUpdateCaptureDependencies(stream, nodes, count, flags);
        cudaStreamUpdateCaptureDependencies_v2(
            stream: u64, nodes: u64, edges: u64, count: usize, flags: u32
        ) => cuStreamUpdateCaptureDependencies_v2(stream, nodes, edges, count, flags);
        cudaStreamWaitEvent(stream: u64, event: u64, flags: u32) =>
            cuStreamWaitEvent(stream, event, flags);
        cudaThreadExchangeStreamCaptureMode(mode: u64) => cuThreadExchangeStreamCaptureMode(mode);
    }
}
