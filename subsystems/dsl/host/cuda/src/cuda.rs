//! The CUDA driver API of the host's driver, for one program of the guest.
//!
//! Most calls are made from their definition (`calls`, in the generated file). This module has
//! what they stand on: which handles, which of the device's memory and which lent memory a call
//! may name ([`State`]), what is looked into inside a description ([`checks`]), and the calls
//! that are more than one of the library's (`own`).

use crate::handles::Handles;
use crate::serve::Library;
use crate::{half_at, put_word, word_at, Bytes, Memory, Opened, Program, WHOLE};
use dsl_cuda_calls::generate::EACH;
use dsl_cuda_calls::wire::{Malformed, Pointed, Reader, Writer};
use dsl_cuda_calls::{Family, Shared, COMING, LATER, LOOK, NONE, PACKAGES};
use dsl_cuda_calls::{OF_BLAS, OF_DNN, OF_FFT, OF_LINKER, OF_RUNTIME, OF_SOLVER, OF_SPARSE};
use std::alloc::{alloc, dealloc, Layout};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::ffi::CStr;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};

/// What the definition of the calls makes.
#[allow(
    non_snake_case,
    non_camel_case_types,
    unused_variables,
    unused_mut,
    dead_code,
    clippy::all
)]
mod calls {
    use super::*;
    include!(concat!(env!("OUT_DIR"), "/cuda.rs"));
}

use calls::{name, HANDLE, INVALID, UNSUPPORTED};
pub use calls::{Api, Kind, HASH};

#[path = "blas.rs"]
mod blas;
#[path = "dnn.rs"]
mod dnn;
#[path = "math.rs"]
mod math;
#[path = "runtime.rs"]
mod runtime;

use math::{fft, solver, sparse};

/// A library that stands on the driver's, once the program asked for it.
#[derive(Default)]
struct Joined<A> {
    api: OnceLock<A>,
    none: A,
}

impl<A> Joined<A> {
    /// Its functions: none before the program asked for it.
    fn api(&self) -> &A {
        self.api.get().unwrap_or(&self.none)
    }

    fn is_open(&self) -> bool {
        self.api.get().is_some()
    }

    fn open(&self, api: A) {
        let _ = self.api.set(api);
    }
}

/// `CUresult`, those this code says or looks for.
const OUT_OF_MEMORY: i32 = 2;
const CONTEXT_DESTROYED: i32 = 709;
const OPERATING_SYSTEM: i32 = 304;

/// What all threads of a program share.
pub struct Process {
    api: Api,
    program: Arc<dyn Program>,
    handles: Handles<Kind>,
    /// Memory the program lent, by its address there, with where it is here.
    loans: Mutex<BTreeMap<u64, Vec<Loan>>>,
    linkers: Mutex<BTreeMap<u64, Linker>>,
    /// Descriptions of parts of a device that the library made and nobody may change.
    resources: Mutex<BTreeSet<Vec<u8>>>,
    /// The program's functions that a graph calls, by number. They stay, as graphs do.
    nodes: Mutex<BTreeMap<u64, &'static Function>>,
    said: Mutex<BTreeSet<String>>,
    proof: Mutex<Proof>,
    names: Mutex<Names>,
    runtime: runtime::Runtime,
    blas: Joined<blas::Api>,
    dnn: Joined<dnn::Api>,
    fft: Joined<fft::Api>,
    sparse: Joined<sparse::Api>,
    solver: Joined<solver::Api>,
    /// Its functions are called by the other libraries alone.
    linker: Joined<()>,
}

/// What the program shared, by what it is and its address or handle: the context it was in, and
/// the name others find it by. It goes with the memory or the event, so that a name never leads to
/// what came to its place.
type Names = BTreeMap<(u32, u64), (u64, [u8; dsl_cuda_calls::HANDLE])>;

/// What became of the driver's proof to a program's CUDA runtime that it is NVIDIA's.
///
/// The runtime looks at the proof in the program itself and tells nobody what it makes of it. A
/// runtime that refuses it makes no context, so what comes after the proof tells the two apart.
#[derive(Default)]
struct Proof {
    /// The program asked for it.
    given: bool,
    /// What came of it is said.
    told: bool,
}

impl Proof {
    /// After a call `name` whose first argument is `first`. A line for the log, if it tells
    /// something.
    fn after(&mut self, name: &str, first: u32, result: i32) -> Option<String> {
        if name == "integrity" {
            let line = format!(
                "a program's CUDA runtime asked the driver to prove that it is NVIDIA's \
                 (version {first}): the driver answered {result}"
            );
            return (!std::mem::replace(&mut self.given, true)).then_some(line);
        }
        let context = name == "context_create"
            || name.starts_with("cuDevicePrimaryCtxRetain")
            || name.starts_with("cuCtxCreate");
        if !(context && result == 0 && self.given) || std::mem::replace(&mut self.told, true) {
            return None;
        }
        Some("the program has a context after the proof: its CUDA runtime took it".into())
    }

    /// The program is gone, or uses the GPU no more.
    fn end(&mut self) -> Option<String> {
        if !self.given || std::mem::replace(&mut self.told, true) {
            return None;
        }
        let line = "the program ended and made no context after the proof: its CUDA runtime \
                    refused it, or the program only asked about the device";
        Some(line.into())
    }
}

struct Loan {
    memory: Arc<dyn Memory>,
    registered: bool,
}

/// A part of a lent file that is being read.
struct Piece {
    /// The number of the room it goes to.
    place: usize,
    at: u64,
    len: u64,
}

/// Memory that a file is read into and the device copies from, for as long as one copy takes.
struct Room {
    process: Arc<Process>,
    at: *mut u8,
    layout: Layout,
    /// How far the device is with the last copy from it.
    event: u64,
}

impl Room {
    fn new(process: &Arc<Process>, len: usize) -> Option<Self> {
        /// `CU_EVENT_DISABLE_TIMING`.
        const NO_TIMING: u32 = 2;
        let register = process.api.cuMemHostRegister_v2?;
        let unregister = process.api.cuMemHostUnregister?;
        let create = process.api.cuEventCreate?;
        process.api.cuEventDestroy_v2?;
        let layout = Layout::from_size_align(len, WHOLE)
            .ok()
            .filter(|_| len > 0)?;
        // SAFETY: some bytes, and memory of this function's that the driver is told of as it is.
        unsafe {
            let at = alloc(layout);
            if at.is_null() {
                return None;
            }
            let mut event = 0u64;
            if register(at as u64, len, 0) != 0 {
                dealloc(at, layout);
                return None;
            }
            if create((&raw mut event).cast(), NO_TIMING) != 0 {
                unregister(at as u64);
                dealloc(at, layout);
                return None;
            }
            Some(Self {
                process: Arc::clone(process),
                at,
                layout,
                event,
            })
        }
    }
}

impl Drop for Room {
    fn drop(&mut self) {
        let api = &self.process.api;
        // SAFETY: this value's own memory and event.
        unsafe {
            // An error says that the device does nothing any more.
            if let Some(reach) = api.cuEventSynchronize {
                reach(self.event);
            }
            let mut free = true;
            if let Some(unregister) = api.cuMemHostUnregister {
                free = unregister(self.at as u64) == 0;
            }
            if let Some(destroy) = api.cuEventDestroy_v2 {
                destroy(self.event);
            }
            // Memory that the driver does not let go of stays, for the device may still read it.
            if free {
                dealloc(self.at, self.layout);
            }
        }
    }
}

/// Room that a function wants on the host for one call.
struct Beside(Option<Vec<u128>>);

impl Beside {
    /// As many bytes, or none for a program that gave none. None at all when there is not so much.
    fn new(given: bool, len: usize) -> Option<Self> {
        if !given {
            return Some(Self(None));
        }
        let mut room = Vec::new();
        room.try_reserve_exact(len.div_ceil(16).max(1)).ok()?;
        Some(Self(Some(room)))
    }

    fn as_ptr<T>(&mut self) -> *mut T {
        let at = self.0.as_mut().map(|room| room.as_mut_ptr().cast());
        at.unwrap_or(std::ptr::null_mut())
    }
}

/// What a linker writes to and reads from while it is there.
struct Linker {
    /// The options and their values, whose addresses the library keeps.
    _options: Vec<u32>,
    _values: Vec<u64>,
    logs: [Vec<u8>; 2],
    /// What it made: where the library has it, and how long it is.
    image: Option<(u64, usize)>,
}

/// A function of the program's, as the library gets it: a number to ask for it with.
struct Function {
    program: Arc<dyn Program>,
    id: u64,
}

fn locked<T>(what: &Mutex<T>) -> MutexGuard<'_, T> {
    what.lock().unwrap_or_else(|held| held.into_inner())
}

impl Process {
    /// # Safety
    ///
    /// The functions are what their names say.
    pub unsafe fn new(api: Api, program: Arc<dyn Program>) -> Arc<Self> {
        Arc::new(Self {
            api,
            program,
            handles: Handles::default(),
            loans: Mutex::new(BTreeMap::new()),
            linkers: Mutex::new(BTreeMap::new()),
            resources: Mutex::new(BTreeSet::new()),
            nodes: Mutex::new(BTreeMap::new()),
            said: Mutex::new(BTreeSet::new()),
            proof: Mutex::default(),
            names: Mutex::default(),
            runtime: runtime::Runtime::default(),
            blas: Joined::default(),
            dnn: Joined::default(),
            fft: Joined::default(),
            sparse: Joined::default(),
            solver: Joined::default(),
            linker: Joined::default(),
        })
    }

