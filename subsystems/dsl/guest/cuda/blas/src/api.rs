//! The functions that are more than a call of the host's.

use crate::{error, give, on_device, said, said_mut, wire, Ordering, ANY, LINES};
use dsl_cuda_calls::sizes;

/// `cublasPointerMode_t` and `cublasLtPointerMode_t`.
const HOST: u32 = 0;
const ALPHA_THERE_BETA_NONE: u32 = 3;
const ALPHA_THERE_BETA_HERE: u32 = 4;

/// A number of the program's, or none of it when the device has it: where it is there, where here,
/// and how long.
fn number(at: u64, there: bool, size: usize) -> (u64, *const u8, usize) {
    if there || at == 0 {
        (at, std::ptr::null(), 0)
    } else {
        (0, at as *const u8, size)
    }
}

/// A product whose kinds of numbers are arguments.
struct Product {
    handle: u64,
    /// How A and B are turned, rows, columns, and what is between them.
    shape: [u32; 5],
    alpha: u64,
    beta: u64,
    /// Where each of A, B and C is, its kind, its rows in memory, and how far the next one is.
    a: (u64, u32, i32, i64),
    b: (u64, u32, i32, i64),
    c: (u64, u32, i32, i64),
    batches: i32,
    compute: u32,
    algorithm: u32,
}

impl Product {
    unsafe fn run(self) -> i32 {
        let there = on_device(self.handle);
        let size = match sizes::of_scale(self.compute, self.c.1) {
            Some(size) => size,
            None if there => 0,
            None => return LINES.unsupported("a product of this kind of numbers in cuBLAS"),
        };
        if self.alpha == 0 || self.beta == 0 {
            return error::INVALID_VALUE;
        }
        let (alpha, own_alpha, scalar) = number(self.alpha, there, size);
        let (beta, own_beta, _) = number(self.beta, there, size);
        let ((a, a_kind, lda, a_next), (b, b_kind, ldb, b_next)) = (self.a, self.b);
        let (c, c_kind, ldc, c_next) = self.c;
        // SAFETY: numbers that the program has, as long as their kind is.
        unsafe {
            wire::gemm_ex(
                self.handle,
                self.shape.as_ptr().cast(),
                alpha,
                own_alpha,
                beta,
                own_beta,
                scalar,
                a,
                a_kind,
                lda,
                a_next,
                b,
                b_kind,
                ldb,
                b_next,
                c,
                c_kind,
                ldc,
                c_next,
                self.batches,
                self.compute,
                self.algorithm,
            )
        }
    }
}

extern "C" {
    fn cuMemcpyAsync(to: u64, from: u64, size: usize, stream: u64) -> i32;
    fn cuMemcpy2DAsync_v2(about: *const [u64; 16], stream: u64) -> i32;
}

/// Copies `rows` pieces of `width` bytes, each `pitch` bytes after the one before: the driver's own
/// copy, which finds out whose memory each side is.
unsafe fn copy(
    (to, to_pitch): (u64, usize),
    (from, from_pitch): (u64, usize),
    width: usize,
    rows: usize,
    stream: u64,
) -> i32 {
    /// `CU_MEMORYTYPE_UNIFIED`.
    const ANY: u64 = 4;
    if width == 0 || rows == 0 {
        return 0;
    }
    let result = if rows == 1 || (to_pitch == width && from_pitch == width) {
        // SAFETY: the caller's memory.
        unsafe { cuMemcpyAsync(to, from, width * rows, stream) }
    } else {
        let mut about = [0; 16];
        for (first, at, pitch) in [(0, from, from_pitch), (7, to, to_pitch)] {
            about[first + 2] = ANY;
            about[first + 4] = at;
            about[first + 6] = pitch as u64;
        }
        (about[14], about[15]) = (width as u64, rows as u64);
        // SAFETY: as above.
        unsafe { cuMemcpy2DAsync_v2(&about, stream) }
    };
    match result {
        0 => 0,
        1 => error::INVALID_VALUE,
        _ => error::INTERNAL,
    }
}

