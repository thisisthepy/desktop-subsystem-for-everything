//! A computer with a GPU that is none: the driver's library as functions of this test, the host's
//! side as the service runs it, and the guest's libraries that reach it inside this process.
//!
//! The device is one thread that does what it is told in order, so that what is asynchronous on a
//! GPU is here too: a kernel can be held until the test lets it go on.

#![allow(non_snake_case, dead_code)]

use dsl_cuda_calls::generate::OUTPUT;
use dsl_cuda_calls::ring::{Bell, Doorbell, Region, REGION};
use dsl_cuda_calls::{Ask, Hello, LineKind};
use dsl_cuda_link::{Connection, Host, BLOCK};
use dsl_host_cuda::serve::{serve, Order};
use dsl_host_cuda::{cuda, nvml, Contents, Memory, Program, WHOLE};
use std::alloc::{alloc_zeroed, dealloc, Layout};
use std::cell::Cell;
use std::collections::{BTreeMap, HashSet};
use std::ffi::CStr;
use std::io;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock};

pub fn locked<T>(what: &Mutex<T>) -> MutexGuard<'_, T> {
    what.lock().unwrap_or_else(|held| held.into_inner())
}

/// The program as the host's side knows it, and what the tests look at.
pub struct Fake {
    lent: Mutex<HashSet<(u64, u64)>>,
    came: Condvar,
    /// The file that the program has in its memory, as the kernel knows it, and the parts it lent.
    pub file: Mutex<Option<Mapped>>,
    files: Mutex<Vec<(u64, u64)>>,
    asks: Mutex<Sender<Ask>>,
    asked: Mutex<Receiver<Ask>>,
    answers: Mutex<Sender<u64>>,
    answered: Mutex<Receiver<u64>>,
    waiting_output: Mutex<Vec<u8>>,
    /// Every loan there was, and how many are out.
    pub loans: AtomicU64,
    /// What the program's kernels printed, as the program saw it.
    pub printed: Mutex<Vec<u8>>,
    /// What the person was told, by either side.
    pub said: Mutex<Vec<String>>,
    order: Order,
}

struct Lent(u64, u64);

/// A file in the program's memory.
#[derive(Clone, Default)]
pub struct Mapped {
    /// Where the program has it, and from which byte of the file on.
    pub address: u64,
    pub from: usize,
    pub len: usize,
    /// What the host's disk has.
    pub bytes: Arc<Vec<u8>>,
    /// The part of the memory that the program wrote, which is not the file's.
    pub changed: std::ops::Range<usize>,
    /// Which parts were lent, from and up to which byte of the memory.
    pub lent: Vec<std::ops::Range<usize>>,
    /// The most reads there were at once, and those under way.
    pub most: usize,
    pub under: usize,
}

/// A part of the file that is read. What is read comes when it is waited for.
struct Part {
    from: usize,
    len: usize,
    under: BTreeMap<usize, (usize, usize, usize)>,
}

impl Contents for Part {
    fn before(&self, at: u64) -> usize {
        (self.from + at as usize) % WHOLE
    }

    unsafe fn begin(
        &mut self,
        piece: usize,
        at: u64,
        into: *mut u8,
        room: usize,
    ) -> io::Result<()> {
        assert_eq!((into as usize % WHOLE, room % WHOLE), (0, 0));
        let place = self.from + at as usize - self.before(at);
        assert!(self
            .under
            .insert(piece, (place, into as usize, room))
            .is_none());
        let mut file = locked(&fake().file);
        let file = file.as_mut().unwrap();
        file.under += 1;
        file.most = file.most.max(file.under);
        Ok(())
    }

    fn end(&mut self, piece: usize, at: u64) -> io::Result<usize> {
        let (place, into, room) = self.under.remove(&piece).unwrap();
        let mut file = locked(&fake().file);
        let file = file.as_mut().unwrap();
        file.under -= 1;
        let bytes = file.bytes.get(place..).unwrap_or(&[]);
        let count = room.min(bytes.len());
        // SAFETY: room that nobody else uses until this has ended.
        unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), into as *mut u8, count) };
        let left = self.len - at as usize;
        Ok(count.saturating_sub(self.before(at)).min(left))
    }
}

impl Drop for Part {
    fn drop(&mut self) {
        locked(&fake().file).as_mut().unwrap().under -= self.under.len();
    }
}

