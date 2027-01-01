//! What a node of a graph is told, which the runtime and the driver say in one structure but for a few
//! words of it.

use crate::{error, parts, LINES};

/// The words of `cudaGraphNodeParams` and `CUgraphNodeParams`: the kind, one that is not used, and what
/// the kind of node has.
const WORDS: usize = 32;
const FIRST: usize = 2;

/// `cudaGraphNodeType`, which is the driver's.
mod kind {
    pub const KERNEL: u32 = 0;
    pub const COPY: u32 = 1;
    pub const FILL: u32 = 2;
    pub const ALLOCATE: u32 = 10;
    pub const CONDITIONAL: u32 = 13;
}

/// What the driver is told of a node.
///
/// # Safety
///
/// `params` is null or a whole structure.
pub unsafe fn for_driver(params: u64) -> Result<[u64; WORDS], i32> {
    if params == 0 {
        return Err(error::INVALID_VALUE);
    }
    // The nodes are of the device that this thread uses.
    crate::begin()?;
    // SAFETY: the caller's contract.
    let mut told = unsafe { (params as *const [u64; WORDS]).read_unaligned() };
    let own = &mut told[FIRST..];
    // The context has a word that the runtime of CUDA 12 does not have.
    let context = |given: u64| match given {
        given if given != 0 && cfg!(feature = "cuda13") => given,
        _ => crate::context(),
    };
    match told_kind(params) {
        kind::KERNEL => {
            /// How a program of CUDA 13 says it: `cudaKernelFunctionTypeKernel` and `...Function`.
            const KERNEL: u32 = 2;
            const FUNCTION: u32 = 3;
            let of = if cfg!(feature = "cuda13") {
                own[8] as u32
            } else {
                0
            };
            let given = own[0];
            let of_context = own[7];
            // A function, or where that is none a kernel, and the context.
            (own[0], own[7]) = match of {
                KERNEL => (0, given),
                FUNCTION => (given, 0),
                _ => (parts::kernel(given)?, 0),
            };
            own[8] = context(of_context);
        }
        kind::COPY => return Err(LINES.unsupported("cudaGraphAddNode of a copy")),
        kind::FILL => own[5] = context(own[5]),
        kind::CONDITIONAL => own[3] = context(own[3]),
        _ => {}
    }
    Ok(told)
}

fn told_kind(params: u64) -> u32 {
    // SAFETY: the caller of [`for_driver`] and [`answer`] has a whole structure there.
    unsafe { (params as *const u32).read_unaligned() }
}

/// Gives back what the driver said in the structure: the graphs of a conditional node, or where memory
/// will be.
///
/// # Safety
///
/// `params` is the program's structure, and `told` what [`for_driver`] made of it.
pub unsafe fn answer(params: u64, told: &[u64; WORDS]) {
    let word = match told_kind(params) {
        kind::CONDITIONAL => FIRST + 2,
        kind::ALLOCATE => FIRST + 14,
        _ => return,
    };
    // SAFETY: the caller's contract.
    unsafe { (params as *mut u64).add(word).write_unaligned(told[word]) };
}
