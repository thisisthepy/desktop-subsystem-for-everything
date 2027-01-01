//! NVIDIA's cuDNN of the host, for one program of the guest. It is a part of [`super`], as the runtime
//! and cuBLAS are: its calls come over the same rings, in their order with the driver's.
//!
//! The library is used as published. What the program only described comes with each call, and is made
//! into the library's own for as long as the call takes. So is where the tensors of one execution are.

use super::*;
use dsl_cuda_calls::described::{
    self, size_of_kind, Description, OF_DESCRIPTOR, OF_HANDLE, OF_POINTER,
};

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
    include!(concat!(env!("OUT_DIR"), "/dnn.rs"));
}

pub use calls::Api;
use calls::{INVALID as BAD_PARAM, UNSUPPORTED as NOT_SUPPORTED};

/// `CUDNN_STATUS_BAD_PARAM_NULL_POINTER`.
const NULL_POINTER: i32 = 2002;

type Destroy = unsafe extern "C" fn(u64) -> i32;

/// A descriptor of the library's that is there while this is.
pub(super) struct Made {
    handle: u64,
    destroy: Option<Destroy>,
}

impl Made {
    const NONE: Self = Self {
        handle: 0,
        destroy: None,
    };

    /// Has the library make one.
    ///
    /// # Safety
    ///
    /// The functions make and end one of a kind.
    unsafe fn new(create: impl FnOnce(u64) -> i32, destroy: Option<Destroy>) -> Result<Self, i32> {
        let destroy = destroy.ok_or(NOT_SUPPORTED)?;
        let mut handle = 0u64;
        match create((&raw mut handle) as u64) {
            0 => Ok(Self {
                handle,
                destroy: Some(destroy),
            }),
            error => Err(error),
        }
    }

    pub fn handle(&self) -> u64 {
        self.handle
    }
}

impl Drop for Made {
    fn drop(&mut self) {
        if let Some(destroy) = self.destroy {
            // SAFETY: the library's own, which nobody else knows.
            unsafe { destroy(self.handle) };
        }
    }
}

fn went(result: i32) -> Result<(), i32> {
    match result {
        0 => Ok(()),
        error => Err(error),
    }
}

/// The library's function of a name, or that there is none.
macro_rules! get {
    ($state:ident.$name:ident) => {
        match $state.dnn().$name {
            Some(function) => Ok(function),
            None => {
                $state.unsupported(stringify!($name));
                Err(NOT_SUPPORTED)
            }
        }
    };
}

impl State {
    /// The library's functions: none before the program asked for it.
    pub(super) fn dnn(&self) -> &Api {
        self.process.dnn.api()
    }

    /// Makes the library's own of what the program described, or gives the library's error. No bytes
    /// are null.
    ///
    /// # Safety
    ///
    /// The library's functions are what their names say.
    unsafe fn dnn_made(&self, bytes: &[u8]) -> Result<Result<Made, i32>, Malformed> {
        if bytes.is_empty() {
            return Ok(Ok(Made::NONE));
        }
        let told = Description::from_bytes(bytes).ok_or(Malformed)?;
        // SAFETY: the caller's word, and lists that `told` has whole.
        Ok(unsafe { self.make(&told) })
    }