impl Memory for Lent {
    fn at(&self) -> u64 {
        self.0
    }

    fn len(&self) -> u64 {
        self.1
    }
}

impl Program for Fake {
    fn lent(&self, address: u64, len: u64) -> Option<Arc<dyn Memory>> {
        let mut lent = locked(&self.lent);
        while !lent.remove(&(address, len)) {
            lent = self.came.wait(lent).unwrap();
        }
        Some(Arc::new(Lent(address, len)))
    }

    fn lent_file(&self, address: u64, len: u64, _: usize) -> Option<Box<dyn Contents>> {
        // Lent before the call that asks for it.
        let mut files = locked(&self.files);
        let at = files.iter().position(|part| *part == (address, len))?;
        files.remove(at);
        let file = locked(&self.file);
        let file = file.as_ref()?;
        Some(Box::new(Part {
            from: file.from + (address - file.address) as usize,
            len: len as usize,
            under: BTreeMap::new(),
        }))
    }

    fn ask(&self, id: u64, given: [u64; 2]) -> u64 {
        let answered = locked(&self.answered);
        locked(&self.asks).send(Ask { id, given }).unwrap();
        answered.recv().unwrap_or(0)
    }

    fn say(&self, line: &str) {
        locked(&self.said).push(line.to_owned());
    }

    fn printed(&self) -> u64 {
        if locked(&self.waiting_output).is_empty() {
            0
        } else {
            OUTPUT
        }
    }

    fn take_printed(&self, which: u64) -> Vec<u8> {
        assert_eq!(which, OUTPUT);
        std::mem::take(&mut locked(&self.waiting_output))
    }
}

pub fn fake() -> &'static Arc<Fake> {
    static FAKE: OnceLock<Arc<Fake>> = OnceLock::new();
    FAKE.get_or_init(|| {
        let (asks, asked) = channel();
        let (answers, answered) = channel();
        Arc::new(Fake {
            lent: Mutex::default(),
            came: Condvar::new(),
            file: Mutex::default(),
            files: Mutex::default(),
            asks: Mutex::new(asks),
            asked: Mutex::new(asked),
            answers: Mutex::new(answers),
            answered: Mutex::new(answered),
            waiting_output: Mutex::default(),
            loans: AtomicU64::new(0),
            printed: Mutex::default(),
            said: Mutex::default(),
            order: Order::default(),
        })
    })
}

/// A connection inside this process.
pub struct Wire(pub Doorbell);

impl Bell for Wire {
    fn ring(&self) -> io::Result<()> {
        self.0.ring()
    }

    fn wait(&self) -> io::Result<()> {
        self.0.wait()
    }
}

impl Connection for Wire {
    fn lend(&self, address: u64, len: u64, _: [u64; 2], _: bool) -> io::Result<()> {
        let fake = fake();
        fake.loans.fetch_add(1, Ordering::SeqCst);
        locked(&fake.lent).insert((address, len));
        fake.came.notify_all();
        Ok(())
    }

    /// As the guest's kernel does.
    fn lend_file(
        &self,
        address: u64,
        len: u64,
        least: u64,
        _: [u64; 2],
    ) -> io::Result<(u64, bool)> {
        let mut file = locked(&fake().file);
        let Some(file) = file.as_mut() else {
            return Ok((len, false));
        };
        let within = |at: u64| (at >= file.address).then(|| (at - file.address) as usize);
        let Some(at) = within(address).filter(|at| *at < file.len) else {
            return Ok((len, false));
        };
        let end = (at + len as usize).min(file.len);
        if file.changed.contains(&at) {
            return Ok(((end.min(file.changed.end) - at) as u64, false));
        }
        let end = match file.changed.start {
            start if at < start && !file.changed.is_empty() => end.min(start),
            _ => end,
        };
        let alike = (end - at) as u64;
        if alike < least {
            return Ok((alike, false));
        }
        file.lent.push(at..end);
        locked(&fake().files).push((address, alike));
        Ok((alike, true))
    }

    fn asked(&self) -> io::Result<Ask> {
        let ended = |_| io::ErrorKind::BrokenPipe.into();
        locked(&fake().asked).recv().map_err(ended)
    }

    fn answer(&self, answer: u64) -> io::Result<()> {
        let ended = |_| io::ErrorKind::BrokenPipe.into();
        locked(&fake().answers).send(answer).map_err(ended)
    }
}