    /// The program is gone, or uses the GPU no more.
    pub fn over(&self) {
        let line = locked(&self.proof).end();
        if let Some(line) = line {
            self.program.say(&line);
        }
    }

    /// What `gone` says of something shared is not there any more.
    fn unshare(&self, gone: impl Fn((u32, u64), u64) -> bool) {
        locked(&self.names).retain(|&of, (context, name)| {
            let gone = gone(of, *context);
            if gone {
                self.program.unshare(name);
            }
            !gone
        });
    }

    /// After a call that went well, whose first argument is `first`.
    fn ended(&self, call: &str, first: u64) {
        if locked(&self.names).is_empty() {
            return;
        }
        let what = match call {
            "cuMemFree_v2" | "cuMemFree" => Shared::Memory,
            "cuEventDestroy_v2" | "cuEventDestroy" => Shared::Event,
            "cuCtxDestroy_v2" | "cuCtxDestroy" => {
                return self.unshare(|_, context| context == first);
            }
            _ => return,
        };
        self.unshare(|of, _| of == (what as u32, first));
    }

    fn say_once(&self, name: &str) {
        if locked(&self.said).insert(name.to_owned()) {
            let line = format!("the host's CUDA has no {name}, which a program asked for");
            self.program.say(&line);
        }
    }
}

/// What a thread's calls are done with.
pub struct State {
    process: Arc<Process>,
    api: Arc<ApiOf>,
    /// How far some streams were, by the numbers the thread gave.
    marks: BTreeMap<u32, Mark>,
}

/// The process, seen as its functions.
struct ApiOf(Arc<Process>);

impl std::ops::Deref for ApiOf {
    type Target = Api;

    fn deref(&self) -> &Api {
        &self.0.api
    }
}

#[derive(Clone, Copy)]
struct Mark {
    event: u64,
    context: u64,
}

impl Library for State {
    fn run(&mut self, call: u32, from: &mut Reader<'_>, to: &mut Writer) -> Result<i32, Malformed> {
        /// Those after which the context of a device may be gone.
        const LAST: [&str; 3] = [
            "cuDevicePrimaryCtxRelease",
            "cuDevicePrimaryCtxReset",
            "cuCtxDetach",
        ];
        let device = half_at(from.rest(), 0) as i32;
        let first = word_at(from.rest(), 0);
        // SAFETY: the library's functions are what their names say, as who loaded it said.
        let result = unsafe {
            match call / EACH {
                0 => calls::run(self, call, from, to),
                1 => runtime::calls::run(self, call, from, to),
                2 => blas::calls::run(self, call, from, to),
                3 => dnn::calls::run(self, call, from, to),
                4 => fft::run(self, call, from, to),
                5 => sparse::run(self, call, from, to),
                6 => solver::run(self, call, from, to),
                _ => Err(Malformed),
            }
        }?;
        let line = locked(&self.process.proof).after(called(call), device as u32, result);
        if let Some(line) = line {
            self.process.program.say(&line);
        }
        if result == 0 {
            self.process.ended(called(call), first);
        }
        if result == 0 && LAST.iter().any(|last| called(call).starts_with(last)) {
            self.context_may_be_gone(device);
        }
        Ok(result)
    }

    /// The driver prints what kernels printed when a thread waits for them.
    fn prints(&self, call: u32) -> bool {
        const WAITS: [&str; 6] = [
            "Synchronize",
            "Memcpy",
            "Destroy",
            "Reset",
            "Release",
            "Unload",
        ];
        let name = called(call);
        name == "reach" || WAITS.iter().any(|waits| name.contains(waits))
    }
}

/// The name of a call of any of the libraries.
fn called(call: u32) -> &'static str {
    match call / EACH {
        0 => name(call),
        1 => runtime::calls::name(call),
        2 => blas::calls::name(call),
        3 => dnn::calls::name(call),
        4 => fft::name(call),
        5 => sparse::name(call),
        _ => solver::name(call),
    }
}

/// Whether a handle of one kind ends with one of another that it was asked of.
fn belongs(child: Kind, parent: Kind) -> bool {
    use Kind::*;
    matches!(
        (child, parent),
        (CUfunction | CUtexref | CUsurfref, CUmodule)
            | (CUkernel | CUmodule, CUlibrary)
            | (CUfunction, CUkernel)
            | (CUgraphNode, CUgraph)
            | (CUarray, CUmipmappedArray)
            | (CUcontext | CUstream, CUgreenCtx)
    )
}

/// Whether a handle of the kind ends with the context it was made in.
fn of_context(kind: Kind) -> bool {
    use Kind::*;
    matches!(
        kind,
        CUstream | CUevent | CUmodule | CUtexref | CUarray | CUmipmappedArray
    )
}

impl State {
    pub fn new(process: &Arc<Process>) -> Self {
        Self {
            process: Arc::clone(process),
            api: Arc::new(ApiOf(Arc::clone(process))),
            marks: BTreeMap::new(),
        }
    }

    fn context_may_be_gone(&self, device: i32) {
        let (Some(state), Some(retain), Some(release)) = (
            self.api.cuDevicePrimaryCtxGetState,
            self.api.cuDevicePrimaryCtxRetain,
            self.api.cuDevicePrimaryCtxRelease_v2,
        ) else {
            return;
        };
        let (mut flags, mut active, mut context) = (0u32, 1i32, 0u64);
        // SAFETY: words to write.
        unsafe {
            if state(device, (&raw mut flags).cast(), (&raw mut active).cast()) != 0 || active != 0
            {
                return;
            }
            // Its handle is the same whether it is there or not.
            if retain((&raw mut context).cast(), device) == 0 {
                release(device);
                self.process.handles.empty(Kind::CUcontext, context);
                self.process.unshare(|_, of| of == context);
            }
        }
    }

    fn unsupported(&self, name: &str) -> i32 {
        self.process.say_once(name);
        UNSUPPORTED
    }

    /// 0 is no handle to the library, which says itself whether that will do.
    fn has(&self, kind: Kind, handle: u64) -> bool {
        handle == 0
            || kind.always().contains(&handle)
            || self.process.handles.has(kind, handle)
            // A kernel is taken where a function is.
            || (kind == Kind::CUfunction && self.process.handles.has(Kind::CUkernel, handle))
    }

    fn made(&self, kind: Kind, handle: u64, asked_of: &[(Kind, u64)]) {
        let mut parent = asked_of
            .iter()
            .copied()
            .find(|&(parent, of)| of != 0 && belongs(kind, parent));
        if parent.is_none() && of_context(kind) {
            parent = self.current().map(|context| (Kind::CUcontext, context));
        }
        self.process.handles.add(kind, handle, parent);
    }

    fn dropped(&self, kind: Kind, handle: u64) {
        self.process.handles.remove(kind, handle);
        if kind == Kind::CUlinkState {
            locked(&self.process.linkers).remove(&handle);
        }
    }

    /// The library gave a description that it takes back only as it is.
    fn gave(&self, what: &str, bytes: &[u8]) {
        if what == "CUdevResource" {
            locked(&self.process.resources).insert(bytes.to_vec());
        }
    }

    fn current(&self) -> Option<u64> {
        let mut context = 0u64;
        // SAFETY: a word to write.
        let result = unsafe { (self.api.cuCtxGetCurrent?)((&raw mut context).cast()) };
        (result == 0 && context != 0).then_some(context)
    }

    /// Whether the device has memory at an address, or memory the program lent.
    fn device(&self, address: u64) -> bool {
        /// `CU_POINTER_ATTRIBUTE_MEMORY_TYPE`, and the device's.
        const MEMORY_TYPE: u32 = 2;
        const DEVICE: u32 = 2;
        let mut kind = 0u32;
        // SAFETY: a word to write.
        self.api.cuPointerGetAttribute.is_some_and(|ask| unsafe {
            ask((&raw mut kind) as u64, MEMORY_TYPE, address) == 0 && kind == DEVICE
        }) || self.lent(address, 1)
    }

    /// Whether the program lent all of this, by where it is here.
    fn lent(&self, address: u64, len: u64) -> bool {
        let Some(end) = address.checked_add(len) else {
            return false;
        };
        let has = |loan: &Loan| {
            loan.memory.at() <= address && end <= loan.memory.at() + loan.memory.len()
        };
        locked(&self.process.loans).values().flatten().any(has)
    }

    /// Whether the program's function of a stream is only written down for later.
    unsafe fn capturing(&self, stream: u64, own: bool) -> bool {
        let ask = if own {
            self.api.cuStreamIsCapturing_ptsz
        } else {
            self.api.cuStreamIsCapturing
        };
        let mut status = 0u32;
        // SAFETY: a stream that was checked, and a word to write.
        ask.is_some_and(|ask| unsafe { ask(stream, (&raw mut status).cast()) == 0 && status != 0 })
    }

    /// A function of the program's that stays.
    fn node(&self, id: u64) -> u64 {
        let mut nodes = locked(&self.process.nodes);
        let node = nodes.entry(id).or_insert_with(|| {
            Box::leak(Box::new(Function {
                program: Arc::clone(&self.process.program),
                id,
            }))
        });
        std::ptr::from_ref(*node) as u64
    }

    /// One that is called once.
    fn once(&self, id: u64) -> *mut Function {
        Box::into_raw(Box::new(Function {
            program: Arc::clone(&self.process.program),
            id,
        }))
    }