    unsafe fn make(&self, told: &Description) -> Result<Made, i32> {
        use described::*;
        let numbers = &told.numbers;
        let (kind, count) = (numbers[TYPE] as u32, numbers[COUNT]);
        let list = |at: usize| numbers[at..].as_ptr();
        let said = |what: u32| told.said & what != 0;
        // SAFETY: the caller's.
        unsafe {
            match told.kind {
                TENSOR => {
                    let create = get!(self.cudnnCreateTensorDescriptor)?;
                    let destroy = self.dnn().cudnnDestroyTensorDescriptor;
                    let made = Made::new(|to| create(to), destroy)?;
                    if said(SELF) {
                        let (sizes, strides) = (list(FIRST) as u64, list(SECOND) as u64);
                        let set = get!(self.cudnnSetTensorNdDescriptor)?;
                        went(set(made.handle, kind, count, sizes, strides))?;
                    }
                    Ok(made)
                }
                FILTER => {
                    let create = get!(self.cudnnCreateFilterDescriptor)?;
                    let destroy = self.dnn().cudnnDestroyFilterDescriptor;
                    let made = Made::new(|to| create(to), destroy)?;
                    if said(SELF) {
                        let (format, sizes) = (numbers[SECOND] as u32, list(FIRST) as u64);
                        let set = get!(self.cudnnSetFilterNdDescriptor)?;
                        went(set(made.handle, kind, format, count, sizes))?;
                    }
                    Ok(made)
                }
                CONVOLUTION => {
                    let create = get!(self.cudnnCreateConvolutionDescriptor)?;
                    let destroy = self.dnn().cudnnDestroyConvolutionDescriptor;
                    let made = Made::new(|to| create(to), destroy)?;
                    if said(SELF) {
                        let [padding, strides, dilation] =
                            [FIRST, SECOND, THIRD].map(|at| list(at) as u64);
                        let mode = numbers[MODE] as u32;
                        let set = get!(self.cudnnSetConvolutionNdDescriptor)?;
                        went(set(
                            made.handle,
                            count,
                            padding,
                            strides,
                            dilation,
                            mode,
                            kind,
                        ))?;
                    }
                    if said(GROUPS) {
                        let set = get!(self.cudnnSetConvolutionGroupCount)?;
                        went(set(made.handle, numbers[GROUP_COUNT]))?;
                    }
                    if said(MATH) {
                        let set = get!(self.cudnnSetConvolutionMathType)?;
                        went(set(made.handle, numbers[MATH_TYPE] as u32))?;
                    }
                    Ok(made)
                }
                _ => {
                    let create = get!(self.cudnnCreateActivationDescriptor)?;
                    let destroy = self.dnn().cudnnDestroyActivationDescriptor;
                    let made = Made::new(|to| create(to), destroy)?;
                    if said(SELF) {
                        let [mode, no_number] = [0, 1].map(|at| numbers[at] as u32);
                        let [low, high] = [2, 3].map(|at| u64::from(numbers[at] as u32));
                        let set = get!(self.cudnnSetActivationDescriptor)?;
                        let coefficient = f64::from_bits(low | high << 32);
                        went(set(made.handle, mode, no_number, coefficient))?;
                    }
                    Ok(made)
                }
            }
        }
    }

    /// Reads what the library made of a tensor.
    unsafe fn described(&self, tensor: u64) -> Result<Description, i32> {
        use described::*;
        let mut told = Description::new(TENSOR);
        told.said = SELF;
        let at = |place: usize, told: &mut Description| told.numbers[place..].as_mut_ptr() as u64;
        let places = [TYPE, COUNT, FIRST, SECOND].map(|place| at(place, &mut told));
        let [kind, count, sizes, strides] = places;
        // SAFETY: room for as many dimensions as are asked for.
        went(unsafe {
            get!(self.cudnnGetTensorNdDescriptor)?(
                tensor,
                DIMENSIONS as i32,
                kind,
                count,
                sizes,
                strides,
            )
        })?;
        Ok(told)
    }