/// The host, whose side of a thread's line `serves` runs.
pub struct Here {
    pub serves: fn(Doorbell, Region),
}

/// Runs a thread's calls with the driver's library.
pub fn with_cuda(bell: Doorbell, region: Region) {
    static PROCESS: OnceLock<Arc<cuda::Process>> = OnceLock::new();
    let process = PROCESS.get_or_init(|| {
        let program: Arc<dyn Program> = Arc::clone(fake()) as _;
        // SAFETY: the functions below take what the driver's do.
        unsafe { cuda::Process::new(cuda::Api::load(&mut driver::find), program) }
    });
    let mut state = cuda::State::new(process);
    serve(region, &bell, &fake().order, &**fake(), &mut state).unwrap();
}

/// As [`with_cuda`], with the management library.
pub fn with_nvml(bell: Doorbell, region: Region) {
    static PROCESS: OnceLock<Arc<nvml::Process>> = OnceLock::new();
    let process = PROCESS.get_or_init(|| {
        let program: Arc<dyn Program> = Arc::clone(fake()) as _;
        // SAFETY: as above.
        unsafe { nvml::Process::new(nvml::Api::load(&mut management::find), program) }
    });
    let mut state = nvml::State::new(process);
    serve(region, &bell, &fake().order, &**fake(), &mut state).unwrap();
}

impl Host for Here {
    fn connect(
        &self,
        hello: &[u8; Hello::LEN],
        environment: &[u8],
    ) -> io::Result<Box<dyn Connection>> {
        let (said, more) = Hello::from_bytes(hello).unwrap();
        let (ours, theirs) = Doorbell::pair();
        match said.line {
            LineKind::Process => {
                assert_eq!(more, environment.len() as u64);
                // Nobody rings it.
                std::mem::forget(theirs);
            }
            LineKind::Thread => {
                let serves = self.serves;
                std::thread::spawn(move || {
                    let memory = fake().lent(more, REGION as u64).unwrap();
                    // SAFETY: the ring's memory, which the thread keeps until its line ended.
                    serves(theirs, unsafe { Region::new(memory.at() as *mut u8) });
                });
            }
        }
        Ok(Box::new(Wire(ours)))
    }

    fn map(&self, _: u64, len: usize) -> io::Result<*mut u8> {
        let whole = Layout::from_size_align(len.next_multiple_of(BLOCK), BLOCK).unwrap();
        // SAFETY: more than nothing.
        Ok(unsafe { alloc_zeroed(whole) })
    }

    unsafe fn unmap(&self, at: *mut u8, len: usize) {
        // The host's side of a line sees its end after the guest's, and may look at the ring
        // until then, as it may at pages that the guest gave back and the host still has.
        if len != REGION {
            let whole = Layout::from_size_align(len.next_multiple_of(BLOCK), BLOCK).unwrap();
            // SAFETY: what `map` made.
            unsafe { dealloc(at, whole) };
        }
    }

    fn keep(&self, _: u64, _: usize) -> bool {
        false
    }

    fn release(&self, _: u64, _: usize) {}

    fn chance(&self) -> io::Result<[u64; 2]> {
        Ok([1, 2])
    }

    fn copied(&self, _: extern "C" fn()) {}

    fn say(&self, line: &str) {
        locked(&fake().said).push(line.to_owned());
    }

    fn print(&self, _: bool, text: &[u8]) {
        locked(&fake().printed).extend_from_slice(text);
    }
}

/// The driver's library.
pub mod driver {
    use super::*;

    pub const CONTEXT: u64 = 0x1_0000;
    /// Kernels: adds a number to words, waits for [`open`], and prints.
    pub const ADD: u64 = 0x2_0000;
    pub const HOLD: u64 = 0x2_0100;
    pub const PRINT: u64 = 0x2_0200;

    type Work = Box<dyn FnOnce() + Send>;

    #[derive(Default)]
    struct Device {
        /// How much was asked for and done.
        given: u64,
        done: u64,
        memory: BTreeMap<u64, u64>,
        events: BTreeMap<u64, u64>,
        registered: BTreeMap<u64, u64>,
    }

    static DEVICE: Mutex<Device> = Mutex::new(Device {
        given: 0,
        done: 0,
        memory: BTreeMap::new(),
        events: BTreeMap::new(),
        registered: BTreeMap::new(),
    });
    static MOVED: Condvar = Condvar::new();
    static OPEN: Mutex<bool> = Mutex::new(false);
    static OPENED: Condvar = Condvar::new();

