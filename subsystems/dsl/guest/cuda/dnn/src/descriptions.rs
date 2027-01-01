//! Tensors, filters, convolutions and activations, which a program only describes. Nobody asks the host
//! about one before a call uses it, and then the host's library sees all that was said.

use crate::{error, give, told};
use dsl_cuda_calls::described::*;

/// The description at `at`, or none for null.
///
/// # Safety
///
/// `at` is null or one that [`make`] gave and that is still there.
pub unsafe fn at<'a>(at: u64) -> Option<&'a mut Description> {
    // SAFETY: the caller's contract.
    unsafe { (at as *mut Description).as_mut() }
}

unsafe fn make(to: u64, kind: u32) -> i32 {
    if to == 0 {
        return error::NULL_POINTER;
    }
    let one = Box::into_raw(Box::new(Description::new(kind)));
    // SAFETY: a place of the caller's.
    unsafe { give(to, one as u64) };
    0
}

unsafe fn destroy(one: u64) -> i32 {
    if one != 0 {
        // SAFETY: the caller's word that it is one of `make`'s, and used no more.
        drop(unsafe { Box::from_raw(one as *mut Description) });
    }
    0
}

/// Puts `count` numbers at `from` where `place` says.
unsafe fn list(it: &mut Description, place: usize, from: u64, count: usize) {
    for at in 0..count {
        // SAFETY: the caller's numbers.
        it.numbers[place + at] = unsafe { (from as *const i32).add(at).read_unaligned() };
    }
}

/// How many dimensions, if there can be so many.
fn dimensions(count: i32) -> Option<usize> {
    usize::try_from(count)
        .ok()
        .filter(|&count| count <= DIMENSIONS)
}

/// Gives a list back for a program that has room for `room` numbers.
unsafe fn give_list(to: u64, list: &[i32], room: i32) {
    if to != 0 {
        for (at, &number) in list.iter().take(room.max(0) as usize).enumerate() {
            // SAFETY: the caller's room.
            unsafe { give(to + at as u64 * 4, number) };
        }
    }
}

/// Fills in the strides of a tensor whose numbers lie side by side.
fn pack(it: &mut Description, count: usize) {
    let mut stride = 1i32;
    for at in (0..count).rev() {
        it.numbers[SECOND + at] = stride;
        stride = stride.saturating_mul(it.numbers[FIRST + at]);
    }
}

/// The functions of a kind that differ in nothing else.
macro_rules! of_kind {
    ($($create:ident $destroy:ident $kind:ident)*) => {$(
        pub unsafe fn $create(to: u64) -> i32 {
            make(to, $kind)
        }

        pub unsafe fn $destroy(one: u64) -> i32 {
            destroy(one)
        }
    )*};
}

#[allow(
    non_snake_case,
    clippy::missing_safety_doc,
    clippy::too_many_arguments,
    unsafe_op_in_unsafe_fn
)]
pub mod exports {
    use super::*;

    of_kind! {
        cudnnCreateTensorDescriptor cudnnDestroyTensorDescriptor TENSOR
        cudnnCreateFilterDescriptor cudnnDestroyFilterDescriptor FILTER
        cudnnCreateConvolutionDescriptor cudnnDestroyConvolutionDescriptor CONVOLUTION
        cudnnCreateActivationDescriptor cudnnDestroyActivationDescriptor ACTIVATION
    }

    pub unsafe fn cudnnSetTensorNdDescriptor(
        desc: u64,
        dataType: u32,
        nbDims: i32,
        dimA: u64,
        strideA: u64,
    ) -> i32 {
        let (Some(it), Some(count)) = (at(desc), dimensions(nbDims)) else {
            return error::BAD_PARAM;
        };
        if dimA == 0 && count > 0 {
            return error::NULL_POINTER;
        }
        let mut new = Description::new(TENSOR);
        new.said = SELF;
        (new.numbers[TYPE], new.numbers[COUNT]) = (dataType as i32, nbDims);
        list(&mut new, FIRST, dimA, count);
        if new.list(FIRST).iter().any(|&size| size <= 0) {
            return error::BAD_PARAM;
        }
        if strideA == 0 {
            pack(&mut new, count);
        } else {
            list(&mut new, SECOND, strideA, count);
        }
        *it = new;
        0
    }