    /// Runs a plan with the addresses in `words`, by the numbers in `ids`.
    unsafe fn execute(
        &self,
        handle: u64,
        plan: u64,
        ids: &[u64],
        words: &[u64],
        workspace: u64,
    ) -> Result<(), i32> {
        /// `CUDNN_BACKEND_VARIANT_PACK_DESCRIPTOR`, and its attributes.
        const PACK: u32 = 16;
        const IDS: u32 = 1000;
        const POINTERS: u32 = 1001;
        const WORKSPACE: u32 = 1003;
        /// `CUDNN_TYPE_INT64`.
        const NUMBERS: u32 = 3;
        let create = get!(self.cudnnBackendCreateDescriptor)?;
        let set = get!(self.cudnnBackendSetAttribute)?;
        let finalize = get!(self.cudnnBackendFinalize)?;
        let execute = get!(self.cudnnBackendExecute)?;
        let destroy = self.dnn().cudnnBackendDestroyDescriptor;
        // SAFETY: lists that are here until the end, and a descriptor of this function's.
        unsafe {
            let pack = Made::new(|to| create(PACK, to as *mut u8), destroy)?;
            let count = ids.len() as i64;
            let set = |attribute, kind, count, values: *const u64| {
                went(set(pack.handle, attribute, kind, count, values as u64))
            };
            set(POINTERS, OF_POINTER, count, words.as_ptr())?;
            set(IDS, NUMBERS, count, ids.as_ptr())?;
            set(WORKSPACE, OF_POINTER, 1, &workspace)?;
            went(finalize(pack.handle))?;
            went(execute(handle, plan, pack.handle))
        }
    }

    /// Whether elements of an attribute are what the program may name, `count` of them.
    fn may_name(&self, kind: u32, values: &Pointed) -> bool {
        let of = match kind {
            OF_HANDLE => Kind::cudnnHandle,
            OF_DESCRIPTOR => Kind::cudnnBackendDescriptor,
            _ => return true,
        };
        let mut words = values.words();
        words.all(|word| self.has(of, word))
    }
}