    /// Where a kernel's arguments lie, as pairs of a place and a size.
    unsafe fn layout(&self, f: u64) -> Result<Vec<u32>, i32> {
        let kernel = self.process.handles.has(Kind::CUkernel, f);
        let ask = if kernel {
            self.api.cuKernelGetParamInfo
        } else {
            self.api.cuFuncGetParamInfo
        };
        let Some(ask) = ask else {
            return Err(self.unsupported("cuFuncGetParamInfo"));
        };
        let mut places = Vec::new();
        for index in 0.. {
            let (mut place, mut size) = (0usize, 0usize);
            // SAFETY: a function that was checked, and words to write.
            let result = unsafe { ask(f, index, (&raw mut place).cast(), (&raw mut size).cast()) };
            match result {
                0 => places.extend([place as u32, size as u32]),
                // There are no more.
                INVALID => break,
                error => return Err(error),
            }
        }
        Ok(places)
    }

    /// Puts this process's own into a node's description where the guest's means nothing.
    unsafe fn node_params(
        &self,
        params: &mut [u8],
        extra: &[u64; 5],
        operations: (u64, usize),
        access: (u64, usize),
    ) -> Result<(), i32> {
        /// Where the words of a kind of node begin.
        const FIRST: usize = 16;
        let word = |params: &[u8], at: usize| word_at(params, FIRST + 8 * at);
        let handle = |kind: Kind, handle: u64| match self.has(kind, handle) {
            true => Ok(()),
            false => Err(HANDLE),
        };
        match half_at(params, 0) {
            // A kernel: the function, the shape, the arguments, a kernel instead of the function,
            // and a context.
            0 => {
                handle(Kind::CUfunction, word(params, 0))?;
                handle(Kind::CUkernel, word(params, 7))?;
                handle(Kind::CUcontext, word(params, 8))?;
                put_word(params, FIRST + 8 * 5, 0);
                put_word(params, FIRST + 8 * 6, extra.as_ptr() as u64);
            }
            // A copy: flags, a context, and the copy.
            1 => {
                handle(Kind::CUcontext, word(params, 1))?;
                checks::CUDA_MEMCPY3D(self, &mut params[FIRST + 16..FIRST + 16 + 200])?;
            }
            // Memory set to a value, whose last word is the context.
            2 => handle(Kind::CUcontext, word(params, 5))?,
            // A function of the program's.
            3 => {
                let id = word(params, 0);
                put_word(params, FIRST, run_node as *const () as u64);
                put_word(params, FIRST + 8, self.node(id));
            }
            4 => handle(Kind::CUgraph, word(params, 0))?,
            5 => {}
            6 | 7 => handle(Kind::CUevent, word(params, 0))?,
            // Memory: a pool's properties, whose third word is an address, and who has access.
            10 => {
                if word(params, 2) != 0 {
                    return Err(UNSUPPORTED);
                }
                put_word(params, FIRST + 8 * 11, access.0);
                put_word(params, FIRST + 8 * 12, access.1 as u64);
            }
            11 => {}
            12 => {
                handle(Kind::CUcontext, word(params, 0))?;
                put_word(params, FIRST + 8, operations.1 as u64);
                put_word(params, FIRST + 16, operations.0);
            }
            13 => {
                put_word(params, FIRST + 16, 0);
                handle(Kind::CUcontext, word(params, 3))?;
            }
            _ => return Err(UNSUPPORTED),
        }
        Ok(())
    }
}

impl Drop for State {
    fn drop(&mut self) {
        if let Some(destroy) = self.api.cuEventDestroy_v2 {
            for mark in self.marks.values() {
                // One whose context is gone went with it.
                if self.has(Kind::CUevent, mark.event) {
                    self.process.handles.remove(Kind::CUevent, mark.event);
                    // SAFETY: an event of this state's own.
                    unsafe { destroy(mark.event) };
                }
            }
        }
    }
}

unsafe extern "C" fn run_node(function: u64) {
    // SAFETY: what `State::node` gave, which stays.
    let function = unsafe { &*(function as *const Function) };
    function.program.ask(function.id, [0; 2]);
}

unsafe extern "C" fn run_once(function: u64) {
    // SAFETY: what `State::once` gave, and the library calls it once.
    let function = unsafe { Box::from_raw(function as *mut Function) };
    function.program.ask(function.id, [0; 2]);
}

unsafe extern "C" fn run_for_stream(_stream: u64, status: i32, function: u64) {
    // SAFETY: as for `run_once`.
    let function = unsafe { Box::from_raw(function as *mut Function) };
    function
        .program
        .ask(function.id, [u64::from(status as u32), 0]);
}

thread_local! {
    /// The function that says how much shared memory a block needs, which the library calls
    /// without saying for whom.
    static SHARED: std::cell::RefCell<Option<(Arc<dyn Program>, u64)>> =
        const { std::cell::RefCell::new(None) };
}

unsafe extern "C" fn shared_of(block: i32) -> usize {
    SHARED.with_borrow(|asked| match asked {
        Some((program, id)) => program.ask(*id, [u64::from(block as u32), 0]) as usize,
        None => 0,
    })
}

/// What is looked into in a description before the library reads it: addresses of the program's
/// memory have to be lent, and handles have to be there.
#[allow(non_snake_case)]
mod checks {
    use super::*;

    /// Memory that a program wants to give away as a file is, to this driver, memory that a handle
    /// of the host's may lead to.
    pub fn CUmemAllocationProp(_state: &State, one: &mut [u8]) -> Result<(), i32> {
        /// `CU_MEM_HANDLE_TYPE_POSIX_FILE_DESCRIPTOR` and `CU_MEM_HANDLE_TYPE_WIN32`.
        const FILE: u32 = 1;
        const HANDLE: u32 = 2;
        /// The attributes of an object that has no name and is for this user: their length alone.
        static PLAIN: [u64; 6] = [48, 0, 0, 0, 0, 0];
        match half_at(one, 4) {
            0 => Ok(()),
            FILE => {
                one[4..8].copy_from_slice(&HANDLE.to_le_bytes());
                put_word(one, 16, PLAIN.as_ptr() as u64);
                Ok(())
            }
            _ => Err(UNSUPPORTED),
        }
    }

    /// `CUmemorytype`.
    const HOST: u32 = 1;
    const DEVICE: u32 = 2;
    const ARRAY: u32 = 3;
    const UNIFIED: u32 = 4;

    /// One side of a copy, by where its words are.
    struct Side {
        x: usize,
        y: usize,
        /// Where the layer and the height of one are, for a copy of three dimensions.
        depth: Option<(usize, usize)>,
        kind: usize,
        host: usize,
        device: usize,
        array: usize,
        pitch: usize,
    }

    /// How many bytes, rows and layers.
    type Shape = [u64; 3];

    fn side(state: &State, one: &[u8], side: &Side, shape: Shape) -> Result<(), i32> {
        let kind = half_at(one, side.kind);
        match kind {
            ARRAY => match state.has(Kind::CUarray, word_at(one, side.array)) {
                true => return Ok(()),
                false => return Err(HANDLE),
            },
            HOST | DEVICE | UNIFIED => {}
            _ => return Err(INVALID),
        }
        if shape.contains(&0) {
            return Ok(());
        }
        let base = word_at(one, if kind == HOST { side.host } else { side.device });
        let [width, rows, layers] = shape;
        let (x, y) = (word_at(one, side.x), word_at(one, side.y));
        let (z, height) = match side.depth {
            Some((z, height)) => (word_at(one, z), word_at(one, height)),
            None => (0, 0),
        };
        // First and last byte, with the library's own meaning of a pitch and a height of 0.
        let span = || {
            let row = x.checked_add(width)?;
            let pitch = match word_at(one, side.pitch) {
                0 => row,
                pitch => pitch,
            };
            let height = match height {
                0 => y.checked_add(rows)?,
                height => height,
            };
            let layer = pitch.checked_mul(height)?;
            let first = (z.checked_mul(layer)?)
                .checked_add(y.checked_mul(pitch)?)?
                .checked_add(x)?;
            let more = ((layers - 1).checked_mul(layer)?)
                .checked_add((rows - 1).checked_mul(pitch)?)?
                .checked_add(width)?;
            Some((base.checked_add(first)?, more))
        };
        let (first, len) = span().ok_or(INVALID)?;
        // The library keeps to the device's memory by itself.
        if state.lent(first, len) || (kind != HOST && state.device(first)) {
            Ok(())
        } else {
            Err(INVALID)
        }
    }

    pub fn CUDA_MEMCPY2D(state: &State, one: &mut [u8]) -> Result<(), i32> {
        let shape = [word_at(one, 112), word_at(one, 120), 1];
        for first in [0, 56] {
            let place = Side {
                x: first,
                y: first + 8,
                depth: None,
                kind: first + 16,
                host: first + 24,
                device: first + 32,
                array: first + 40,
                pitch: first + 48,
            };
            side(state, one, &place, shape)?;
        }
        Ok(())
    }

    pub fn CUDA_MEMCPY3D(state: &State, one: &mut [u8]) -> Result<(), i32> {
        let shape = [word_at(one, 176), word_at(one, 184), word_at(one, 192)];
        for first in [0, 88] {
            let place = Side {
                x: first,
                y: first + 8,
                depth: Some((first + 16, first + 80)),
                kind: first + 32,
                host: first + 40,
                device: first + 48,
                array: first + 56,
                pitch: first + 72,
            };
            side(state, one, &place, shape)?;
        }
        Ok(())
    }