/// Sizes that a program gives as numbers with a sign.
fn sizes_of<const N: usize>(numbers: [i32; N]) -> Option<[usize; N]> {
    let mut sizes = [0; N];
    for (size, number) in sizes.iter_mut().zip(numbers) {
        *size = usize::try_from(number).ok()?;
    }
    Some(sizes)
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

    pub unsafe fn cublasSetPointerMode_v2(handle: u64, mode: u32) -> i32 {
        let result = wire::cublasSetPointerMode_v2(handle, mode);
        if result == 0 {
            if mode == HOST {
                said_mut().there.remove(&handle);
            } else {
                said_mut().there.insert(handle, ());
                ANY.store(true, Ordering::Release);
            }
        }
        result
    }

    pub unsafe fn cublasDestroy_v2(handle: u64) -> i32 {
        let result = wire::cublasDestroy_v2(handle);
        let mut said = said_mut();
        said.there.remove(&handle);
        said.streams.remove(&handle);
        result
    }

    pub unsafe fn cublasGetProperty(which: u32, value: u64) -> i32 {
        match dsl_cuda_joined::version(dsl_cuda_calls::OF_BLAS).get(which as usize) {
            Some(&number) if value != 0 => {
                give(value, number as i32);
                0
            }
            _ => error::INVALID_VALUE,
        }
    }

    pub unsafe fn cublasGetStatusName(status: u32) -> *const u8 {
        let name = match status {
            0 => c"CUBLAS_STATUS_SUCCESS",
            1 => c"CUBLAS_STATUS_NOT_INITIALIZED",
            3 => c"CUBLAS_STATUS_ALLOC_FAILED",
            7 => c"CUBLAS_STATUS_INVALID_VALUE",
            8 => c"CUBLAS_STATUS_ARCH_MISMATCH",
            11 => c"CUBLAS_STATUS_MAPPING_ERROR",
            13 => c"CUBLAS_STATUS_EXECUTION_FAILED",
            14 => c"CUBLAS_STATUS_INTERNAL_ERROR",
            15 => c"CUBLAS_STATUS_NOT_SUPPORTED",
            16 => c"CUBLAS_STATUS_LICENSE_ERROR",
            _ => c"unknown status",
        };
        name.as_ptr().cast()
    }

    pub unsafe fn cublasGetStatusString(status: u32) -> *const u8 {
        let text = match status {
            0 => c"success",
            1 => c"not initialized",
            3 => c"out of memory",
            7 => c"invalid value",
            8 => c"unsupported architecture",
            11 => c"mapping error",
            13 => c"execution failed",
            14 => c"internal error",
            15 => c"not supported",
            16 => c"license error",
            _ => c"unknown status",
        };
        text.as_ptr().cast()
    }

    pub unsafe fn cublasLtGetVersion() -> usize {
        let mut version = 0usize;
        wire::lt_version((&raw mut version).cast());
        version
    }

    pub unsafe fn cublasSetStream_v2(handle: u64, stream: u64) -> i32 {
        if said().streams.get(&handle) == Some(&stream) {
            return 0;
        }
        let result = wire::cublasSetStream_v2(handle, stream);
        if result == 0 {
            said_mut().streams.insert(handle, stream);
        }
        result
    }

    pub unsafe fn cublasGemmEx(
        handle: u64,
        transa: u32,
        transb: u32,
        m: i32,
        n: i32,
        k: i32,
        alpha: u64,
        A: u64,
        Atype: u32,
        lda: i32,
        B: u64,
        Btype: u32,
        ldb: i32,
        beta: u64,
        C: u64,
        Ctype: u32,
        ldc: i32,
        computeType: u32,
        algo: u32,
    ) -> i32 {
        /// One product and no more of them: the host calls the function without batches.
        const ONE: i32 = -1;
        let product = Product {
            handle,
            shape: [transa, transb, m as u32, n as u32, k as u32],
            alpha,
            beta,
            a: (A, Atype, lda, 0),
            b: (B, Btype, ldb, 0),
            c: (C, Ctype, ldc, 0),
            batches: ONE,
            compute: computeType,
            algorithm: algo,
        };
        product.run()
    }

    pub unsafe fn cublasGemmStridedBatchedEx(
        handle: u64,
        transa: u32,
        transb: u32,
        m: i32,
        n: i32,
        k: i32,
        alpha: u64,
        A: u64,
        Atype: u32,
        lda: i32,
        strideA: i64,
        B: u64,
        Btype: u32,
        ldb: i32,
        strideB: i64,
        beta: u64,
        C: u64,
        Ctype: u32,
        ldc: i32,
        strideC: i64,
        batchCount: i32,
        computeType: u32,
        algo: u32,
    ) -> i32 {
        if batchCount < 0 {
            return error::INVALID_VALUE;
        }
        let product = Product {
            handle,
            shape: [transa, transb, m as u32, n as u32, k as u32],
            alpha,
            beta,
            a: (A, Atype, lda, strideA),
            b: (B, Btype, ldb, strideB),
            c: (C, Ctype, ldc, strideC),
            batches: batchCount,
            compute: computeType,
            algorithm: algo,
        };
        product.run()
    }

    pub unsafe fn cublasDotEx(
        handle: u64,
        n: i32,
        x: u64,
        xType: u32,
        incx: i32,
        y: u64,
        yType: u32,
        incy: i32,
        result: u64,
        resultType: u32,
        executionType: u32,
    ) -> i32 {
        let there = on_device(handle);
        let size = match sizes::of_data(resultType) {
            Some(size) => size,
            None if there => 0,
            None => return LINES.unsupported("a dot product of this kind of numbers in cuBLAS"),
        };
        if result == 0 {
            return error::INVALID_VALUE;
        }
        let (at, own, size) = number(result, there, size);
        wire::dot_ex(
            handle,
            n,
            x,
            xType,
            incx,
            y,
            yType,
            incy,
            at,
            own.cast_mut(),
            size,
            resultType,
            executionType,
        )
    }

    /// Columns of `rows` elements, from one memory to the other.
    unsafe fn matrix(numbers: [i32; 5], from: u64, to: u64, stream: u64) -> i32 {
        let Some([rows, columns, size, lda, ldb]) = sizes_of(numbers) else {
            return error::INVALID_VALUE;
        };
        if size == 0 || lda < rows.max(1) || ldb < rows.max(1) {
            return error::INVALID_VALUE;
        }
        copy(
            (to, ldb * size),
            (from, lda * size),
            rows * size,
            columns,
            stream,
        )
    }

    pub unsafe fn cublasSetMatrixAsync(
        rows: i32,
        cols: i32,
        elemSize: i32,
        A: u64,
        lda: i32,
        B: u64,
        ldb: i32,
        stream: u64,
    ) -> i32 {
        matrix([rows, cols, elemSize, lda, ldb], A, B, stream)
    }

    pub unsafe fn cublasGetMatrixAsync(
        rows: i32,
        cols: i32,
        elemSize: i32,
        A: u64,
        lda: i32,
        B: u64,
        ldb: i32,
        stream: u64,
    ) -> i32 {
        matrix([rows, cols, elemSize, lda, ldb], A, B, stream)
    }

    /// `n` elements, each `incx` or `incy` after the one before.
    unsafe fn vector(numbers: [i32; 4], from: u64, to: u64, stream: u64) -> i32 {
        let Some([n, size, incx, incy]) = sizes_of(numbers) else {
            return error::INVALID_VALUE;
        };
        if size == 0 || incx == 0 || incy == 0 {
            return error::INVALID_VALUE;
        }
        copy((to, incy * size), (from, incx * size), size, n, stream)
    }

    pub unsafe fn cublasSetVectorAsync(
        n: i32,
        elemSize: i32,
        hostPtr: u64,
        incx: i32,
        devicePtr: u64,
        incy: i32,
        stream: u64,
    ) -> i32 {
        vector([n, elemSize, incx, incy], hostPtr, devicePtr, stream)
    }

    pub unsafe fn cublasGetVectorAsync(
        n: i32,
        elemSize: i32,
        devicePtr: u64,
        incx: i32,
        hostPtr: u64,
        incy: i32,
        stream: u64,
    ) -> i32 {
        vector([n, elemSize, incx, incy], devicePtr, hostPtr, stream)
    }

    pub unsafe fn cublasLtMatmulDescCreate(to: *mut u8, computeType: u32, scaleType: u32) -> i32 {
        if to.is_null() {
            return error::INVALID_VALUE;
        }
        let mut desc = 0u64;
        let at = (&raw mut desc).cast();
        let result = wire::cublasLtMatmulDescCreate(at, computeType, scaleType);
        if result == 0 {
            said_mut().products.insert(desc, (scaleType, HOST));
            give(to as u64, desc);
        }
        result
    }

    pub unsafe fn cublasLtMatmulDescDestroy(desc: u64) -> i32 {
        said_mut().products.remove(&desc);
        wire::cublasLtMatmulDescDestroy(desc)
    }

    pub unsafe fn cublasLtMatmulDescSetAttribute(
        desc: u64,
        attr: u32,
        buf: *const u8,
        sizeInBytes: usize,
    ) -> i32 {
        /// `CUBLASLT_MATMUL_DESC_SCALE_TYPE` and `CUBLASLT_MATMUL_DESC_POINTER_MODE`.
        const KIND: u32 = 1;
        const MODE: u32 = 2;
        let result = wire::cublasLtMatmulDescSetAttribute(desc, attr, buf, sizeInBytes);
        if result == 0 && [KIND, MODE].contains(&attr) && !buf.is_null() && sizeInBytes >= 4 {
            let value = buf.cast::<u32>().read_unaligned();
            if let Some(about) = said_mut().products.get_mut(&desc) {
                match attr {
                    KIND => about.0 = value,
                    _ => about.1 = value,
                }
            }
        }
        result
    }

    pub unsafe fn cublasLtMatmul(
        handle: u64,
        desc: u64,
        alpha: u64,
        A: u64,
        Adesc: u64,
        B: u64,
        Bdesc: u64,
        beta: u64,
        C: u64,
        Cdesc: u64,
        D: u64,
        Ddesc: u64,
        algo: *const u8,
        workspace: u64,
        workspaceSizeInBytes: usize,
        stream: u64,
    ) -> i32 {
        let Some((kind, mode)) = said().products.get(&desc).copied() else {
            return error::INVALID_VALUE;
        };
        let (alpha_there, beta_there) = match mode {
            HOST => (false, false),
            ALPHA_THERE_BETA_HERE => (true, false),
            // Nobody reads beta here.
            ALPHA_THERE_BETA_NONE => (true, true),
            _ => (true, true),
        };
        let size = match sizes::of_data(kind) {
            Some(size) => size,
            None if alpha_there && beta_there => 0,
            None => return LINES.unsupported("a product of this kind of numbers in cuBLASLt"),
        };
        let (alpha, own_alpha, alpha_size) = number(alpha, alpha_there, size);
        let (beta, own_beta, beta_size) = number(beta, beta_there, size);
        wire::matmul(
            handle,
            desc,
            alpha,
            own_alpha,
            alpha_size,
            A,
            Adesc,
            B,
            Bdesc,
            beta,
            own_beta,
            beta_size,
            C,
            Cdesc,
            D,
            Ddesc,
            algo,
            workspace,
            workspaceSizeInBytes,
            stream,
        )
    }
}