    /// A tensor of four dimensions whose numbers lie side by side, in the order that the format says.
    pub unsafe fn cudnnSetTensor4dDescriptor(
        desc: u64,
        format: u32,
        dataType: u32,
        n: i32,
        c: i32,
        h: i32,
        w: i32,
    ) -> i32 {
        /// `CUDNN_TENSOR_NCHW` and `CUDNN_TENSOR_NHWC`.
        const ROWS: u32 = 0;
        const CHANNELS_LAST: u32 = 1;
        let of = |sizes: &[i32]| {
            sizes
                .iter()
                .fold(1i32, |all, &size| all.saturating_mul(size))
        };
        let strides = match format {
            ROWS => [of(&[c, h, w]), of(&[h, w]), w, 1],
            CHANNELS_LAST => [of(&[h, w, c]), 1, of(&[w, c]), c],
            _ => return crate::LINES.unsupported("this format of a tensor in cuDNN"),
        };
        let (sizes, strides) = ([n, c, h, w], strides);
        let (sizes, strides) = (&raw const sizes, &raw const strides);
        cudnnSetTensorNdDescriptor(desc, dataType, 4, sizes as u64, strides as u64)
    }

    pub unsafe fn cudnnGetTensorNdDescriptor(
        desc: u64,
        nbDimsRequested: i32,
        dataType: u64,
        nbDims: u64,
        dimA: u64,
        strideA: u64,
    ) -> i32 {
        let Some(it) = at(desc) else {
            return error::BAD_PARAM;
        };
        give(dataType, it.numbers[TYPE]);
        give(nbDims, it.numbers[COUNT]);
        give_list(dimA, it.list(FIRST), nbDimsRequested);
        give_list(strideA, it.list(SECOND), nbDimsRequested);
        0
    }

    pub unsafe fn cudnnSetFilterNdDescriptor(
        desc: u64,
        dataType: u32,
        format: u32,
        nbDims: i32,
        dims: u64,
    ) -> i32 {
        let (Some(it), Some(count)) = (at(desc), dimensions(nbDims)) else {
            return error::BAD_PARAM;
        };
        if dims == 0 && count > 0 {
            return error::NULL_POINTER;
        }
        let mut new = Description::new(FILTER);
        new.said = SELF;
        (new.numbers[TYPE], new.numbers[COUNT]) = (dataType as i32, nbDims);
        list(&mut new, FIRST, dims, count);
        if new.list(FIRST).iter().any(|&size| size <= 0) {
            return error::BAD_PARAM;
        }
        new.numbers[SECOND] = format as i32;
        *it = new;
        0
    }

    pub unsafe fn cudnnGetFilterNdDescriptor(
        desc: u64,
        nbDimsRequested: i32,
        dataType: u64,
        format: u64,
        nbDims: u64,
        dims: u64,
    ) -> i32 {
        let Some(it) = at(desc) else {
            return error::BAD_PARAM;
        };
        give(dataType, it.numbers[TYPE]);
        give(format, it.numbers[SECOND]);
        give(nbDims, it.numbers[COUNT]);
        give_list(dims, it.list(FIRST), nbDimsRequested);
        0
    }

    pub unsafe fn cudnnSetConvolutionNdDescriptor(
        desc: u64,
        arrayLength: i32,
        padA: u64,
        filterStrideA: u64,
        dilationA: u64,
        mode: u32,
        computeType: u32,
    ) -> i32 {
        let (Some(it), Some(count)) = (at(desc), dimensions(arrayLength)) else {
            return error::BAD_PARAM;
        };
        if count > 0 && [padA, filterStrideA, dilationA].contains(&0) {
            return error::NULL_POINTER;
        }
        it.said |= SELF;
        (it.numbers[TYPE], it.numbers[COUNT]) = (computeType as i32, arrayLength);
        list(it, FIRST, padA, count);
        list(it, SECOND, filterStrideA, count);
        list(it, THIRD, dilationA, count);
        it.numbers[MODE] = mode as i32;
        0
    }

