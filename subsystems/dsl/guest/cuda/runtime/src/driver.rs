//! The driver API of `libcuda.so.1`, as far as the runtime does something by it.

#![allow(non_snake_case)]

use crate::Bytes;

extern "C" {
    pub fn cuCtxGetCurrent(context: *mut u64) -> i32;
    pub fn cuCtxSynchronize() -> i32;
    pub fn cuCtxGetStreamPriorityRange(least: u64, greatest: u64) -> i32;
    pub fn cuDriverGetVersion(version: u64) -> i32;
    pub fn cuDeviceGetDefaultMemPool(pool: u64, device: i32) -> i32;
    pub fn cuDeviceGetMemPool(pool: u64, device: i32) -> i32;
    pub fn cuDeviceSetMemPool(device: i32, pool: u64) -> i32;
    pub fn cuDevicePrimaryCtxRetain(context: *mut u64, device: i32) -> i32;
    pub fn cuDevicePrimaryCtxRelease_v2(device: i32) -> i32;
    pub fn cuDevicePrimaryCtxReset_v2(device: i32) -> i32;

    pub fn cuEventCreate(event: u64, flags: u32) -> i32;
    pub fn cuEventDestroy_v2(event: u64) -> i32;
    pub fn cuEventElapsedTime_v2(ms: u64, start: u64, end: u64) -> i32;
    pub fn cuEventQuery(event: u64) -> i32;
    pub fn cuEventRecord(event: u64, stream: u64) -> i32;
    pub fn cuEventRecordWithFlags(event: u64, stream: u64, flags: u32) -> i32;
    pub fn cuEventSynchronize(event: u64) -> i32;

    pub fn cuMemAlloc_v2(at: u64, size: usize) -> i32;
    pub fn cuMemAllocManaged(at: u64, size: usize, flags: u32) -> i32;
    pub fn cuMemAllocAsync(at: u64, size: usize, stream: u64) -> i32;
    pub fn cuMemFree_v2(at: u64) -> i32;
    pub fn cuMemFreeAsync(at: u64, stream: u64) -> i32;
    pub fn cuMemFreeHost(at: u64) -> i32;
    pub fn cuMemHostAlloc(at: u64, size: usize, flags: u32) -> i32;
    pub fn cuMemHostRegister_v2(at: u64, size: usize, flags: u32) -> i32;
    pub fn cuMemHostUnregister(at: u64) -> i32;
    pub fn cuMemHostGetDevicePointer_v2(to: u64, at: u64, flags: u32) -> i32;
    pub fn cuMemHostGetFlags(to: u64, at: u64) -> i32;
    pub fn cuMemGetInfo_v2(free: u64, total: u64) -> i32;
    pub fn cuPointerGetAttributes(count: u32, which: u64, to: u64, at: u64) -> i32;

    pub fn cuMemPoolCreate(pool: u64, about: u64) -> i32;
    pub fn cuMemPoolDestroy(pool: u64) -> i32;
    pub fn cuMemPoolGetAttribute(pool: u64, which: u32, value: u64) -> i32;
    pub fn cuMemPoolSetAttribute(pool: u64, which: u32, value: u64) -> i32;
    pub fn cuMemPoolSetAccess(pool: u64, list: u64, count: usize) -> i32;
    pub fn cuMemPoolTrimTo(pool: u64, keep: usize) -> i32;

    pub fn cuMemcpy(to: u64, from: u64, size: usize) -> i32;
    pub fn cuMemcpyAsync(to: u64, from: u64, size: usize, stream: u64) -> i32;
    pub fn cuMemcpyPeer(to: u64, to_context: u64, from: u64, from_context: u64, size: usize)
        -> i32;
    pub fn cuMemcpyPeerAsync(
        to: u64,
        to_context: u64,
        from: u64,
        from_context: u64,
        size: usize,
        stream: u64,
    ) -> i32;
    pub fn cuMemcpy2DUnaligned_v2(about: *const [u64; 16]) -> i32;
    pub fn cuMemcpy2DAsync_v2(about: *const [u64; 16], stream: u64) -> i32;
    pub fn cuMemsetD8_v2(at: u64, value: u8, size: usize) -> i32;
    pub fn cuMemsetD8Async(at: u64, value: u8, size: usize, stream: u64) -> i32;
    pub fn cuMemsetD2D8_v2(at: u64, pitch: usize, value: u8, width: usize, height: usize) -> i32;
    pub fn cuMemsetD2D8Async(
        at: u64,
        pitch: usize,
        value: u8,
        width: usize,
        height: usize,
        stream: u64,
    ) -> i32;
    pub fn cuMemAdvise_v2(at: u64, size: usize, advice: u32, location: u64) -> i32;
    pub fn cuMemPrefetchAsync_v2(
        at: u64,
        size: usize,
        location: u64,
        flags: u32,
        stream: u64,
    ) -> i32;

    pub fn cuGetProcAddress_v2(name: u64, to: u64, version: i32, flags: u64, status: u64) -> i32;
    pub fn cuGetExportTable(to: u64, name: u64) -> i32;

    pub fn cuGraphCreate(graph: u64, flags: u32) -> i32;
    pub fn cuGraphAddEmptyNode(node: u64, graph: u64, after: u64, count: usize) -> i32;
    pub fn cuGraphDebugDotPrint(graph: u64, path: u64, flags: u32) -> i32;
    pub fn cuGraphDestroy(graph: u64) -> i32;
    pub fn cuGraphExecDestroy(graph: u64) -> i32;
    pub fn cuGraphGetNodes(graph: u64, nodes: u64, count: u64) -> i32;
    pub fn cuGraphInstantiateWithFlags(to: u64, graph: u64, flags: u64) -> i32;
    pub fn cuGraphLaunch(graph: u64, stream: u64) -> i32;
    pub fn cuGraphNodeGetDependencies(node: u64, nodes: u64, count: u64) -> i32;
    pub fn cuGraphNodeGetType(node: u64, kind: u64) -> i32;

    pub fn cuGraphAddNode_v2(
        node: u64,
        graph: u64,
        after: u64,
        edges: u64,
        count: usize,
        params: u64,
    ) -> i32;
    pub fn cuGraphNodeGetDependencies_v2(node: u64, nodes: u64, edges: u64, count: u64) -> i32;
    pub fn cuGraphConditionalHandleCreate(
        to: u64,
        graph: u64,
        context: u64,
        value: u32,
        flags: u32,
    ) -> i32;
    pub fn cuGraphRetainUserObject(graph: u64, object: u64, count: u32, flags: u32) -> i32;
    pub fn cuGraphReleaseUserObject(graph: u64, object: u64, count: u32) -> i32;
    pub fn cuUserObjectCreate(to: u64, data: u64, end: u64, count: u32, flags: u32) -> i32;
    pub fn cuUserObjectRetain(object: u64, count: u32) -> i32;
    pub fn cuUserObjectRelease(object: u64, count: u32) -> i32;
    pub fn cuDeviceGetGraphMemAttribute(device: i32, which: u32, value: u64) -> i32;
    pub fn cuDeviceSetGraphMemAttribute(device: i32, which: u32, value: u64) -> i32;

    pub fn cuLibraryLoadData(
        library: u64,
        code: u64,
        options: u64,
        values: u64,
        count: u32,
        library_options: u64,
        library_values: u64,
        library_count: u32,
    ) -> i32;
    pub fn cuLibraryLoadFromFile(
        library: u64,
        name: u64,
        options: u64,
        values: u64,
        count: u32,
        library_options: u64,
        library_values: u64,
        library_count: u32,
    ) -> i32;
    pub fn cuLibraryUnload(library: u64) -> i32;
    pub fn cuLibraryGetKernel(kernel: u64, library: u64, name: u64) -> i32;
    pub fn cuLibraryGetKernelCount(count: u64, library: u64) -> i32;
    pub fn cuLibraryEnumerateKernels(kernels: u64, count: u32, library: u64) -> i32;
    pub fn cuLibraryGetGlobal(at: u64, size: u64, library: u64, name: u64) -> i32;
    pub fn cuLibraryGetManaged(at: u64, size: u64, library: u64, name: u64) -> i32;
    pub fn cuLibraryGetUnifiedFunction(at: u64, library: u64, name: u64) -> i32;
    pub fn cuKernelSetAttribute(which: u32, value: i32, kernel: u64, device: i32) -> i32;

    pub fn cuIpcCloseMemHandle(at: u64) -> i32;
    pub fn cuIpcGetEventHandle(handle: u64, event: u64) -> i32;
    pub fn cuIpcGetMemHandle(handle: u64, at: u64) -> i32;
    pub fn cuIpcOpenEventHandle(event: u64, handle: Bytes<64>) -> i32;
    pub fn cuIpcOpenMemHandle_v2(at: u64, handle: Bytes<64>, flags: u32) -> i32;

    pub fn cuLaunchHostFunc(stream: u64, function: u64, data: u64) -> i32;
    pub fn cuLaunchKernel(
        f: u64,
        grid_x: u32,
        grid_y: u32,
        grid_z: u32,
        block_x: u32,
        block_y: u32,
        block_z: u32,
        shared: u32,
        stream: u64,
        parameters: u64,
        extra: u64,
    ) -> i32;
    pub fn cuLaunchKernelEx(config: u64, f: u64, parameters: u64, extra: u64) -> i32;

    pub fn cuLaunchCooperativeKernel(
        f: u64,
        grid_x: u32,
        grid_y: u32,
        grid_z: u32,
        block_x: u32,
        block_y: u32,
        block_z: u32,
        shared: u32,
        stream: u64,
        parameters: u64,
    ) -> i32;

    pub fn cuStreamAddCallback(stream: u64, function: u64, data: u64, flags: u32) -> i32;
    pub fn cuStreamBeginCapture_v2(stream: u64, mode: u32) -> i32;
    pub fn cuStreamBeginCaptureToGraph(
        stream: u64,
        graph: u64,
        nodes: u64,
        edges: u64,
        count: usize,
        mode: u32,
    ) -> i32;
    pub fn cuStreamCreate(stream: u64, flags: u32) -> i32;
    pub fn cuStreamCreateWithPriority(stream: u64, flags: u32, priority: i32) -> i32;
    pub fn cuStreamDestroy_v2(stream: u64) -> i32;
    pub fn cuStreamEndCapture(stream: u64, graph: u64) -> i32;
    pub fn cuStreamGetCaptureInfo_v2(
        stream: u64,
        status: u64,
        id: u64,
        graph: u64,
        nodes: u64,
        count: u64,
    ) -> i32;
    pub fn cuStreamGetCaptureInfo_v3(
        stream: u64,
        status: u64,
        id: u64,
        graph: u64,
        nodes: u64,
        edges: u64,
        count: u64,
    ) -> i32;
    pub fn cuStreamGetFlags(stream: u64, flags: u64) -> i32;
    pub fn cuStreamGetPriority(stream: u64, priority: u64) -> i32;
    pub fn cuStreamIsCapturing(stream: u64, status: u64) -> i32;
    pub fn cuStreamQuery(stream: u64) -> i32;
    pub fn cuStreamSynchronize(stream: u64) -> i32;
    pub fn cuStreamUpdateCaptureDependencies(
        stream: u64,
        nodes: u64,
        count: usize,
        flags: u32,
    ) -> i32;
    pub fn cuStreamUpdateCaptureDependencies_v2(
        stream: u64,
        nodes: u64,
        edges: u64,
        count: usize,
        flags: u32,
    ) -> i32;
    pub fn cuStreamWaitEvent(stream: u64, event: u64, flags: u32) -> i32;
    pub fn cuThreadExchangeStreamCaptureMode(mode: u64) -> i32;
}