    /// The same places, and two contexts, which the definition of the calls has.
    pub fn CUDA_MEMCPY3D_PEER(state: &State, one: &mut [u8]) -> Result<(), i32> {
        CUDA_MEMCPY3D(state, one)
    }

    /// What a texture or a surface reads: an array, a chain of them, or memory.
    pub fn CUDA_RESOURCE_DESC(state: &State, one: &mut [u8]) -> Result<(), i32> {
        let known = match half_at(one, 0) {
            0 => state.has(Kind::CUarray, word_at(one, 8)),
            1 => state.has(Kind::CUmipmappedArray, word_at(one, 8)),
            2 | 3 => state.device(word_at(one, 8)),
            _ => return Err(INVALID),
        };
        if known {
            Ok(())
        } else {
            Err(HANDLE)
        }
    }

    pub fn CUarrayMapInfo(state: &State, one: &mut [u8]) -> Result<(), i32> {
        let resource = match half_at(one, 0) {
            0 => Kind::CUarray,
            1 => Kind::CUmipmappedArray,
            _ => return Err(INVALID),
        };
        let known = state.has(resource, word_at(one, 8))
            && state.has(Kind::CUmemGenericAllocationHandle, word_at(one, 64));
        if known {
            Ok(())
        } else {
            Err(HANDLE)
        }
    }

    /// Nobody but the library knows what is in one, so only what it made is taken.
    pub fn CUdevResource(state: &State, one: &mut [u8]) -> Result<(), i32> {
        if locked(&state.process.resources).contains(&*one) {
            Ok(())
        } else {
            Err(INVALID)
        }
    }

    /// The attributes of a launch, of which two name an event and one an address of the
    /// program's.
    pub fn CUlaunchAttribute(state: &State, one: &mut [u8]) -> Result<(), i32> {
        const EVENTS: [u32; 2] = [7, 12];
        const NODE: u32 = 13;
        match half_at(one, 0) {
            event if EVENTS.contains(&event) => {
                if state.has(Kind::CUevent, word_at(one, 8)) {
                    Ok(())
                } else {
                    Err(HANDLE)
                }
            }
            NODE => Err(state.unsupported("CU_LAUNCH_ATTRIBUTE_DEVICE_UPDATABLE_KERNEL_NODE")),
            _ => Ok(()),
        }
    }
}

/// Whether an image of code is as long as it says itself, so that the library, which is not told
/// how long it is, does not read behind it.
fn whole(image: &[u8]) -> bool {
    const FAT: u32 = 0xba55_ed50;
    const ELF: u32 = 0x464c_457f;
    let half = |at: usize| {
        let half = image.get(at..at + 2);
        half.map_or(0, |half| u64::from(half[0]) | u64::from(half[1]) << 8)
    };
    let inside =
        |from: u64, len: u64| (from.checked_add(len)).is_some_and(|end| end <= image.len() as u64);
    match half_at(image, 0) {
        FAT => image.len() >= 16 && inside(half(6), word_at(image, 8)),
        ELF => {
            if image.len() < 64 || image[4] != 2 {
                return false;
            }
            let (segments, sections) = (word_at(image, 32), word_at(image, 40));
            if !inside(segments, half(54) * half(56)) || !inside(sections, half(58) * half(60)) {
                return false;
            }
            (0..half(60)).all(|one| {
                let one = (sections + one * half(58)) as usize;
                // SHT_NOBITS has a size and no bytes.
                half_at(image, one + 4) == 8
                    || inside(word_at(image, one + 24), word_at(image, one + 32))
            })
        }
        _ => image.contains(&0),
    }
}

/// Copies a text of the library's, as long as there is room, and says how long it is.
unsafe fn copy_text(from: u64, room: &mut Pointed, size: &mut Pointed) {
    // SAFETY: a text the library gave, or null.
    let text = match from {
        0 => &[],
        from => unsafe { CStr::from_ptr(from as *const _) }.to_bytes(),
    };
    copy_bytes(text, room, size);
}

fn copy_bytes(from: &[u8], room: &mut Pointed, size: &mut Pointed) {
    if let Some(to) = room.bytes_mut() {
        let len = to.len().min(from.len());
        to[..len].copy_from_slice(&from[..len]);
    }
    set(size, from.len() as u64);
}

/// Writes a number that a pointer of the caller's points at.
fn set(to: &mut Pointed, number: u64) {
    if let Some(to) = to.bytes_mut() {
        let len = to.len().min(8);
        to[..len].copy_from_slice(&number.to_le_bytes()[..len]);
    }
}

/// The table of the library's that the name says.
unsafe fn table(state: &State, name: u128) -> Option<*const u64> {
    let (mut table, name) = (0u64, name.to_be_bytes());
    // SAFETY: a word to write, and a name of 16 bytes.
    let result =
        unsafe { (state.api.cuGetExportTable?)((&raw mut table) as u64, name.as_ptr() as u64) };
    (result == 0 && table != 0).then_some(table as *const u64)
}

/// The calls that are the host's side's own.
///
/// Their arguments came from the guest and are as long as they say. Handles and structures were
/// looked at where the definition names them as such.
#[allow(
    non_snake_case,
    clippy::too_many_arguments,
    clippy::missing_safety_doc,
    unsafe_op_in_unsafe_fn
)]
mod own {
    use super::*;

    /// Ends with the function's own error when the library has none of the name.
    macro_rules! get {
        ($state:ident.$name:ident) => {
            match $state.api.$name {
                Some(function) => function,
                None => return $state.unsupported(stringify!($name)),
            }
        };
        ($state:ident, $own:expr, $plain:ident, $per_thread:ident) => {
            if $own != 0 {
                get!($state.$per_thread)
            } else {
                get!($state.$plain)
            }
        };
    }

    pub unsafe fn offered(state: &mut State, bits: &mut Pointed, _size: usize) -> i32 {
        if let Some(bits) = bits.bytes_mut() {
            for number in dsl_cuda_calls::generate::FIRST as usize..bits.len() * 8 {
                let name = name(number as u32);
                // What the library has, and what is not a function of its own at all.
                if state.api.has(name) || !name.starts_with("cu") {
                    bits[number / 8] |= 1 << (number % 8);
                }
            }
        }
        0
    }

    pub unsafe fn text(
        state: &mut State,
        which: u32,
        of: u64,
        text: &mut Pointed,
        _room: usize,
        size: &mut Pointed,
    ) -> i32 {
        let mut found = 0u64;
        let to = (&raw mut found) as u64;
        let result = match which {
            0 => get!(state.cuGetErrorString)(of as i32, to),
            1 => get!(state.cuGetErrorName)(of as i32, to),
            2 if state.has(Kind::CUfunction, of) => get!(state.cuFuncGetName)(to, of),
            3 if state.has(Kind::CUkernel, of) => get!(state.cuKernelGetName)(to, of),
            _ => return HANDLE,
        };
        if result == 0 {
            copy_text(found, text, size);
        }
        result
    }

    pub unsafe fn borrow(
        state: &mut State,
        address: u64,
        size: u64,
        flags: u32,
        there: &mut Pointed,
        device: &mut Pointed,
    ) -> i32 {
        const MAP_ONLY: u32 = 0x100;
        let Some(memory) = state.process.program.lent(address, size) else {
            return OUT_OF_MEMORY;
        };
        let at = memory.at();
        let mut registered_at = at;
        let registered = flags & MAP_ONLY == 0;
        if registered {
            let register = get!(state.cuMemHostRegister_v2);
            let result = register(at, size as usize, flags);
            if result != 0 {
                return result;
            }
            if let Some(ask) = state.api.cuMemHostGetDevicePointer_v2 {
                let mut device = 0u64;
                if ask((&raw mut device) as u64, at, 0) == 0 {
                    registered_at = device;
                }
            }
        }
        locked(&state.process.loans)
            .entry(address)
            .or_default()
            .push(Loan { memory, registered });
        set(there, at);
        set(device, registered_at);
        0
    }

    pub unsafe fn give_back(state: &mut State, address: u64) -> i32 {
        let loan = {
            let mut loans = locked(&state.process.loans);
            let Some(these) = loans.get_mut(&address) else {
                return INVALID;
            };
            let registered = these.iter().rposition(|loan| loan.registered);
            let loan = registered.map(|at| these.remove(at));
            if these.is_empty() {
                loans.remove(&address);
            }
            loan
        };
        match loan {
            Some(loan) => {
                // The library waits for the copies that use it. The pages go back after that.
                let result = get!(state.cuMemHostUnregister)(loan.memory.at());
                drop(loan);
                result
            }
            None => INVALID,
        }
    }