    fn device() -> MutexGuard<'static, Device> {
        locked(&DEVICE)
    }

    /// Lets kernels that are held go on, and those after them.
    pub fn open(open: bool) {
        *locked(&OPEN) = open;
        OPENED.notify_all();
    }

    /// Whether memory of the program is registered with the device.
    pub fn registered(at: u64) -> bool {
        reaches(at, 1)
    }

    /// How many large parts of memory the device was given to read.
    pub fn registrations() -> usize {
        let large = |len: &&u64| **len >= 1 << 20;
        device().registered.values().filter(large).count()
    }

    /// Has the device do `work` after everything before.
    fn give(work: Work) -> i32 {
        static QUEUE: OnceLock<Mutex<Sender<Work>>> = OnceLock::new();
        let queue = QUEUE.get_or_init(|| {
            let (queue, works) = channel::<Work>();
            std::thread::spawn(move || {
                for work in works {
                    work();
                    device().done += 1;
                    MOVED.notify_all();
                }
            });
            Mutex::new(queue)
        });
        let queue = locked(queue);
        device().given += 1;
        queue.send(work).unwrap();
        0
    }

    fn reach(number: u64) -> i32 {
        let mut device = device();
        while device.done < number {
            device = MOVED.wait(device).unwrap();
        }
        0
    }

    fn all() -> i32 {
        let given = device().given;
        reach(given)
    }

    fn handle() -> u64 {
        static NEXT: AtomicU64 = AtomicU64::new(0x10_0000);
        NEXT.fetch_add(0x100, Ordering::SeqCst)
    }

    unsafe extern "C" fn cuInit(flags: u32) -> i32 {
        i32::from(flags != 0)
    }
    unsafe extern "C" fn cuDriverGetVersion(version: *mut i32) -> i32 {
        *version = 12080;
        0
    }
    unsafe extern "C" fn cuDeviceGetCount(count: *mut i32) -> i32 {
        *count = 1;
        0
    }
    unsafe extern "C" fn cuGetErrorString(error: i32, text: *mut *const i8) -> i32 {
        *text = if error == 400 {
            c"invalid resource handle".as_ptr().cast()
        } else {
            c"some error".as_ptr().cast()
        };
        0
    }

    thread_local! {
        static CURRENT: Cell<u64> = const { Cell::new(0) };
    }

    unsafe extern "C" fn cuDevicePrimaryCtxRetain(context: *mut u64, _: i32) -> i32 {
        *context = CONTEXT;
        0
    }
    unsafe extern "C" fn cuCtxSetCurrent(context: u64) -> i32 {
        CURRENT.set(context);
        0
    }
    unsafe extern "C" fn cuCtxGetCurrent(context: *mut u64) -> i32 {
        *context = CURRENT.get();
        0
    }
    unsafe extern "C" fn cuCtxSynchronize() -> i32 {
        all()
    }

    unsafe extern "C" fn cuMemAlloc_v2(at: *mut u64, len: usize) -> i32 {
        if len > 1 << 30 {
            return 2;
        }
        let made = alloc_zeroed(Layout::from_size_align(len, 4096).unwrap()) as u64;
        device().memory.insert(made, len as u64);
        *at = made;
        0
    }
    unsafe extern "C" fn cuMemFree_v2(at: u64) -> i32 {
        all();
        let Some(len) = device().memory.remove(&at) else {
            return 1;
        };
        dealloc(
            at as *mut u8,
            Layout::from_size_align(len as usize, 4096).unwrap(),
        );
        0
    }
    fn range(at: u64) -> Option<(u64, u64)> {
        let device = device();
        let (&start, &len) = device.memory.range(..=at).next_back()?;
        (at - start < len).then_some((start, len))
    }
    unsafe extern "C" fn cuMemGetAddressRange_v2(start: *mut u64, len: *mut usize, at: u64) -> i32 {
        let Some((first, size)) = range(at) else {
            return 500;
        };
        (*start, *len) = (first, size as usize);
        0
    }
    unsafe extern "C" fn cuPointerGetAttribute(to: *mut u32, attribute: u32, at: u64) -> i32 {
        if attribute != 2 || range(at).is_none() {
            return 1;
        }
        *to = 2;
        0
    }
    unsafe extern "C" fn cuMemHostRegister_v2(at: u64, len: usize, _: u32) -> i32 {
        device().registered.insert(at, len as u64);
        0
    }
    unsafe extern "C" fn cuMemHostUnregister(at: u64) -> i32 {
        all();
        if device().registered.remove(&at).is_some() {
            0
        } else {
            713
        }
    }
    unsafe extern "C" fn cuMemHostGetDevicePointer_v2(to: *mut u64, at: u64, _: u32) -> i32 {
        *to = at;
        0
    }

    fn reaches(at: u64, len: u64) -> bool {
        let device = device();
        let holds = |ranges: &BTreeMap<u64, u64>| {
            let range = ranges.range(..=at).next_back();
            range.is_some_and(|(&start, &size)| at + len <= start + size)
        };
        holds(&device.memory) || holds(&device.registered)
    }
    unsafe extern "C" fn copy(to: u64, from: u64, len: usize, _: u64) -> i32 {
        // What a GPU cannot reach was not given to it.
        assert!(reaches(to, len as u64) && reaches(from, len as u64));
        give(Box::new(move || {
            std::ptr::copy_nonoverlapping(from as *const u8, to as *mut u8, len)
        }))
    }
    unsafe extern "C" fn copy_now(to: u64, from: u64, len: usize) -> i32 {
        copy(to, from, len, 0);
        all()
    }

    unsafe extern "C" fn cuModuleLoadDataEx(
        module: *mut u64,
        image: *const i8,
        _: u32,
        _: u64,
        _: u64,
    ) -> i32 {
        if CStr::from_ptr(image.cast()) != c"// kernels" {
            return 200;
        }
        *module = handle();
        0
    }
    unsafe extern "C" fn cuModuleGetFunction(to: *mut u64, _: u64, name: *const i8) -> i32 {
        *to = match CStr::from_ptr(name.cast()).to_bytes() {
            b"add" => ADD,
            b"hold" => HOLD,
            b"print" => PRINT,
            _ => return 500,
        };
        0
    }
    unsafe extern "C" fn cuModuleUnload(_: u64) -> i32 {
        0
    }
    unsafe extern "C" fn cuFuncGetParamInfo(
        function: u64,
        index: usize,
        place: *mut usize,
        size: *mut usize,
    ) -> i32 {
        let places: &[(usize, usize)] = match function {
            ADD => &[(0, 8), (8, 4), (12, 4)],
            _ => &[],
        };
        match places.get(index) {
            Some(&(at, len)) => {
                (*place, *size) = (at, len);
                0
            }
            None => 1,
        }
    }
    unsafe extern "C" fn cuLaunchKernel(
        function: u64,
        _: u32,
        _: u32,
        _: u32,
        _: u32,
        _: u32,
        _: u32,
        _: u32,
        _: u64,
        parameters: u64,
        extra: *const u64,
    ) -> i32 {
        assert_eq!(parameters, 0);
        let extra = std::slice::from_raw_parts(extra, 5);
        assert_eq!((extra[0], extra[2], extra[4]), (1, 2, 0));
        let arguments =
            std::slice::from_raw_parts(extra[1] as *const u8, *(extra[3] as *const usize));
        match function {
            ADD => {
                let at = u64::from_le_bytes(arguments[..8].try_into().unwrap());
                let count = u32::from_le_bytes(arguments[8..12].try_into().unwrap());
                let more = u32::from_le_bytes(arguments[12..16].try_into().unwrap());
                if !reaches(at, u64::from(count) * 4) {
                    return 719;
                }
                give(Box::new(move || {
                    for word in std::slice::from_raw_parts_mut(at as *mut u32, count as usize) {
                        *word += more;
                    }
                }))
            }
            HOLD => give(Box::new(|| {
                let mut open = locked(&OPEN);
                while !*open {
                    open = OPENED.wait(open).unwrap();
                }
            })),
            _ => give(Box::new(|| {
                locked(&fake().waiting_output).extend_from_slice(b"from a kernel\n");
            })),
        }
    }

    unsafe extern "C" fn cuStreamCreate(stream: *mut u64, _: u32) -> i32 {
        *stream = handle();
        0
    }
    unsafe extern "C" fn cuStreamSynchronize(_: u64) -> i32 {
        all()
    }
    unsafe extern "C" fn cuStreamDestroy_v2(_: u64) -> i32 {
        0
    }
    unsafe extern "C" fn cuEventCreate(event: *mut u64, _: u32) -> i32 {
        *event = handle();
        0
    }
    unsafe extern "C" fn cuEventRecord(event: u64, _: u64) -> i32 {
        let mut device = device();
        let given = device.given;
        device.events.insert(event, given);
        0
    }
    unsafe extern "C" fn cuEventSynchronize(event: u64) -> i32 {
        let number = device().events.get(&event).copied().unwrap_or(0);
        reach(number)
    }
    unsafe extern "C" fn cuEventQuery(event: u64) -> i32 {
        let device = device();
        if device.done < device.events.get(&event).copied().unwrap_or(0) {
            600
        } else {
            0
        }
    }
    unsafe extern "C" fn cuEventDestroy_v2(event: u64) -> i32 {
        device().events.remove(&event);
        0
    }
    unsafe extern "C" fn cuLaunchHostFunc(
        _: u64,
        function: unsafe extern "C" fn(u64),
        data: u64,
    ) -> i32 {
        give(Box::new(move || function(data)))
    }

    pub fn find(name: &'static str) -> *const () {
        macro_rules! among {
            ($($known:ident)*) => {
                match name {
                    $(stringify!($known) => $known as *const (),)*
                    "cuMemcpyHtoDAsync_v2" | "cuMemcpyDtoHAsync_v2" | "cuMemcpyDtoDAsync_v2" => {
                        copy as *const ()
                    }
                    "cuMemcpyHtoD_v2" | "cuMemcpyDtoH_v2" | "cuMemcpyDtoD_v2" => {
                        copy_now as *const ()
                    }
                    _ => std::ptr::null(),
                }
            };
        }
        among!(
            cuInit cuDriverGetVersion cuDeviceGetCount cuGetErrorString cuDevicePrimaryCtxRetain
            cuCtxSetCurrent cuCtxGetCurrent cuCtxSynchronize cuMemAlloc_v2 cuMemFree_v2
            cuMemGetAddressRange_v2 cuPointerGetAttribute cuMemHostRegister_v2
            cuMemHostUnregister cuMemHostGetDevicePointer_v2 cuModuleLoadDataEx
            cuModuleGetFunction cuModuleUnload cuFuncGetParamInfo cuLaunchKernel cuStreamCreate
            cuStreamSynchronize cuStreamDestroy_v2 cuEventCreate cuEventRecord cuEventSynchronize
            cuEventQuery cuEventDestroy_v2 cuLaunchHostFunc
        )
    }
}