/// Whether there are as many bytes as elements are said.
fn fits(kind: u32, count: i64, size: usize) -> bool {
    let count = usize::try_from(count).ok();
    let all = count
        .zip(size_of_kind(kind))
        .and_then(|(n, each)| n.checked_mul(each));
    all == Some(size)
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
    macro_rules! function {
        ($state:ident.$name:ident) => {
            match get!($state.$name) {
                Ok(function) => function,
                Err(error) => return error,
            }
        };
    }

    pub unsafe fn set_attribute(
        state: &mut State,
        descriptor: u64,
        attribute: u32,
        kind: u32,
        count: i64,
        values: &mut Pointed,
        size: usize,
    ) -> i32 {
        if !fits(kind, count, size) || !state.may_name(kind, values) {
            return BAD_PARAM;
        }
        if count > 0 && values.bytes().is_none() {
            return NULL_POINTER;
        }
        let set = function!(state.cudnnBackendSetAttribute);
        let values = values.as_ptr::<u8>() as u64;
        set(descriptor, attribute, kind, count, values)
    }

    pub unsafe fn get_attribute(
        state: &mut State,
        descriptor: u64,
        attribute: u32,
        kind: u32,
        requested: i64,
        count: &mut Pointed,
        values: &mut Pointed,
        size: usize,
    ) -> i32 {
        // Descriptors that are asked for are the program's, which the library fills in.
        if !fits(kind, requested, size) || !state.may_name(kind, values) {
            return BAD_PARAM;
        }
        if requested > 0 && values.bytes().is_none() {
            return NULL_POINTER;
        }
        let get = function!(state.cudnnBackendGetAttribute);
        let (count, at) = (count.as_ptr::<u8>() as u64, values.as_ptr::<u8>() as u64);
        let result = get(descriptor, attribute, kind, requested, count, at);
        if result == 0 && kind == OF_DESCRIPTOR {
            for word in values.words() {
                state.made(Kind::cudnnBackendDescriptor, word, &[]);
            }
        }
        result
    }

    pub unsafe fn execute(
        state: &mut State,
        handle: u64,
        plan: u64,
        ids: &mut Pointed,
        words: &mut Pointed,
        is_own: &mut Pointed,
        _count: usize,
        workspace: u64,
    ) -> i32 {
        let ids: Vec<u64> = ids.words().collect();
        // The program's own numbers lie here until the library has them.
        let numbers: Vec<u64> = words.words().collect();
        let is_own = is_own.bytes().unwrap_or_default();
        let at = |(number, &is_own): (&u64, &u8)| match is_own {
            0 => *number,
            _ => std::ptr::from_ref(number) as u64,
        };
        let words: Vec<u64> = numbers.iter().zip(is_own).map(at).collect();
        match state.execute(handle, plan, &ids, &words, workspace) {
            Ok(()) => 0,
            Err(error) => error,
        }
    }

    pub unsafe fn weight_params(
        state: &mut State,
        handle: u64,
        rnn: u64,
        layer: i32,
        size: usize,
        space: u64,
        linear: i32,
        matrix: &mut Pointed,
        matrix_at: &mut Pointed,
        bias: &mut Pointed,
        bias_at: &mut Pointed,
    ) -> i32 {
        let ask = function!(state.cudnnGetRNNWeightParams);
        let tensor = Description::new(described::TENSOR);
        let of_state = &*state;
        let mut run = || -> Result<[Description; 2], i32> {
            let made = [of_state.make(&tensor)?, of_state.make(&tensor)?];
            went(ask(
                handle,
                rnn,
                layer,
                size,
                space,
                linear,
                made[0].handle,
                matrix_at.as_ptr::<u8>() as u64,
                made[1].handle,
                bias_at.as_ptr::<u8>() as u64,
            ))?;
            Ok([
                of_state.described(made[0].handle)?,
                of_state.described(made[1].handle)?,
            ])
        };
        let told = match run() {
            Ok(told) => told,
            Err(error) => return error,
        };
        for (to, told) in [matrix, bias].into_iter().zip(told) {
            if let Some(to) = to.bytes_mut() {
                to.copy_from_slice(&told.to_bytes());
            }
        }
        0
    }

    pub unsafe fn ctc_loss(
        state: &mut State,
        handle: u64,
        of_probs: u64,
        probs: u64,
        labels: &mut Pointed,
        label_lengths: &mut Pointed,
        input_lengths: &mut Pointed,
        _many: usize,
        _batch: usize,
        costs: u64,
        of_gradients: u64,
        gradients: u64,
        algorithm: u32,
        loss: u64,
        workspace: u64,
        size: usize,
    ) -> i32 {
        function!(state.cudnnCTCLoss)(
            handle,
            of_probs,
            probs,
            labels.as_ptr::<u8>() as u64,
            label_lengths.as_ptr::<u8>() as u64,
            input_lengths.as_ptr::<u8>() as u64,
            costs,
            of_gradients,
            gradients,
            algorithm,
            loss,
            workspace,
            size,
        )
    }

    pub unsafe fn ctc_loss_size(
        state: &mut State,
        handle: u64,
        of_probs: u64,
        of_gradients: u64,
        labels: &mut Pointed,
        label_lengths: &mut Pointed,
        input_lengths: &mut Pointed,
        _many: usize,
        _batch: usize,
        algorithm: u32,
        loss: u64,
        size: &mut Pointed,
    ) -> i32 {
        function!(state.cudnnGetCTCLossWorkspaceSize)(
            handle,
            of_probs,
            of_gradients,
            labels.as_ptr::<u8>() as u64,
            label_lengths.as_ptr::<u8>() as u64,
            input_lengths.as_ptr::<u8>() as u64,
            algorithm,
            loss,
            size.as_ptr::<u8>() as u64,
        )
    }

    pub unsafe fn cudart_version(state: &mut State, version: &mut Pointed) -> i32 {
        let ask = function!(state.cudnnGetCudartVersion);
        let made_with = ask() as u64;
        if let Some(version) = version.bytes_mut() {
            put_word(version, 0, made_with);
        }
        0
    }

    pub unsafe fn last_error(state: &mut State, said: &mut Pointed, room: usize) -> i32 {
        let ask = function!(state.cudnnGetLastErrorString);
        if said.bytes().is_some_and(|said| !said.is_empty()) {
            ask(said.as_ptr::<u8>() as u64, room);
        }
        0
    }
}

/// None of the library's structures is looked into here.
pub(super) mod checks {}