    pub unsafe fn send_file(
        state: &mut State,
        address: u64,
        size: u64,
        to: u64,
        stream: u64,
        own: u32,
        sent: &mut Pointed,
    ) -> i32 {
        /// How much is read at once, and how often at a time.
        const ROOM: u64 = 8 << 20;
        const PIECES: u64 = 8;
        set(sent, 0);
        let copy = get!(state, own, cuMemcpyHtoDAsync_v2, cuMemcpyHtoDAsync_v2_ptsz);
        let record = get!(state, own, cuEventRecord, cuEventRecord_ptsz);
        let reach = get!(state.cuEventSynchronize);
        // Whatever is before the first byte in its page is read as well.
        let whole = size
            .saturating_add(WHOLE as u64)
            .next_multiple_of(WHOLE as u64);
        let room = whole.min(ROOM);
        let pieces = whole.div_ceil(room).min(PIECES) as usize;
        // They go after the file, which may still be read into them until it is gone.
        let mut rooms = Vec::with_capacity(pieces);
        let Some(mut file) = state.process.program.lent_file(address, size, pieces) else {
            return 0;
        };
        for _ in 0..pieces {
            match Room::new(&state.process, room as usize) {
                Some(room) => rooms.push(room),
                // With fewer it is slower, and with none the guest sends it all.
                None => break,
            }
        }
        // The pieces that are being read, in the order of the file.
        let mut under: VecDeque<Piece> = VecDeque::with_capacity(pieces);
        let mut next = 0;
        let mut free: VecDeque<usize> = (0..rooms.len()).collect();
        let (mut done, mut result) = (0, 0);
        loop {
            while next < size {
                let Some(place) = free.pop_front() else { break };
                result = reach(rooms[place].event);
                if result != 0 {
                    break;
                }
                let len = (room - file.before(next) as u64).min(size - next);
                // The device is done with the room, and nothing else has it.
                if file
                    .begin(place, next, rooms[place].at, room as usize)
                    .is_err()
                {
                    // What was begun before is still sent.
                    free.clear();
                    next = size;
                    break;
                }
                under.push_back(Piece {
                    place,
                    at: next,
                    len,
                });
                next += len;
            }
            let Some(piece) = under.pop_front().filter(|_| result == 0) else {
                break;
            };
            let Ok(got) = file.end(piece.place, piece.at) else {
                break;
            };
            let got = piece.len.min(got as u64);
            if got > 0 {
                let from = rooms[piece.place].at as u64 + file.before(piece.at) as u64;
                result = copy(to + piece.at, from, got as usize, stream);
                if result == 0 {
                    result = record(rooms[piece.place].event, stream);
                }
                if result != 0 {
                    break;
                }
            }
            done = piece.at + got;
            if got < piece.len {
                break;
            }
            free.push_back(piece.place);
        }
        drop(file);
        set(sent, done);
        result
    }

    pub unsafe fn mark(state: &mut State, number: u32, stream: u64, own: u32) -> i32 {
        /// `CU_EVENT_DISABLE_TIMING`.
        const NO_TIMING: u32 = 2;
        let Some(context) = state.current() else {
            return INVALID;
        };
        let had = state.marks.get(&number).copied();
        let had = had.filter(|mark| state.has(Kind::CUevent, mark.event));
        let event = match had {
            Some(mark) if mark.context == context => mark.event,
            had => {
                if let Some(mark) = had {
                    state.dropped(Kind::CUevent, mark.event);
                    get!(state.cuEventDestroy_v2)(mark.event);
                }
                let mut event = 0u64;
                let made = get!(state.cuEventCreate)((&raw mut event).cast(), NO_TIMING);
                if made != 0 {
                    return made;
                }
                state.made(Kind::CUevent, event, &[]);
                state.marks.insert(number, Mark { event, context });
                event
            }
        };
        get!(state, own, cuEventRecord, cuEventRecord_ptsz)(event, stream)
    }

    pub unsafe fn reach(state: &mut State, number: u32) -> i32 {
        let Some(mark) = state.marks.get(&number).copied() else {
            return 0;
        };
        if !state.has(Kind::CUevent, mark.event) {
            // With its context everything on the stream ended.
            return 0;
        }
        match get!(state.cuEventSynchronize)(mark.event) {
            CONTEXT_DESTROYED | HANDLE => {
                state.marks.remove(&number);
                0
            }
            result => result,
        }
    }

    /// The compiler's options with the places for its messages, for which there is room here.
    fn options(
        which: &mut Pointed,
        values: &mut Pointed,
        rooms: [(u64, usize); 2],
    ) -> [Vec<u64>; 2] {
        const PLACES: [u64; 2] = [3, 5];
        let halves = |bytes: Option<&[u8]>| {
            let halves = bytes.unwrap_or_default().chunks_exact(4);
            halves
                .map(|half| u64::from(half_at(half, 0)))
                .collect::<Vec<_>>()
        };
        let mut which = halves(which.bytes());
        let mut values = values.words().collect::<Vec<_>>();
        for (option, (at, size)) in PLACES.into_iter().zip(rooms) {
            if size > 0 {
                which.push(option);
                values.push(at);
            }
        }
        [which, values]
    }

    pub unsafe fn load(
        state: &mut State,
        library: u32,
        handle: &mut Pointed,
        image: &mut Pointed,
        _size: usize,
        given: &mut Pointed,
        values: &mut Pointed,
        _count: u32,
        info: &mut Pointed,
        info_size: usize,
        errors: &mut Pointed,
        errors_size: usize,
    ) -> i32 {
        const LIBRARY: u32 = 1;
        const SEVERAL: u32 = 2;
        let bytes = image.bytes().unwrap_or_default();
        // The images themselves, what the library is given of several, and the list in it.
        let (mut images, mut wrapper, mut list) = (Vec::new(), [0u64; 3], Vec::<u64>::new());
        let at = if library & SEVERAL != 0 {
            let count = word_at(bytes, 0) as usize;
            let mut from = count.saturating_add(1).saturating_mul(8);
            if from > bytes.len() || count == 0 {
                return INVALID;
            }
            for one in 0..count {
                let len = word_at(bytes, 8 + 8 * one) as usize;
                let one = from.checked_add(len).and_then(|end| bytes.get(from..end));
                let Some(one) = one.filter(|one| one.is_empty() || whole(one)) else {
                    return INVALID;
                };
                // Where each begins has to be a multiple of 8, as it is in a program.
                let mut words = vec![0u64; one.len().div_ceil(8)];
                std::ptr::copy_nonoverlapping(one.as_ptr(), words.as_mut_ptr().cast(), one.len());
                images.push(words);
                from += len.next_multiple_of(8);
            }
            let place = |words: &Vec<u64>| match words.is_empty() {
                true => 0,
                false => words.as_ptr() as u64,
            };
            list.extend(images[1..].iter().map(place));
            list.push(0);
            wrapper = [
                0x4662_43b1 | 2 << 32,
                place(&images[0]),
                list.as_ptr() as u64,
            ];
            wrapper.as_ptr() as u64
        } else {
            if !whole(bytes) {
                return INVALID;
            }
            image.as_ptr::<u8>() as u64
        };
        let rooms = [
            (info.as_ptr::<u8>() as u64, info_size),
            (errors.as_ptr::<u8>() as u64, errors_size),
        ];
        let [which, mut all] = options(given, values, rooms);
        let which: Vec<u32> = which.into_iter().map(|option| option as u32).collect();
        let (count, which_at, all_at) = (
            which.len() as u32,
            which.as_ptr() as u64,
            all.as_mut_ptr() as u64,
        );
        let mut made = 0u64;
        let to = (&raw mut made) as u64;
        let result = if library & LIBRARY != 0 {
            get!(state.cuLibraryLoadData)(to, at, which_at, all_at, count, 0, 0, 0)
        } else {
            get!(state.cuModuleLoadDataEx)(to, at, count, which_at, all_at)
        };
        std::hint::black_box((&images, &wrapper, &list));
        if let Some(values) = values.bytes_mut() {
            for (to, value) in values.chunks_exact_mut(8).zip(&all) {
                to.copy_from_slice(&value.to_le_bytes());
            }
        }
        if result == 0 {
            let kind = if library & LIBRARY != 0 {
                Kind::CUlibrary
            } else {
                Kind::CUmodule
            };
            state.made(kind, made, &[]);
            set(handle, made);
        }
        result
    }

    pub unsafe fn link_create(
        state: &mut State,
        linker: &mut Pointed,
        given: &mut Pointed,
        values: &mut Pointed,
        _count: u32,
        info_size: usize,
        errors_size: usize,
    ) -> i32 {
        /// The most room for messages that is made because a program says so.
        const MOST: usize = 64 << 20;
        let logs = [info_size, errors_size].map(|size| vec![0u8; size.min(MOST)]);
        let rooms = [0, 1].map(|at| (logs[at].as_ptr() as u64, logs[at].len()));
        let [which, mut values] = options(given, values, rooms);
        let which: Vec<u32> = which.into_iter().map(|option| option as u32).collect();
        let mut made = 0u64;
        let result = get!(state.cuLinkCreate_v2)(
            which.len() as u32,
            which.as_ptr() as u64,
            values.as_mut_ptr() as u64,
            (&raw mut made) as u64,
        );
        if result == 0 {
            locked(&state.process.linkers).insert(
                made,
                Linker {
                    _options: which,
                    _values: values,
                    logs,
                    image: None,
                },
            );
            set(linker, made);
        }
        result
    }

    pub unsafe fn link_add(
        state: &mut State,
        linker: u64,
        kind: u32,
        image: &mut Pointed,
        size: usize,
        name: &mut Pointed,
        options: &mut Pointed,
        values: &mut Pointed,
        count: u32,
    ) -> i32 {
        get!(state.cuLinkAddData_v2)(
            linker,
            kind,
            image.as_ptr::<u8>() as u64,
            size,
            name.as_ptr::<u8>() as u64,
            count,
            options.as_ptr::<u8>() as u64,
            values.as_ptr::<u8>() as u64,
        )
    }

