//! Layers of a network from the cuDNN a program loads to one that is this test's own, and back.

mod fake;

use cuda::calls::{cuCtxSetCurrent, cuDevicePrimaryCtxRetain, cuInit};
use cuda::calls::{cuMemAlloc_v2, cuMemcpyDtoH_v2, cuMemcpyHtoDAsync_v2, cuStreamCreate};
use cudnn::calls::*;
use fake::{dnn, driver, fake, locked, Here};
use std::ffi::CStr;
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

fn word(give: impl FnOnce(u64) -> i32) -> u64 {
    let mut word = 0u64;
    assert_eq!(give((&raw mut word) as u64), 0);
    word
}

fn list(numbers: &[i32]) -> u64 {
    numbers.as_ptr() as u64
}

/// Memory of the device with these numbers, which come there after what was asked for before.
unsafe fn there(numbers: &[f32]) -> u64 {
    let size = size_of_val(numbers);
    let at = word(|to| cuMemAlloc_v2(to as *mut u8, size));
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

const X: [f32; 4] = [1., 2., 3., 4.];

#[test]
fn lfr8_a_convolution_has_what_the_program_described() {
    let _turn = begin();
    // SAFETY: memory and descriptors of this test.
    unsafe {
        let handle = word(|to| cudnnCreate(to as *mut u8));
        let left = dnn::there();
        let of_x = word(|to| cudnnCreateTensorDescriptor(to));
        let of_y = word(|to| cudnnCreateTensorDescriptor(to));
        let sizes = [1, 1, 2, 2];
        let set = |tensor, strides| cudnnSetTensorNdDescriptor(tensor, 0, 4, list(&sizes), strides);
        // Side by side when no strides are said.
        assert_eq!((set(of_x, 0), set(of_y, list(&[8, 4, 2, 1]))), (0, 0));
        let of_w = word(|to| cudnnCreateFilterDescriptor(to));
        assert_eq!(
            cudnnSetFilterNdDescriptor(of_w, 0, 1, 4, list(&[1, 1, 3, 3])),
            0
        );
        let layer = word(|to| cudnnCreateConvolutionDescriptor(to));
        let (padding, strides, dilation) = (list(&[1, 2]), list(&[3, 4]), list(&[5, 6]));
        let set = cudnnSetConvolutionNdDescriptor(layer, 2, padding, strides, dilation, 1, 0);
        assert_eq!(set, 0);
        assert_eq!(cudnnSetConvolutionGroupCount(layer, 7), 0);
        assert_eq!(cudnnSetConvolutionMathType(layer, 2), 0);
        assert_eq!(
            dnn::there(),
            left,
            "nothing is asked before a call needs it"
        );

        let (x, w, y) = (there(&X), there(&[10.]), there(&[1.; 4]));
        let run = |alpha: f32, beta: f32| {
            let (alpha, beta) = (Box::new(alpha), Box::new(beta));
            let [alpha, beta] = [&alpha, &beta].map(|one| std::ptr::from_ref(&**one).cast());
            cudnnConvolutionForward(
                handle, alpha, of_x, x, of_w, w, layer, 0, 0, 0, beta, of_y, y,
            )
        };
        assert_eq!(run(2., 100.), 0);
        assert_eq!(here(y, 4), [120., 140., 160., 180.]);
        let told = locked(&dnn::LAST).clone();
        assert_eq!(told[0]["tensor"], [0, 1, 1, 2, 2, 4, 4, 2, 1]);
        assert_eq!(told[1]["filter"], [0, 1, 1, 1, 3, 3]);
        assert_eq!(told[2]["convolution"], [1, 0, 1, 2, 3, 4, 5, 6]);
        assert_eq!((&told[2]["groups"], &told[2]["math"]), (&vec![7], &vec![2]));
        assert_eq!(told[3]["tensor"][5..], [8, 4, 2, 1]);
        assert_eq!(dnn::there(), left, "what was made for the call is gone");

        // What the library says of a description comes from the call, and what is wrong in itself at once.
        assert_eq!(cudnnSetTensorNdDescriptor(of_x, 99, 4, list(&sizes), 0), 0);
        assert_eq!(run(1., 0.), 2000);
        assert_eq!(
            cudnnSetTensorNdDescriptor(of_x, 0, 9, list(&sizes), 0),
            2000
        );
        assert_eq!(
            cudnnSetTensorNdDescriptor(of_x, 0, 2, list(&[1, 0]), 0),
            2000
        );
        assert_eq!(dnn::there(), left);
        assert_eq!(cudnnDestroyTensorDescriptor(of_x), 0);
        assert_eq!(cudnnDestroyTensorDescriptor(of_y), 0);
        assert_eq!(cudnnDestroyFilterDescriptor(of_w), 0);
        assert_eq!(cudnnDestroyConvolutionDescriptor(layer), 0);

        // A number of 8 bytes, none, and an error that is the library's.
        let alpha = 0.1f64;
        let result = cudnnBatchNormalizationForwardInference(
            handle,
            0,
            (&raw const alpha).cast(),
            std::ptr::null(),
            0,
            0,
            0,
            0,
            0,
            0,
            0,
            0,
            0,
            1e-5,
        );
        assert_eq!(result, 3003);
        let mut said = [0u8; 64];
        cudnnGetLastErrorString(said.as_mut_ptr() as u64, said.len());
        let said = CStr::from_bytes_until_nul(&said).unwrap();
        assert_eq!(said, c"a shape that is none");
        assert_eq!(cudnnDestroy(handle), 0);
    }
    // cuDNN looks for cuBLAS, and so that is there first.
    let opened = locked(&fake().opened);
    let place = |what: &str| opened.iter().position(|one| one.0 == what).unwrap();
    assert!(place("cuBLAS") < place("cuDNN"));
    assert_eq!(opened[place("cuDNN")].1, "9.29.0.40");
}

#[test]
fn lfr8_a_graph_is_run_with_the_tensors_and_numbers_of_each_time() {
    let _turn = begin();
    const BACKEND: u32 = 15;
    // SAFETY: as above.
    unsafe {
        let handle = word(|to| cudnnCreate(to as *mut u8));
        let make = |kind| word(|to| cudnnBackendCreateDescriptor(kind, to as *mut u8));
        let (engine, plan, search) = (make(2), make(5), make(4));
        let set = |to, attribute, kind, values: &[u64]| {
            let (count, values) = (values.len() as i64, values.as_ptr() as u64);
            cudnnBackendSetAttribute(to, attribute, kind, count, values)
        };
        assert_eq!(set(plan, 401, BACKEND, &[engine]), 0);
        assert_eq!(set(plan, 400, 0, &[handle]), 0);
        // Neither what no library gave nor what it says itself is wrong.
        assert_eq!(set(plan, 401, BACKEND, &[engine + 1]), 2000);
        assert_eq!(set(plan, 401, 99, &[engine]), 2010);
        assert_eq!(set(plan, 777, 3, &[1]), 2010);
        assert_eq!(cudnnBackendFinalize(plan), 0);
        // The descriptors for an answer are the program's.
        let (mut count, mut answers) = (0i64, [make(3)]);
        let mut get = |room| {
            let (count, answers) = ((&raw mut count) as u64, answers.as_mut_ptr() as u64);
            cudnnBackendGetAttribute(search, 202, BACKEND, room, count, answers)
        };
        assert_eq!((get(0), get(1)), (0, 0));
        assert_eq!(count, 1);

        let left = dnn::there();
        let (x, w, y) = (there(&X), there(&[10.]), there(&[0.; 4]));
        let mut number = Box::new(3f32);
        let pack = make(16);
        assert_eq!(cudnnBackendExecute(handle, plan, pack), 2004);
        let at_number = std::ptr::from_ref(&*number) as u64;
        assert_eq!(set(pack, 1001, 6, &[x, w, y, at_number]), 0);
        assert_eq!(set(pack, 1000, 3, &[5, 6, 7, 9]), 0);
        assert_eq!(set(pack, 1003, 6, &[0]), 0);
        assert_eq!(set(pack, 1001, 3, &[x]), 2010);
        assert_eq!(cudnnBackendFinalize(pack), 0);
        assert_eq!(cudnnBackendExecute(handle, plan, pack), 0);
        assert_eq!(here(y, 4), X.map(|one| one * 30.));
        // The number is what the program has there when it runs the plan.
        *number = 4.;
        assert_eq!(cudnnBackendExecute(handle, plan, pack), 0);
        assert_eq!(here(y, 4), X.map(|one| one * 40.));
        assert_eq!(cudnnBackendDestroyDescriptor(pack), 0);
        assert_eq!(dnn::there(), left);
        for one in [engine, plan, search, answers[0]] {
            assert_eq!(cudnnBackendDestroyDescriptor(one), 0);
        }
        assert_eq!(cudnnBackendExecute(handle, plan, plan), 2000);
        assert_eq!(cudnnDestroy(handle), 0);
    }
}

#[test]
fn lfr8_a_stream_that_a_handle_has_is_not_given_again() {
    let _turn = begin();
    // SAFETY: as above.
    unsafe {
        let handle = word(|to| cudnnCreate(to as *mut u8));
        let stream = word(|to| cuStreamCreate(to as *mut u8, 0));
        locked(&dnn::STREAMS).clear();
        for one in [stream, stream, 0, 0, stream] {
            assert_eq!(cudnnSetStream(handle, one), 0);
        }
        assert_eq!(*locked(&dnn::STREAMS), [stream, 0, stream]);
        assert_eq!(cudnnSetStream(handle, 0x77), 2000);
        assert_eq!(cudnnDestroy(handle), 0);
        assert_eq!(cudnnSetStream(handle, stream), 2000, "the handle is gone");
    }
}

#[test]
fn lfr8_weights_and_labels_are_where_the_library_and_the_program_have_them() {
    let _turn = begin();
    // SAFETY: as above.
    unsafe {
        let handle = word(|to| cudnnCreate(to as *mut u8));
        let network = word(|to| cudnnCreateRNNDescriptor(to as *mut u8));
        let space = there(&[0.; 16]);
        let [matrix, bias] = [0; 2].map(|_: i32| word(|to| cudnnCreateTensorDescriptor(to)));
        let (mut at_matrix, mut at_bias) = (0u64, 0u64);
        let result = cudnnGetRNNWeightParams(
            handle,
            network,
            1,
            64,
            space,
            2,
            matrix,
            (&raw mut at_matrix) as u64,
            bias,
            (&raw mut at_bias) as u64,
        );
        assert_eq!((result, at_matrix, at_bias), (0, space + 16, space + 48));
        let (mut kind, mut count, mut sizes, mut strides) = (9u32, 0i32, [0i32; 5], [0i32; 5]);
        let got = cudnnGetTensorNdDescriptor(
            matrix,
            5,
            (&raw mut kind) as u64,
            (&raw mut count) as u64,
            sizes.as_mut_ptr() as u64,
            strides.as_mut_ptr() as u64,
        );
        assert_eq!((got, kind, count), (0, 0, 3));
        assert_eq!((sizes, strides), ([1, 3, 4, 0, 0], [12, 4, 1, 0, 0]));

        // Times, sequences and labels.
        assert_eq!(
            cudnnSetTensorNdDescriptor(matrix, 0, 3, list(&[11, 2, 20]), 0),
            0
        );
        let loss = word(|to| cudnnCreateCTCLossDescriptor(to as *mut u8));
        let labels = list(&[5, 6, 7, 8, 9]);
        let (lengths, times) = (list(&[2, 3]), list(&[10, 11]));
        let result = cudnnCTCLoss(
            handle, matrix, space, labels, lengths, times, space, matrix, space, 0, loss, space, 64,
        );
        assert_eq!(result, 0);
        assert_eq!(cudnnDestroyCTCLossDescriptor(loss), 0);
        assert_eq!(cudnnDestroyRNNDescriptor(network), 0);
        assert_eq!(cudnnDestroyTensorDescriptor(matrix), 0);
        assert_eq!(cudnnDestroyTensorDescriptor(bias), 0);
        assert_eq!(cudnnDestroy(handle), 0);
    }
}

#[test]
fn lfr8_the_library_says_its_own_version_and_errors() {
    let _turn = begin();
    // SAFETY: as above.
    unsafe {
        assert_eq!(cudnnGetVersion(), 92_900);
        let mut minor = 0i32;
        assert_eq!(cudnnGetProperty(1, (&raw mut minor) as u64), 0);
        assert_eq!(
            (minor, cudnnGetProperty(3, (&raw mut minor) as u64)),
            (29, 2000)
        );
        assert_eq!(cudnnGetCudartVersion(), 120_800);
        let text = |status| CStr::from_ptr(cudnnGetErrorString(status).cast());
        assert_eq!(text(0), c"CUDNN_STATUS_SUCCESS");
        assert_eq!(text(2008), c"CUDNN_STATUS_BAD_PARAM_SHAPE_MISMATCH");
        assert_eq!(text(7), c"CUDNN_UNKNOWN_STATUS");
        // One that is not carried.
        assert_eq!(cudnnFusedOpsExecute(), 3000);
    }
    let said = locked(&fake().said);
    assert!(said
        .iter()
        .any(|line| line.contains("cudnnFusedOpsExecute")));
}
