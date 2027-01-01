//! Products of matrices from the cuBLAS a program loads to one that is this test's own, and back.

mod fake;

use cublas::calls::*;
use cuda::calls::{cuCtxSetCurrent, cuCtxSynchronize, cuDevicePrimaryCtxRetain, cuInit};
use cuda::calls::{
    cuMemAlloc_v2, cuMemFree_v2, cuMemcpyDtoH_v2, cuMemcpyHtoDAsync_v2, cuStreamCreate,
};
use cudart::calls::cudaMalloc;
use fake::{blas, driver, fake, locked, Here};
use std::sync::{Arc, Mutex, MutexGuard};

/// One test at a time: they have one device and one library.
fn begin() -> MutexGuard<'static, ()> {
    static ONE: Mutex<()> = Mutex::new(());
    let turn = locked(&ONE);
    cuda::reach(Arc::new(Here {
        serves: fake::with_cuda,
    }));
    driver::open(true);
    let mut context = 0u64;
    // SAFETY: a word to write.
    unsafe {
        assert_eq!(cuInit(0), 0);
        assert_eq!(cuDevicePrimaryCtxRetain((&raw mut context).cast(), 0), 0);
        assert_eq!(cuCtxSetCurrent(context), 0);
    }
    turn
}

fn word(give: impl FnOnce(*mut u8) -> i32) -> u64 {
    let mut word = 0u64;
    assert_eq!(give((&raw mut word).cast()), 0);
    word
}

/// Memory of the device with these numbers, which come there after what was asked for before.
unsafe fn there(numbers: &[f32]) -> u64 {
    let size = size_of_val(numbers);
    let at = word(|to| cuMemAlloc_v2(to, size));
    assert_eq!(
        cuMemcpyHtoDAsync_v2(at, numbers.as_ptr() as u64, size, 0),
        0
    );
    at
}

unsafe fn here(at: u64, count: usize) -> Vec<f32> {
    let mut numbers = vec![0f32; count];
    assert_eq!(
        cuMemcpyDtoH_v2(numbers.as_mut_ptr() as u64, at, count * 4),
        0
    );
    numbers
}

const A: [f32; 6] = [1., 2., 3., 4., 5., 6.];
const B: [f32; 6] = [1., 0., 2., 0., 1., 1.];
/// A of 2 rows and 3 columns with B of 3 rows and 2 columns, each column behind the other.
const PRODUCT: [f32; 4] = [11., 14., 8., 10.];

fn at(number: &f32) -> *const u8 {
    std::ptr::from_ref(number).cast()
}

#[test]
fn lfr8_a_product_is_after_what_the_program_did_before_and_has_its_numbers() {
    let _turn = begin();
    // SAFETY: memory and handles of this test.
    unsafe {
        let handle = word(|to| cublasCreate_v2(to));
        // Copies to the device that nobody waited for.
        let (a, b, c) = (there(&A), there(&B), there(&[1.; 4]));
        let gemm = |alpha: *const u8, beta: *const u8| {
            cublasSgemm_v2(handle, 0, 0, 2, 2, 3, alpha, a, 2, b, 3, beta, c, 2)
        };
        // The numbers may be gone once the call is over.
        {
            let (alpha, beta) = (Box::new(2f32), Box::new(100f32));
            assert_eq!(gemm(at(&alpha), at(&beta)), 0);
        }
        assert_eq!(here(c, 4), PRODUCT.map(|one| one * 2. + 100.));
        // And as the device has them, when it comes to the product.
        let (alpha, beta) = (there(&[9.]), there(&[0.]));
        assert_eq!(cublasSetPointerMode_v2(handle, 1), 0);
        let one = 1f32;
        assert_eq!(cuMemcpyHtoDAsync_v2(alpha, at(&one) as u64, 4, 0), 0);
        assert_eq!(gemm(alpha as *const u8, beta as *const u8), 0);
        assert_eq!(here(c, 4), PRODUCT);
        // Which kind of numbers they are is said beside them here.
        let ex = |alpha: u64, beta: u64| {
            cublasGemmEx(
                handle, 0, 0, 2, 2, 3, alpha, a, 0, 2, b, 0, 3, beta, c, 0, 2, 68, 0,
            )
        };
        assert_eq!(ex(alpha, alpha), 0);
        assert_eq!(cublasSetPointerMode_v2(handle, 0), 0);
        assert_eq!(ex(at(&one) as u64, at(&one) as u64), 0);
        assert_eq!(here(c, 4), PRODUCT.map(|one| one * 3.));
        for memory in [a, b, c, alpha, beta] {
            assert_eq!(cuMemFree_v2(memory), 0);
        }
        assert_eq!(cublasDestroy_v2(handle), 0);
    }
}