    pub unsafe fn link_log(
        state: &mut State,
        linker: u64,
        which: u32,
        text: &mut Pointed,
        _room: usize,
        size: &mut Pointed,
    ) -> i32 {
        let linkers = locked(&state.process.linkers);
        let Some(log) = (linkers.get(&linker)).and_then(|linker| linker.logs.get(which as usize))
        else {
            return HANDLE;
        };
        let end = log.iter().position(|&byte| byte == 0);
        copy_bytes(&log[..end.unwrap_or(log.len())], text, size);
        0
    }

    pub unsafe fn link_complete(
        state: &mut State,
        linker: u64,
        image: &mut Pointed,
        size: &mut Pointed,
    ) -> i32 {
        let known = locked(&state.process.linkers)
            .get(&linker)
            .map(|linker| linker.image);
        let (at, len) = match known {
            None => return HANDLE,
            Some(Some(image)) => image,
            Some(None) => {
                let (mut at, mut len) = (0u64, 0usize);
                let complete = get!(state.cuLinkComplete);
                let result = complete(linker, (&raw mut at) as u64, (&raw mut len) as u64);
                if result != 0 {
                    return result;
                }
                if let Some(linker) = locked(&state.process.linkers).get_mut(&linker) {
                    linker.image = Some((at, len));
                }
                (at, len)
            }
        };
        let made = match at {
            0 => &[],
            at => std::slice::from_raw_parts(at as *const u8, len),
        };
        copy_bytes(made, image, size);
        0
    }

    pub unsafe fn layout(
        state: &mut State,
        f: u64,
        places: &mut Pointed,
        _room: usize,
        count: &mut Pointed,
    ) -> i32 {
        match state.layout(f) {
            Ok(layout) => {
                if let Some(places) = places.bytes_mut() {
                    for (to, place) in places.chunks_exact_mut(4).zip(&layout) {
                        to.copy_from_slice(&place.to_le_bytes());
                    }
                }
                set(count, layout.len() as u64);
                0
            }
            Err(error) => error,
        }
    }

    /// `CU_LAUNCH_PARAM_BUFFER_POINTER`, `CU_LAUNCH_PARAM_BUFFER_SIZE` and the end.
    fn extra(arguments: &mut Pointed, size: &usize) -> [u64; 5] {
        let at = arguments.as_ptr::<u8>() as u64;
        [1, at, 2, std::ptr::from_ref(size) as u64, 0]
    }

    /// `CUlaunchConfig`.
    fn config(shape: &mut Pointed, stream: u64, attributes: &mut Pointed, count: u32) -> [u64; 7] {
        let mut config = [0u64; 7];
        for (at, half) in (shape.bytes().unwrap_or_default().chunks_exact(4)).enumerate() {
            config[at / 2] |= u64::from(half_at(half, 0)) << (32 * (at % 2));
        }
        config[4] = stream;
        config[5] = attributes.as_ptr::<u8>() as u64;
        config[6] = u64::from(count);
        config
    }

    pub unsafe fn launch(
        state: &mut State,
        f: u64,
        shape: &mut Pointed,
        stream: u64,
        how: u32,
        own: u32,
        attributes: &mut Pointed,
        count: u32,
        arguments: &mut Pointed,
        size: usize,
    ) -> i32 {
        if f == 0 {
            return HANDLE;
        }
        let extra = extra(arguments, &size);
        let extra = extra.as_ptr() as u64;
        let config = config(shape, stream, attributes, count);
        let half = |at: usize| (config[at / 2] >> (32 * (at % 2))) as u32;
        match how {
            0 => {
                let launch = get!(state, own, cuLaunchKernel, cuLaunchKernel_ptsz);
                launch(
                    f,
                    half(0),
                    half(1),
                    half(2),
                    half(3),
                    half(4),
                    half(5),
                    half(6),
                    stream,
                    0,
                    extra,
                )
            }
            1 => {
                let launch = get!(state, own, cuLaunchKernelEx, cuLaunchKernelEx_ptsz);
                launch(config.as_ptr() as u64, f, 0, extra)
            }
            _ => {
                // This one takes only addresses of each argument.
                let layout = match state.layout(f) {
                    Ok(layout) => layout,
                    Err(error) => return error,
                };
                let inside = |place: &[u32]| (place[0] as usize + place[1] as usize) <= size;
                if !layout.chunks_exact(2).all(inside) {
                    return INVALID;
                }
                let first = arguments.as_ptr::<u8>() as u64;
                let each = layout
                    .chunks_exact(2)
                    .map(|place| first + u64::from(place[0]));
                let each: Vec<u64> = each.collect();
                let launch = get!(
                    state,
                    own,
                    cuLaunchCooperativeKernel,
                    cuLaunchCooperativeKernel_ptsz
                );
                launch(
                    f,
                    half(0),
                    half(1),
                    half(2),
                    half(3),
                    half(4),
                    half(5),
                    half(6),
                    stream,
                    each.as_ptr() as u64,
                )
            }
        }
    }

    pub unsafe fn clusters(
        state: &mut State,
        which: u32,
        found: &mut Pointed,
        f: u64,
        shape: &mut Pointed,
        attributes: &mut Pointed,
        count: u32,
    ) -> i32 {
        let config = config(shape, 0, attributes, count);
        let to = found.as_ptr::<u8>() as u64;
        let config = config.as_ptr() as u64;
        if which == 0 {
            get!(state.cuOccupancyMaxPotentialClusterSize)(to, f, config)
        } else {
            get!(state.cuOccupancyMaxActiveClusters)(to, f, config)
        }
    }

    pub unsafe fn attribute(
        state: &mut State,
        which: u32,
        of: u64,
        attribute: u32,
        value: &mut Pointed,
        written: &mut Pointed,
        size: usize,
    ) -> i32 {
        /// More than any attribute has.
        const ROOM: usize = 64;
        if size != ROOM || (which == 1 && !state.has(Kind::CUmemoryPool, of)) {
            return INVALID;
        }
        // Asked twice into different bytes, what is the same after both was written.
        let mut rooms = [[0u64; ROOM / 8], [u64::MAX; ROOM / 8]];
        for room in &mut rooms {
            let to = room.as_mut_ptr() as u64;
            let result = match which {
                0 => get!(state.cuPointerGetAttribute)(to, attribute, of),
                1 => get!(state.cuMemPoolGetAttribute)(of, attribute, to),
                2 => get!(state.cuDeviceGetGraphMemAttribute)(of as i32, attribute, to),
                _ => INVALID,
            };
            if result != 0 {
                return result;
            }
        }
        let [first, second] = rooms.map(|room| room.map(u64::to_le_bytes));
        let (first, second) = (first.as_flattened(), second.as_flattened());
        if let (Some(value), Some(written)) = (value.bytes_mut(), written.bytes_mut()) {
            value.copy_from_slice(first);
            for (at, written) in written.iter_mut().enumerate() {
                *written = u8::from(first[at] == second[at]);
            }
        }
        0
    }

    pub unsafe fn set_attribute(
        state: &mut State,
        which: u32,
        of: u64,
        attribute: u32,
        value: &mut Pointed,
        size: usize,
    ) -> i32 {
        // The library reads as many as the attribute has, which is at most this.
        let mut room = [0u8; 8];
        let Some(value) = value.bytes().filter(|_| size <= room.len()) else {
            return INVALID;
        };
        room[..size].copy_from_slice(value);
        let from = room.as_ptr() as u64;
        match which {
            1 if !state.has(Kind::CUmemoryPool, of) => HANDLE,
            1 => get!(state.cuMemPoolSetAttribute)(of, attribute, from),
            2 => get!(state.cuDeviceSetGraphMemAttribute)(of as i32, attribute, from),
            _ => INVALID,
        }
    }

    pub unsafe fn host_function(state: &mut State, stream: u64, own: u32, id: u64) -> i32 {
        let launch = get!(state, own, cuLaunchHostFunc, cuLaunchHostFunc_ptsz);
        if state.capturing(stream, own != 0) {
            return launch(stream, run_node as *const () as u64, state.node(id));
        }
        let function = state.once(id);
        let result = launch(stream, run_once as *const () as u64, function as u64);
        if result != 0 {
            drop(Box::from_raw(function));
        }
        result
    }

    pub unsafe fn stream_callback(
        state: &mut State,
        stream: u64,
        own: u32,
        id: u64,
        flags: u32,
    ) -> i32 {
        let add = get!(state, own, cuStreamAddCallback, cuStreamAddCallback_ptsz);
        let function = state.once(id);
        let result = add(
            stream,
            run_for_stream as *const () as u64,
            function as u64,
            flags,
        );
        if result != 0 {
            drop(Box::from_raw(function));
        }
        result
    }

    pub unsafe fn user_object(
        state: &mut State,
        object: &mut Pointed,
        id: u64,
        count: u32,
        flags: u32,
    ) -> i32 {
        let create = get!(state.cuUserObjectCreate);
        let function = state.once(id);
        let result = create(
            object.as_ptr::<u8>() as u64,
            function as u64,
            run_once as *const () as u64,
            count,
            flags,
        );
        if result != 0 {
            drop(Box::from_raw(function));
        }
        result
    }

    pub unsafe fn best_block(
        state: &mut State,
        grid: &mut Pointed,
        block: &mut Pointed,
        f: u64,
        id: u64,
        dynamic: usize,
        limit: i32,
        flags: u32,
    ) -> i32 {
        let ask = get!(state.cuOccupancyMaxPotentialBlockSizeWithFlags);
        let mut function = 0;
        if id != 0 {
            SHARED.set(Some((Arc::clone(&state.process.program), id)));
            function = shared_of as *const () as u64;
        }
        let result = ask(
            grid.as_ptr::<u8>() as u64,
            block.as_ptr::<u8>() as u64,
            f,
            function,
            dynamic,
            limit,
            flags,
        );
        SHARED.set(None);
        result
    }