    pub unsafe fn cudnnSetConvolutionGroupCount(desc: u64, groupCount: i32) -> i32 {
        let Some(it) = at(desc).filter(|_| groupCount > 0) else {
            return error::BAD_PARAM;
        };
        it.said |= GROUPS;
        it.numbers[GROUP_COUNT] = groupCount;
        0
    }

    pub unsafe fn cudnnSetConvolutionMathType(desc: u64, mathType: u32) -> i32 {
        let Some(it) = at(desc) else {
            return error::BAD_PARAM;
        };
        it.said |= MATH;
        it.numbers[MATH_TYPE] = mathType as i32;
        0
    }

    pub unsafe fn cudnnSetActivationDescriptor(
        desc: u64,
        mode: u32,
        reluNanOpt: u32,
        coef: f64,
    ) -> i32 {
        let Some(it) = at(desc) else {
            return error::BAD_PARAM;
        };
        let coef = coef.to_bits();
        it.said = SELF;
        it.numbers[..4].copy_from_slice(&[
            mode as i32,
            reluNanOpt as i32,
            coef as i32,
            (coef >> 32) as i32,
        ]);
        0
    }

    /// The arrays of the program's for a loss: how many sequences there are, and how many labels in all.
    unsafe fn of_loss(probs: u64, lengths: u64) -> Option<(usize, usize)> {
        // A probability is by its time, its sequence and its label.
        let sequences = usize::try_from(*at(probs)?.list(FIRST).get(1)?).ok()?;
        if lengths == 0 {
            return None;
        }
        let mut labels = 0usize;
        for sequence in 0..sequences {
            let length = told((lengths as *const i32).add(sequence));
            labels = labels.checked_add(usize::try_from(length).ok()?)?;
        }
        Some((sequences, labels))
    }

    pub unsafe fn cudnnCTCLoss(
        handle: u64,
        probsDesc: u64,
        probs: u64,
        labels: u64,
        labelLengths: u64,
        inputLengths: u64,
        costs: u64,
        gradientsDesc: u64,
        gradients: u64,
        algo: u32,
        loss: u64,
        workspace: u64,
        size: usize,
    ) -> i32 {
        let Some((sequences, all)) = of_loss(probsDesc, labelLengths) else {
            return error::BAD_PARAM;
        };
        crate::wire::ctc_loss(
            handle,
            probsDesc,
            probs,
            labels as *const u8,
            labelLengths as *const u8,
            inputLengths as *const u8,
            all,
            sequences,
            costs,
            gradientsDesc,
            gradients,
            algo,
            loss,
            workspace,
            size,
        )
    }

    pub unsafe fn cudnnGetCTCLossWorkspaceSize(
        handle: u64,
        probsDesc: u64,
        gradientsDesc: u64,
        labels: u64,
        labelLengths: u64,
        inputLengths: u64,
        algo: u32,
        loss: u64,
        size: u64,
    ) -> i32 {
        let Some((sequences, all)) = of_loss(probsDesc, labelLengths) else {
            return error::BAD_PARAM;
        };
        crate::wire::ctc_loss_size(
            handle,
            probsDesc,
            gradientsDesc,
            labels as *const u8,
            labelLengths as *const u8,
            inputLengths as *const u8,
            all,
            sequences,
            algo,
            loss,
            size as *mut u8,
        )
    }

    pub unsafe fn cudnnGetRNNWeightParams(
        handle: u64,
        rnn: u64,
        layer: i32,
        size: usize,
        space: u64,
        linear: i32,
        matrix: u64,
        matrix_at: u64,
        bias: u64,
        bias_at: u64,
    ) -> i32 {
        let mut made = [[0u8; Description::LEN]; 2];
        let [of_matrix, of_bias] = &mut made;
        let result = crate::wire::weight_params(
            handle,
            rnn,
            layer,
            size,
            space,
            linear,
            of_matrix.as_mut_ptr(),
            matrix_at as *mut u8,
            of_bias.as_mut_ptr(),
            bias_at as *mut u8,
        );
        if result == 0 {
            for (to, made) in [(matrix, &made[0]), (bias, &made[1])] {
                if let (Some(to), Some(made)) = (at(to), Description::from_bytes(made)) {
                    *to = made;
                }
            }
        }
        result
    }
}