#[test]
fn lfr8_a_result_is_where_the_program_wants_it() {
    let _turn = begin();
    // SAFETY: as above.
    unsafe {
        let handle = word(|to| cublasCreate_v2(to));
        let (x, y) = (there(&A), there(&B));
        let mut own = 0f32;
        let to = (&raw mut own).cast();
        assert_eq!(cublasSdot_v2(handle, 6, x, 1, y, 1, to), 0);
        assert_eq!(own, 18.);
        let result = there(&[0.]);
        assert_eq!(cublasSetPointerMode_v2(handle, 1), 0);
        assert_eq!(cublasSdot_v2(handle, 6, x, 1, y, 1, result as *mut u8), 0);
        assert_eq!(cuCtxSynchronize(), 0);
        assert_eq!(here(result, 1), [18.]);
        assert_eq!(cublasDestroy_v2(handle), 0);
        // A new handle has the program's again, also under the same number.
        let handle = word(|to| cublasCreate_v2(to));
        assert_eq!(cublasSdot_v2(handle, 6, x, 1, y, 1, to), 0);
        assert_eq!(cublasDestroy_v2(handle), 0);
    }
}

#[test]
fn lfr8_a_product_of_cublaslt_says_whose_each_number_is() {
    let _turn = begin();
    // SAFETY: as above.
    unsafe {
        let handle = word(|to| cublasCreate_v2(to));
        let (a, b, c) = (there(&A), there(&B), there(&[1.; 4]));
        let desc = word(|to| cublasLtMatmulDescCreate(to, 68, 0));
        let layout = |rows, columns| word(|to| cublasLtMatrixLayoutCreate(to, 0, rows, columns, 0));
        let (of_a, of_b, of_c) = (layout(2, 3), layout(3, 2), layout(2, 2));
        let run = |alpha: u64, beta: u64| {
            cublasLtMatmul(
                handle,
                desc,
                alpha,
                a,
                of_a,
                b,
                of_b,
                beta,
                c,
                of_c,
                c,
                of_c,
                std::ptr::null(),
                0,
                0,
                0,
            )
        };
        let (two, ten) = (2f32, 10f32);
        assert_eq!(run(at(&two) as u64, at(&ten) as u64), 0);
        assert_eq!(here(c, 4), PRODUCT.map(|one| one * 2. + 10.));
        // Alpha is the device's, and beta is not.
        let (alpha, mode, zero) = (there(&[1.]), 4u32, 0f32);
        let value = (&raw const mode).cast();
        assert_eq!(cublasLtMatmulDescSetAttribute(desc, 2, value, 4), 0);
        assert_eq!(run(alpha, at(&zero) as u64), 0);
        assert_eq!(here(c, 4), PRODUCT);
        assert_eq!(cublasLtMatmulDescDestroy(desc), 0);
        assert_eq!(run(alpha, alpha), 7, "a description that is gone");
        assert_eq!(cublasDestroy_v2(handle), 0);
    }
}

#[test]
fn lfr8_errors_and_calls_that_are_not_there_are_cublass_own() {
    let _turn = begin();
    // SAFETY: as above.
    unsafe {
        let handle = word(|to| cublasCreate_v2(to));
        let one = 1f32;
        let wrong = |handle| {
            let one = at(&one);
            cublasSgemm_v2(handle, 0, 0, 2, 2, 3, one, 0, 9, 0, 3, one, 0, 2)
        };
        // What the library itself says, and a handle it never gave.
        assert_eq!((wrong(handle), wrong(handle + 8)), (7, 7));
        // One that this library of the host has not, and one that is not carried.
        assert_eq!(cublasSetMathMode(handle, 0), 15);
        assert_eq!(cublasSgemm_v2_64(), 15);
        // Its stream is the driver's, and only one that is there.
        let stream = word(|to| cuStreamCreate(to, 0));
        assert_eq!(cublasSetStream_v2(handle, stream), 0);
        assert_eq!(blas::stream(), stream);
        assert_eq!(cublasSetStream_v2(handle, 0x77), 7);
        assert_eq!(cublasDestroy_v2(handle), 0);
        // The runtime is another package, which is opened by itself.
        let memory = word(|to| cudaMalloc(to as u64, 64));
        assert_eq!(cuMemFree_v2(memory), 0);
    }
    let said = locked(&fake().said);
    for name in ["cublasSgemm_v2_64", "cuBLAS is fetched first"] {
        assert!(
            said.iter().any(|line| line.contains(name)),
            "{name}: {said:?}"
        );
    }
}

#[test]
fn lfr8_a_matrix_goes_to_the_device_column_by_column() {
    let _turn = begin();
    // SAFETY: as above.
    unsafe {
        // Whole columns, side by side on both sides.
        let to = there(&[0.; 6]);
        let from = A.as_ptr() as u64;
        assert_eq!(cublasSetMatrixAsync(2, 3, 4, from, 2, to, 2, 0), 0);
        assert_eq!(here(to, 6), A);
        assert_eq!(cublasSetVectorAsync(6, 4, from, 1, to, 1, 0), 0);
        assert_eq!(cublasSetMatrixAsync(2, 3, 4, from, 1, to, 2, 0), 7);
        assert_eq!(cublasSetVectorAsync(-1, 4, from, 1, to, 1, 0), 7);
        assert_eq!(cublasSetVectorAsync(0, 4, from, 1, to, 1, 0), 0);
        assert_eq!(cuMemFree_v2(to), 0);
    }
}