    pub unsafe fn capture(
        state: &mut State,
        stream: u64,
        own: u32,
        status: &mut Pointed,
        id: &mut Pointed,
        graph: &mut Pointed,
        nodes: &mut Pointed,
        edges: &mut Pointed,
        count: &mut Pointed,
    ) -> i32 {
        let (mut found, mut data, mut found_count) = (0u64, 0u64, 0usize);
        let (status, id) = (status.as_ptr::<u8>() as u64, id.as_ptr::<u8>() as u64);
        let mut of = 0u64;
        let (to, at) = ((&raw mut of) as u64, (&raw mut found) as u64);
        let count_at = (&raw mut found_count) as u64;
        let newer = if own != 0 {
            state.api.cuStreamGetCaptureInfo_v3_ptsz
        } else {
            state.api.cuStreamGetCaptureInfo_v3
        };
        let result = match newer {
            Some(ask) => ask(stream, status, id, to, at, (&raw mut data) as u64, count_at),
            None => {
                let ask = get!(
                    state,
                    own,
                    cuStreamGetCaptureInfo_v2,
                    cuStreamGetCaptureInfo_v2_ptsz
                );
                ask(stream, status, id, to, at, count_at)
            }
        };
        if result != 0 {
            return result;
        }
        set(graph, of);
        let list = |at: u64| match at {
            0 => vec![0; found_count],
            at => std::slice::from_raw_parts(at as *const u64, found_count).to_vec(),
        };
        let (found, data) = (list(found), list(data));
        for &node in &found {
            state.made(Kind::CUgraphNode, node, &[(Kind::CUgraph, of)]);
        }
        for (to, from) in [(nodes, &found), (edges, &data)] {
            for (to, word) in to
                .bytes_mut()
                .unwrap_or_default()
                .chunks_exact_mut(8)
                .zip(from)
            {
                to.copy_from_slice(&word.to_le_bytes());
            }
        }
        set(count, found_count as u64);
        0
    }

    pub unsafe fn node_add(
        state: &mut State,
        node: &mut Pointed,
        graph: u64,
        after: &mut Pointed,
        edges: &mut Pointed,
        count: usize,
        params: &mut Pointed,
        arguments: &mut Pointed,
        size: usize,
        operations: &mut Pointed,
        operation_count: usize,
        access: &mut Pointed,
        access_count: usize,
        graphs: &mut Pointed,
        graph_count: usize,
    ) -> i32 {
        /// `CU_GRAPH_NODE_TYPE_CONDITIONAL`, and where the address of its graphs is.
        const CONDITIONAL: u32 = 13;
        const GRAPHS: usize = 32;
        let extra = extra(arguments, &size);
        let after = after.as_ptr::<u8>() as u64;
        let described = params.as_ptr::<u8>() as u64;
        let Some(bytes) = params.bytes_mut() else {
            return INVALID;
        };
        let operations = (operations.as_ptr::<u8>() as u64, operation_count);
        let access = (access.as_ptr::<u8>() as u64, access_count);
        if let Err(error) = state.node_params(bytes, &extra, operations, access) {
            return error;
        }
        let kind = half_at(bytes, 0);
        // How many graphs it makes is in the description too.
        if kind == CONDITIONAL && half_at(bytes, 28) as usize != graph_count {
            return INVALID;
        }
        let to = node.as_ptr::<u8>() as u64;
        let result = match state.api.cuGraphAddNode_v2 {
            Some(add) => {
                let edges = edges.as_ptr::<u8>() as u64;
                add(to, graph, after, edges, count, described)
            }
            None => get!(state.cuGraphAddNode)(to, graph, after, count, described),
        };
        if result == 0 && kind == CONDITIONAL {
            let made = word_at(bytes, GRAPHS);
            if let (Some(to), true) = (graphs.bytes_mut(), made != 0) {
                std::ptr::copy_nonoverlapping(made as *const u8, to.as_mut_ptr(), to.len());
            }
        }
        result
    }

    pub unsafe fn node_set(
        state: &mut State,
        executable: u64,
        node: u64,
        params: &mut Pointed,
        arguments: &mut Pointed,
        size: usize,
        operations: &mut Pointed,
        operation_count: usize,
    ) -> i32 {
        let extra = extra(arguments, &size);
        let described = params.as_ptr::<u8>() as u64;
        let Some(bytes) = params.bytes_mut() else {
            return INVALID;
        };
        let operations = (operations.as_ptr::<u8>() as u64, operation_count);
        if let Err(error) = state.node_params(bytes, &extra, operations, (0, 0)) {
            return error;
        }
        if executable == 0 {
            get!(state.cuGraphNodeSetParams)(node, described)
        } else {
            get!(state.cuGraphExecNodeSetParams)(executable, node, described)
        }
    }

    pub unsafe fn node_get(
        state: &mut State,
        node: u64,
        kind: u32,
        params: &mut Pointed,
        beside: &mut Pointed,
        size: &mut Pointed,
    ) -> i32 {
        /// Room for any kind's own description, and where the guest wants it.
        const FIRST: usize = 16;
        let mut words = [0u64; 27];
        let to = words.as_mut_ptr() as u64;
        let mut more: Vec<u8> = Vec::new();
        let result = match kind {
            0 => get!(state.cuGraphKernelNodeGetParams_v2)(node, to),
            3 => get!(state.cuGraphHostNodeGetParams)(node, to),
            10 => get!(state.cuGraphMemAllocNodeGetParams)(node, to),
            12 => get!(state.cuGraphBatchMemOpNodeGetParams)(node, to),
            _ => INVALID,
        };
        if result != 0 {
            return result;
        }
        let array = |at: u64, len: usize| match at {
            0 => Vec::new(),
            at => std::slice::from_raw_parts(at as *const u8, len).to_vec(),
        };
        match kind {
            0 => {
                let function = if words[0] == 0 { words[7] } else { words[0] };
                let layout = match state.layout(function) {
                    Ok(layout) => layout,
                    Err(error) => return error,
                };
                let end = |place: &[u32]| (place[0] + place[1]) as usize;
                more.resize(layout.chunks_exact(2).map(end).max().unwrap_or(0), 0);
                let (each, all) = (words[5] as *const u64, words[6] as *const u64);
                if !each.is_null() {
                    for (at, place) in layout.chunks_exact(2).enumerate() {
                        let from = each.add(at).read() as *const u8;
                        let to = &mut more[place[0] as usize..end(place)];
                        std::ptr::copy_nonoverlapping(from, to.as_mut_ptr(), to.len());
                    }
                } else if !all.is_null() {
                    // A list of what follows and the place of it, which 0 ends.
                    let (mut from, mut len, mut at) = (0u64, 0usize, all);
                    while at.read() != 0 {
                        match at.read() {
                            1 => from = at.add(1).read(),
                            2 => len = (at.add(1).read() as *const usize).read(),
                            _ => {}
                        }
                        at = at.add(2);
                    }
                    let len = len.min(more.len());
                    more[..len].copy_from_slice(&array(from, len)[..]);
                }
                (words[5], words[6]) = (0, 0);
            }
            3 => {
                // One that this process did not make has no number.
                let ours = words[0] == run_node as *const () as u64;
                let nodes = locked(&state.process.nodes);
                let known = nodes
                    .iter()
                    .find(|(_, node)| std::ptr::from_ref(**node) as u64 == words[1]);
                match known {
                    Some((&id, _)) if ours => (words[0], words[1]) = (id, 0),
                    _ => return HANDLE,
                }
            }
            10 => {
                /// The size of `CUmemAccessDesc`.
                const ACCESS: usize = 12;
                more = array(words[11], words[12] as usize * ACCESS);
                (words[2], words[11]) = (0, 0);
            }
            _ => {
                /// The size of `CUstreamBatchMemOpParams`.
                const OPERATION: usize = 48;
                more = array(words[2], words[1] as u32 as usize * OPERATION);
                words[2] = 0;
            }
        }
        if let Some(params) = params.bytes_mut() {
            params[..4].copy_from_slice(&kind.to_le_bytes());
            for (to, word) in params[FIRST..].chunks_exact_mut(8).zip(words) {
                to.copy_from_slice(&word.to_le_bytes());
            }
        }
        copy_bytes(&more, beside, size);
        0
    }

    pub unsafe fn graph_text(
        state: &mut State,
        graph: u64,
        flags: u32,
        text: &mut Pointed,
        size: &mut Pointed,
    ) -> i32 {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(0);
        // The library writes a file and nothing else, so it writes one here and that one goes.
        let name = format!(
            "dsl-cuda-{}-{}.dot",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        );
        let path = std::env::temp_dir().join(name);
        let Some(Ok(place)) = path.to_str().map(std::ffi::CString::new) else {
            return OPERATING_SYSTEM;
        };
        let result = get!(state.cuGraphDebugDotPrint)(graph, place.as_ptr() as u64, flags);
        let made = std::fs::read(&path);
        let _ = std::fs::remove_file(&path);
        match (result, made) {
            (0, Ok(made)) => {
                copy_bytes(&made, text, size);
                0
            }
            (0, Err(_)) => OPERATING_SYSTEM,
            (error, _) => error,
        }
    }

