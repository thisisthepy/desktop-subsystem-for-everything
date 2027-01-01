//! NVIDIA's cuBLAS and cuBLASLt of the host, for one program of the guest. It is a part of [`super`],
//! as the runtime is: its calls come over the same rings, in their order with the driver's.
//!
//! The library is used as published. It works in the context that is current on the thread, which is
//! the program's own: a thread here is one thread there.

use super::*;

/// What the definition of the calls makes.
#[allow(
    non_snake_case,
    non_camel_case_types,
    unused_variables,
    unused_mut,
    dead_code,
    clippy::all
)]
pub(super) mod calls {
    use super::*;
    include!(concat!(env!("OUT_DIR"), "/blas.rs"));
}

pub use calls::Api;

impl State {
    /// The library's functions: none before the program asked for it.
    pub(super) fn blas(&self) -> &Api {
        self.process.blas.api()
    }
}

/// The calls that are the host's side's own.
#[allow(
    non_snake_case,
    clippy::missing_safety_doc,
    clippy::too_many_arguments,
    unsafe_op_in_unsafe_fn
)]
pub(super) mod own {
    use super::*;

    /// Ends with the library's own error when it has none of the name.
    macro_rules! get {
        ($state:ident.$name:ident) => {
            match $state.blas().$name {
                Some(function) => function,
                None => {
                    $state.unsupported(stringify!($name));
                    return calls::UNSUPPORTED;
                }
            }
        };
    }

    /// Where a number is: here when it came along, and the device's otherwise.
    fn number(there: u64, own: &mut Pointed) -> u64 {
        match own.bytes() {
            Some(bytes) if !bytes.is_empty() => own.as_ptr::<u8>() as u64,
            _ => there,
        }
    }

    pub unsafe fn gemm_ex(
        state: &mut State,
        handle: u64,
        shape: &mut Pointed,
        alpha: u64,
        own_alpha: &mut Pointed,
        beta: u64,
        own_beta: &mut Pointed,
        _scalar: usize,
        a: u64,
        a_kind: u32,
        lda: i32,
        a_next: i64,
        b: u64,
        b_kind: u32,
        ldb: i32,
        b_next: i64,
        c: u64,
        c_kind: u32,
        ldc: i32,
        c_next: i64,
        batches: i32,
        compute: u32,
        algorithm: u32,
    ) -> i32 {
        let shape = shape.bytes().unwrap_or_default();
        let [a_turned, b_turned, m, n, k] = [0, 4, 8, 12, 16].map(|at| half_at(shape, at));
        let (m, n, k) = (m as i32, n as i32, k as i32);
        let (alpha, beta) = (number(alpha, own_alpha), number(beta, own_beta));
        if batches < 0 {
            return get!(state.cublasGemmEx)(
                handle, a_turned, b_turned, m, n, k, alpha, a, a_kind, lda, b, b_kind, ldb, beta,
                c, c_kind, ldc, compute, algorithm,
            );
        }
        get!(state.cublasGemmStridedBatchedEx)(
            handle, a_turned, b_turned, m, n, k, alpha, a, a_kind, lda, a_next, b, b_kind, ldb,
            b_next, beta, c, c_kind, ldc, c_next, batches, compute, algorithm,
        )
    }

    pub unsafe fn lt_version(state: &mut State, version: &mut Pointed) -> i32 {
        let made = get!(state.cublasLtGetVersion)() as u64;
        if let Some(version) = version.bytes_mut() {
            put_word(version, 0, made);
        }
        0
    }

    pub unsafe fn dot_ex(
        state: &mut State,
        handle: u64,
        n: i32,
        x: u64,
        x_kind: u32,
        incx: i32,
        y: u64,
        y_kind: u32,
        incy: i32,
        result: u64,
        own_result: &mut Pointed,
        _scalar: usize,
        result_kind: u32,
        kind: u32,
    ) -> i32 {
        let result = number(result, own_result);
        get!(state.cublasDotEx)(
            handle,
            n,
            x,
            x_kind,
            incx,
            y,
            y_kind,
            incy,
            result,
            result_kind,
            kind,
        )
    }

    pub unsafe fn matmul(
        state: &mut State,
        handle: u64,
        desc: u64,
        alpha: u64,
        own_alpha: &mut Pointed,
        _alpha_size: usize,
        a: u64,
        a_layout: u64,
        b: u64,
        b_layout: u64,
        beta: u64,
        own_beta: &mut Pointed,
        _beta_size: usize,
        c: u64,
        c_layout: u64,
        d: u64,
        d_layout: u64,
        algorithm: &mut Pointed,
        workspace: u64,
        workspace_size: usize,
        stream: u64,
    ) -> i32 {
        let (alpha, beta) = (number(alpha, own_alpha), number(beta, own_beta));
        get!(state.cublasLtMatmul)(
            handle,
            desc,
            alpha,
            a,
            a_layout,
            b,
            b_layout,
            beta,
            c,
            c_layout,
            d,
            d_layout,
            algorithm.as_ptr(),
            workspace,
            workspace_size,
            stream,
        )
    }
}

/// None of the library's structures is looked into here.
pub(super) mod checks {}