/// The management library.
pub mod management {
    pub const DEVICE: u64 = 0x5_0000;

    unsafe extern "C" fn nvmlInit_v2() -> i32 {
        0
    }
    unsafe extern "C" fn nvmlShutdown() -> i32 {
        0
    }
    unsafe extern "C" fn nvmlDeviceGetCount_v2(count: *mut u32) -> i32 {
        *count = 1;
        0
    }
    unsafe extern "C" fn nvmlDeviceGetHandleByIndex_v2(index: u32, device: *mut u64) -> i32 {
        if index != 0 {
            return 2;
        }
        *device = DEVICE;
        0
    }
    unsafe extern "C" fn nvmlDeviceGetName(device: u64, name: *mut u8, len: u32) -> i32 {
        assert_eq!(device, DEVICE);
        let text = b"A GPU of a test\0";
        if (len as usize) < text.len() {
            return 7;
        }
        std::ptr::copy_nonoverlapping(text.as_ptr(), name, text.len());
        0
    }
    unsafe extern "C" fn nvmlErrorString(error: i32) -> *const i8 {
        if error == 2 {
            c"Invalid Argument".as_ptr().cast()
        } else {
            c"Success".as_ptr().cast()
        }
    }

    pub fn find(name: &'static str) -> *const () {
        match name {
            "nvmlInit_v2" => nvmlInit_v2 as *const (),
            "nvmlShutdown" => nvmlShutdown as *const (),
            "nvmlDeviceGetCount_v2" => nvmlDeviceGetCount_v2 as *const (),
            "nvmlDeviceGetHandleByIndex_v2" => nvmlDeviceGetHandleByIndex_v2 as *const (),
            "nvmlDeviceGetName" => nvmlDeviceGetName as *const (),
            "nvmlErrorString" => nvmlErrorString as *const (),
            _ => std::ptr::null(),
        }
    }
}
