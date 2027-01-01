//! Transforms, sparse matrices and systems of equations from the libraries a program loads to ones that are
//! this test's own, and back.

mod fake;

use cuda::calls::{cuCtxSetCurrent, cuCtxSynchronize, cuDevicePrimaryCtxRetain, cuInit};
use cuda::calls::{cuMemAlloc_v2, cuMemcpyDtoH_v2, cuMemcpyHtoDAsync_v2, cuStreamCreate};
use cumath::fft::calls::*;
use cumath::solver::calls::*;
use cumath::sparse::calls::*;
use fake::{driver, fake, locked, math, Here};
use std::ffi::CStr;
use std::sync::{Arc, Mutex, MutexGuard};

/// One test at a time: they have one device and one library of each.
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
unsafe fn there<T>(numbers: &[T]) -> u64 {
    let size = size_of_val(numbers);
    let at = word(|to| cuMemAlloc_v2(to, size));
    assert_eq!(
        cuMemcpyHtoDAsync_v2(at, numbers.as_ptr() as u64, size, 0),
        0
    );
    at
}

#[test]
fn lfr8_a_transform_is_after_the_copies_before_it_and_a_plan_keeps_its_stream() {
    let _turn = begin();
    // SAFETY: memory and handles of this test.
    unsafe {
        let mut plan = 0i32;
        assert_eq!(cufftCreate((&raw mut plan).cast()), 0);
        let (sizes, mut room) = ([4i64, 8], 0usize);
        let none = std::ptr::null();
        let to = (&raw mut room).cast();
        let made = cufftXtMakePlanMany(
            plan,
            2,
            sizes.as_ptr().cast(),
            none,
            1,
            0,
            4,
            none,
            1,
            0,
            4,
            3,
            to,
            4,
        );
        assert_eq!((plan, made, room), (7, 0, 640));
        let stream = word(|to| cuStreamCreate(to, 0));
        for _ in 0..3 {
            assert_eq!(cufftSetStream(plan, stream), 0);
        }
        assert_eq!(*locked(&math::STREAMS), [(7, stream)]);
        assert_eq!(cufftSetStream(plan, 0x77), 1, "a stream that is none");
        let memory = there(&[1f32, 2., 3., 4.]);
        assert_eq!(cufftXtExec(plan, memory, memory, -1), 0);
        let mut got = [0f32; 4];
        assert_eq!(cuMemcpyDtoH_v2(got.as_mut_ptr() as u64, memory, 16), 0);
        assert_eq!(got, [2., 4., 6., 8.]);
        assert_eq!(cufftDestroy(plan), 0);
        // Another plan with the number is told its stream again.
        assert_eq!(cufftSetStream(plan, stream), 0);
        assert_eq!(locked(&math::STREAMS).len(), 2);
        // For several GPUs at once: not carried, and it says so.
        assert_eq!(cufftXtSetGPUs(), 16);
    }
    let said = locked(&fake().said);
    assert!(said.iter().any(|line| line.contains("cufftXtSetGPUs")));
}

#[test]
fn lfr8_a_sparse_product_has_its_numbers_from_the_program_or_the_device() {
    let _turn = begin();
    // SAFETY: as above.
    unsafe {
        let handle = word(|to| cusparseCreate(to));
        let rows = there(&[0i32, 2, 3, 0]);
        let matrix = word(|to| cusparseCreateCsr(to, 2, 2, 3, rows, rows, rows, 2, 2, 0, 1));
        let [x, y] = [0; 2].map(|_: i32| word(|to| cusparseCreateDnVec(to, 2, rows, 1)));
        /// `CUDA_R_64F` and `CUDA_C_64F`.
        const DOUBLE: u32 = 1;
        const COMPLEX: u32 = 5;
        let run = |alpha: *const f64, beta: *const f64, kind| {
            let (alpha, beta) = (alpha.cast(), beta.cast());
            cusparseSpMV(handle, 0, alpha, matrix, x, beta, y, kind, 0, 0)
        };
        let (alpha, beta) = ([1.5f64, -1.5], [2.5f64, 0.]);
        assert_eq!(run(alpha.as_ptr(), beta.as_ptr(), DOUBLE), 0);
        assert_eq!(run(alpha.as_ptr(), beta.as_ptr(), COMPLEX), 0);
        // A kind nobody knows the length of is not guessed.
        assert_eq!(run(alpha.as_ptr(), beta.as_ptr(), 99), 10);
        let (alpha, beta) = (there(&alpha), there(&beta));
        // This test's library reads them at once.
        assert_eq!(cuCtxSynchronize(), 0);
        assert_eq!(cusparseSetPointerMode(handle, 1), 0);
        assert_eq!(run(alpha as *const f64, beta as *const f64, COMPLEX), 0);
        assert_eq!(cusparseSetPointerMode(handle, 0), 0);
        let mut count = 0i32;
        let of = word(|to| cusparseCreateMatDescr(to));
        let to = (&raw mut count).cast();
        let asked = cusparseXcsrgeam2Nnz(
            handle, 2, 2, of, 3, rows, rows, of, 3, rows, rows, of, rows, to, 0,
        );
        assert_eq!((asked, count), (0, 11));
        assert_eq!(cusparseDestroySpMat(matrix), 0);
        // One that is gone, and one that never was.
        assert_eq!(run([1.5].as_ptr(), [2.5].as_ptr(), DOUBLE), 3);
        assert_eq!(cusparseDestroyDnVec(x + 8), 3);
        let text = |status| CStr::from_ptr(cusparseGetErrorString(status).cast());
        assert_eq!((text(0), text(3)), (c"success", c"invalid value"));
        assert_eq!(cusparseDestroy(handle), 0);
    }
    // What it looks for is there before it.
    let opened = locked(&fake().opened);
    let place = |what: &str| opened.iter().position(|one| one.0 == what).unwrap();
    assert!(place("nvJitLink") < place("cuSPARSE"));
}

#[test]
fn lfr8_a_solver_has_room_on_the_host_and_gives_back_what_it_writes_there() {
    let _turn = begin();
    // SAFETY: as above.
    unsafe {
        let handle = word(|to| cusolverDnCreate(to));
        let params = word(|to| cusolverDnCreateParams(to));
        let matrix = there(&[0f32; 9]);
        let solve = |room: &mut [u8]| {
            let at = if room.is_empty() {
                std::ptr::null_mut()
            } else {
                room.as_mut_ptr()
            };
            let size = room.len();
            cusolverDnXsyevd(
                handle, params, 1, 0, 3, 0, matrix, 3, 0, matrix, 0, matrix, 0, at, size, matrix,
            )
        };
        // The program's own room stays as it is: the function had the host's.
        let mut room = [3u8; 1000];
        assert_eq!((solve(&mut room), room), (0, [3; 1000]));
        assert_eq!(solve(&mut []), 6, "the library's own error");
        let mut norms = [0f64; 3];
        let to = norms.as_mut_ptr().cast();
        let done = cusolverDnSgesvdaStridedBatched(
            handle, 1, 1, 1, 1, matrix, 1, 1, matrix, 1, matrix, 1, 1, matrix, 1, 1, matrix, 1,
            matrix, to, 3,
        );
        assert_eq!((done, norms), (0, [0.25, 1.25, 2.25]));
        assert_eq!(cusolverDnDestroyParams(params), 0);
        assert_eq!(cusolverDnDestroy(handle), 0);
    }
    let opened = locked(&fake().opened);
    let place = |what: &str| opened.iter().position(|one| one.0 == what).unwrap();
    let solver = place("cuSOLVER");
    assert!(place("cuBLAS") < solver && place("cuSPARSE") < solver);
}