    pub unsafe fn context_create(
        state: &mut State,
        pctx: &mut Pointed,
        flags: u32,
        device: i32,
    ) -> i32 {
        const TABLE: u128 = 0x0CA50B8C_1004_929A_89A7_D0DF10E77286;
        let Some(table) = table(state, TABLE) else {
            return state.unsupported("table 0CA50B8C of cuGetExportTable");
        };
        let create: unsafe extern "C" fn(*mut u8, u32, i32) -> i32 =
            std::mem::transmute(table.add(1).read() as usize);
        create(pctx.as_ptr(), flags, device)
    }

    pub unsafe fn package(
        state: &mut State,
        which: u32,
        version: &mut Pointed,
        step: u32,
        said: &mut Pointed,
        _room: usize,
        size: &mut Pointed,
    ) -> i32 {
        let process = Arc::clone(&state.process);
        let Some((family, library)) = Family::of_package(which) else {
            return INVALID;
        };
        let package = &PACKAGES[which as usize];
        let is_open = match library {
            OF_RUNTIME => process.runtime.is_open(),
            OF_BLAS => process.blas.is_open(),
            OF_DNN => process.dnn.is_open(),
            OF_FFT => process.fft.is_open(),
            OF_SPARSE => process.sparse.is_open(),
            OF_SOLVER => process.solver.is_open(),
            OF_LINKER => process.linker.is_open(),
            _ => return INVALID,
        };
        if is_open {
            return 0;
        }
        let version = version
            .bytes()
            .and_then(|text| CStr::from_bytes_until_nul(text).ok());
        let version = version.map(CStr::to_string_lossy).unwrap_or_default();
        let opened = process
            .program
            .open_package(package, &version, step != LOOK);
        let (result, line) = match opened {
            Opened::Here(mut find) => {
                // Some functions have another name in the libraries of CUDA 13.
                let mut runtimes = |name| match family {
                    Family::Cuda12 => find(name),
                    Family::Cuda13 => find(runtime::calls::in13(name)),
                };
                match library {
                    OF_RUNTIME => process.runtime.open(&mut runtimes),
                    OF_BLAS => process.blas.open(blas::Api::load(&mut *find)),
                    OF_DNN => process.dnn.open(dnn::Api::load(&mut *find)),
                    OF_FFT => process.fft.open(fft::Api::load(&mut *find)),
                    OF_SPARSE => process.sparse.open(sparse::Api::load(&mut *find)),
                    OF_SOLVER => process.solver.open(solver::Api::load(&mut *find)),
                    _ => process.linker.open(()),
                }
                (0, String::new())
            }
            Opened::Later(line) => (LATER, line),
            Opened::Coming(percent) => (COMING, percent.to_string()),
            Opened::None(line) => (NONE, line),
        };
        copy_bytes(line.as_bytes(), said, size);
        result
    }

    /// The bytes of a name, which are as many as they say.
    fn bytes(given: &mut Pointed) -> Option<[u8; dsl_cuda_calls::HANDLE]> {
        given.bytes()?.try_into().ok()
    }

    pub unsafe fn share(
        state: &mut State,
        what: u32,
        of: u64,
        handle: &mut Pointed,
        _size: usize,
    ) -> i32 {
        let Some(what) = Shared::from_word(what.into()) else {
            return INVALID;
        };
        let Some(to) = handle
            .bytes_mut()
            .filter(|to| to.len() == dsl_cuda_calls::HANDLE)
        else {
            return INVALID;
        };
        let had = locked(&state.process.names)
            .get(&(what as u32, of))
            .copied();
        if let Some((_, name)) = had {
            to.copy_from_slice(&name);
            return 0;
        }
        let mut known = [0u8; dsl_cuda_calls::HANDLE];
        let result = match what {
            Shared::Memory => get!(state.cuIpcGetMemHandle)(known.as_mut_ptr(), of),
            Shared::Event if !state.has(Kind::CUevent, of) => HANDLE,
            Shared::Event => get!(state.cuIpcGetEventHandle)(known.as_mut_ptr(), of),
            Shared::Allocation if !state.has(Kind::CUmemGenericAllocationHandle, of) => HANDLE,
            // `CU_MEM_HANDLE_TYPE_WIN32`: a handle of this process.
            Shared::Allocation => {
                get!(state.cuMemExportToShareableHandle)(known.as_mut_ptr() as u64, of, 2, 0)
            }
        };
        if result != 0 {
            return result;
        }
        let Some(name) = state.process.program.share(what, &known) else {
            return OPERATING_SYSTEM;
        };
        // Memory without an address is known by the file, for as long as there is one.
        if what != Shared::Allocation {
            let context = state.current().unwrap_or(0);
            locked(&state.process.names).insert((what as u32, of), (context, name));
        }
        to.copy_from_slice(&name);
        0
    }

    /// What `handle` leads to, as the driver takes it.
    fn found(state: &State, what: Shared, handle: &mut Pointed) -> Result<[u8; 64], i32> {
        let name = bytes(handle).ok_or(INVALID)?;
        state.process.program.shared(what, &name).ok_or(HANDLE)
    }

    pub unsafe fn open_shared_memory(
        state: &mut State,
        at: &mut Pointed,
        handle: &mut Pointed,
        _size: usize,
        flags: u32,
    ) -> i32 {
        /// `CU_IPC_MEM_LAZY_ENABLE_PEER_ACCESS`. The driver of this host takes nothing else, where
        /// the one of Linux takes 0 as well. For memory of the same device they are the same.
        const LAZY: u32 = 1;
        match found(state, Shared::Memory, handle) {
            Ok(known) => {
                get!(state.cuIpcOpenMemHandle_v2)(at.as_ptr(), Bytes::new(&known), flags | LAZY)
            }
            Err(error) => error,
        }
    }

    pub unsafe fn open_shared_event(
        state: &mut State,
        event: &mut Pointed,
        handle: &mut Pointed,
        _size: usize,
    ) -> i32 {
        match found(state, Shared::Event, handle) {
            Ok(known) => get!(state.cuIpcOpenEventHandle)(event.as_ptr(), Bytes::new(&known)),
            Err(error) => error,
        }
    }

    pub unsafe fn import_memory(
        state: &mut State,
        memory: &mut Pointed,
        handle: &mut Pointed,
        _size: usize,
    ) -> i32 {
        let import = get!(state.cuMemImportFromShareableHandle);
        let handle = match found(state, Shared::Allocation, handle) {
            Ok(known) => word_at(&known, 0),
            Err(error) => return error,
        };
        let result = import(memory.as_ptr(), handle, 2);
        // The library has its own hold on the memory now.
        state.process.program.close(handle);
        result
    }

    pub unsafe fn integrity(
        state: &mut State,
        version: u32,
        seconds: u64,
        result: &mut Pointed,
    ) -> i32 {
        const TABLE: u128 = 0xD4082055_BDE6_704B_8D34_BA123C66E1F2;
        let Some(table) = table(state, TABLE) else {
            return state.unsupported("table D4082055 of cuGetExportTable");
        };
        let prove: unsafe extern "C" fn(u32, u64, *mut u8) -> i32 =
            std::mem::transmute(table.add(1).read() as usize);
        prove(version, seconds, result.as_ptr())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Whether the runtime took the proof is seen in the log at the first run.
    #[test]
    fn lfr8_the_log_tells_a_runtime_that_took_the_drivers_proof_from_one_that_did_not() {
        let mut took = Proof::default();
        assert_eq!(took.after("cuDevicePrimaryCtxRetain", 0, 0), None);
        let asked = took.after("integrity", 12080, 0).unwrap();
        assert!(asked.contains("(version 12080): the driver answered 0"));
        assert_eq!(took.after("integrity", 12080, 0), None, "said once");
        assert_eq!(took.after("cuDevicePrimaryCtxRetain", 0, 2), None);
        let context = took.after("cuDevicePrimaryCtxRetain", 0, 0).unwrap();
        assert!(context.ends_with("its CUDA runtime took it"));
        assert_eq!(took.end(), None);

        let mut refused = Proof::default();
        refused.after("integrity", 12080, 0);
        assert_eq!(refused.after("cuDeviceGetCount", 0, 0), None);
        assert!(refused.end().unwrap().contains("made no context"));
        assert_eq!(refused.end(), None, "said once");
        assert_eq!(Proof::default().end(), None);
    }

    #[test]
    fn lfr8_an_image_that_says_it_is_longer_than_it_is_is_not_whole() {
        let mut fat = vec![0u8; 40];
        fat[..4].copy_from_slice(&0xba55_ed50u32.to_le_bytes());
        fat[6] = 16;
        fat[8] = 24;
        assert!(whole(&fat));
        fat[8] = 25;
        assert!(!whole(&fat));
        fat[8..16].fill(0xff);
        assert!(!whole(&fat));
        assert!(whole(b".version 8.0\0") && !whole(b".version 8.0"));
        let mut elf = vec![0u8; 300];
        elf[..5].copy_from_slice(&[0x7f, b'E', b'L', b'F', 2]);
        elf[40] = 64;
        elf[58] = 64;
        elf[60] = 1;
        elf[64 + 24] = 200;
        elf[64 + 32] = 100;
        assert!(whole(&elf));
        elf[64 + 32] = 101;
        assert!(!whole(&elf));
        assert!(!whole(&elf[..63]) && !whole(&[]));
    }
}
