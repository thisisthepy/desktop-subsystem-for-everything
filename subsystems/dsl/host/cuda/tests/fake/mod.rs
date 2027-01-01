//! A computer with a GPU that is none: the driver's library as functions of this test, the host's
//! side as the service runs it, and the guest's libraries that reach it inside this process.
//!
//! The device is one thread that does what it is told in order, so that what is asynchronous on a
//! GPU is here too: a kernel can be held until the test lets it go on.

#![allow(non_snake_case, dead_code)]

use dsl_cuda_calls::generate::OUTPUT;
use dsl_cuda_calls::ring::{Bell, Doorbell, Region, REGION};
use dsl_cuda_calls::{Ask, Hello, LineKind, Package, Shared, HANDLE};
use dsl_cuda_link::{Connection, Host, BLOCK};
use dsl_host_cuda::serve::{serve, Order};
use dsl_host_cuda::{cuda, nvml, Contents, Memory, Opened, Program, WHOLE};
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

type Name = [u8; HANDLE];
/// A package by what it is, its version, and whether it was to be fetched.
pub type Asked = (&'static str, String, bool);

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
    /// What was shared, by its name, and the names that a file stands for.
    pub shares: Mutex<BTreeMap<Name, (Shared, Name)>>,
    pub given: Mutex<BTreeMap<i32, Name>>,
    /// Which packages were asked for, and how many files are memory of the host's side.
    pub opened: Mutex<Vec<Asked>>,
    pub views: AtomicU64,
    /// Handles the host's side closed.
    pub closed: Mutex<Vec<u64>>,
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

    fn share(&self, what: Shared, known: &[u8; HANDLE]) -> Option<[u8; HANDLE]> {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let mut name = [0xee; HANDLE];
        name[..8].copy_from_slice(&NEXT.fetch_add(1, Ordering::SeqCst).to_le_bytes());
        locked(&self.shares).insert(name, (what, *known));
        Some(name)
    }

    fn shared(&self, what: Shared, name: &[u8; HANDLE]) -> Option<[u8; HANDLE]> {
        let shares = locked(&self.shares);
        shares
            .get(name)
            .filter(|had| had.0 == what)
            .map(|had| had.1)
    }

    fn unshare(&self, name: &[u8; HANDLE]) {
        locked(&self.shares).remove(name);
    }

    fn close(&self, handle: u64) {
        locked(&self.closed).push(handle);
    }

    /// The memory as it is stands for the file, which has the same bytes.
    fn lent_view(&self, address: u64, len: u64) -> Option<Arc<dyn Memory>> {
        let mut files = locked(&self.files);
        let at = files.iter().position(|part| *part == (address, len))?;
        files.remove(at);
        self.views.fetch_add(1, Ordering::SeqCst);
        Some(Arc::new(Lent(address, len)))
    }

    /// Every package is on its way for two calls, and then there.
    fn open_package(&self, package: &'static Package, version: &str, fetch: bool) -> Opened {
        if let Some(real) = REAL.get() {
            return (real.package)(package);
        }
        let mut opened = locked(&self.opened);
        opened.push((package.what, version.to_owned(), fetch));
        if !fetch {
            return Opened::Later(format!("{} is fetched first", package.what));
        }
        let asked = |one: &&Asked| one.0 == package.what && one.2;
        if opened.iter().filter(asked).count() < 2 {
            return Opened::Coming(50);
        }
        Opened::Here(match package.what {
            "cuBLAS" => Box::new(blas::find),
            "cuDNN" => Box::new(dnn::find),
            "cuFFT" | "cuSPARSE" | "cuSOLVER" => Box::new(math::find),
            "nvJitLink" => Box::new(|_| std::ptr::null()),
            _ => Box::new(runtime::find),
        })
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
            shares: Mutex::default(),
            given: Mutex::default(),
            opened: Mutex::default(),
            views: AtomicU64::new(0),
            closed: Mutex::default(),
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
        SLEPT.fetch_add(1, Ordering::Relaxed);
        self.0.wait()
    }
}

/// How often the guest's side slept until the host's woke it.
pub static SLEPT: AtomicU64 = AtomicU64::new(0);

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

/// NVIDIA's own libraries of the host, for a test that runs where they are: the functions of the driver,
/// and those of a package.
pub struct Real {
    pub driver: fn(&'static str) -> *const (),
    pub package: fn(&'static Package) -> Opened,
}

pub static REAL: OnceLock<Real> = OnceLock::new();

/// Runs a thread's calls with the driver's library.
pub fn with_cuda(bell: Doorbell, region: Region) {
    static PROCESS: OnceLock<Arc<cuda::Process>> = OnceLock::new();
    let process = PROCESS.get_or_init(|| {
        let program: Arc<dyn Program> = Arc::clone(fake()) as _;
        // SAFETY: the functions below take what the driver's do.
        unsafe {
            let mut find = REAL
                .get()
                .map_or(driver::find as fn(_) -> _, |real| real.driver);
            cuda::Process::new(cuda::Api::load(&mut find), program)
        }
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
            LineKind::Shared | LineKind::Manager => panic!("not by this way"),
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

    fn hand_over(&self, hello: &[u8; Hello::LEN], name: &[u8; HANDLE]) -> io::Result<i32> {
        let (said, more) = Hello::from_bytes(hello).unwrap();
        assert_eq!((said.line, more), (LineKind::Shared, HANDLE as u64));
        assert!(locked(&fake().shares).contains_key(name));
        let mut given = locked(&fake().given);
        let file = 100 + given.len() as i32;
        given.insert(file, *name);
        Ok(file)
    }

    fn handed(&self, file: i32) -> io::Result<[u8; HANDLE]> {
        let given = locked(&fake().given);
        given
            .get(&file)
            .copied()
            .ok_or(io::ErrorKind::InvalidData.into())
    }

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
    pub fn give(work: Work) -> i32 {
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

    pub fn all() -> i32 {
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

    /// As the runtime does on a thread that has a device.
    pub fn set_current(context: u64) {
        CURRENT.set(context);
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

    pub fn reaches(at: u64, len: u64) -> bool {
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
    unsafe extern "C" fn cuKernelGetParamInfo(
        kernel: u64,
        index: usize,
        place: *mut usize,
        size: *mut usize,
    ) -> i32 {
        cuFuncGetParamInfo(kernel, index, place, size)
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
        RECORDS.fetch_add(1, Ordering::SeqCst);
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

    /// How this driver knows shared memory: by its address, and something nobody else says.
    const SHARED: u64 = 0x5ec7;

    /// A name that goes by value.
    #[repr(C)]
    pub struct Known([u64; 8]);

    /// How often an event was recorded.
    pub static RECORDS: AtomicU64 = AtomicU64::new(0);

    unsafe extern "C" fn cuIpcGetMemHandle(handle: *mut [u64; 8], at: u64) -> i32 {
        if !device().memory.contains_key(&at) {
            return 1;
        }
        *handle = [at, SHARED, 0, 0, 0, 0, 0, 0];
        0
    }
    unsafe extern "C" fn cuIpcOpenMemHandle_v2(to: *mut u64, handle: Known, flags: u32) -> i32 {
        // As on Windows.
        if flags != 1 {
            return 1;
        }
        assert_eq!(handle.0[1], SHARED, "a name that is not the driver's own");
        *to = handle.0[0];
        0
    }
    unsafe extern "C" fn cuIpcGetEventHandle(handle: *mut [u64; 8], event: u64) -> i32 {
        *handle = [event, SHARED, 1, 0, 0, 0, 0, 0];
        0
    }
    unsafe extern "C" fn cuIpcOpenEventHandle(to: *mut u64, handle: Known) -> i32 {
        assert_eq!(handle.0[1..3], [SHARED, 1]);
        // Another handle of the same event: this driver looks past the last byte of it.
        *to = handle.0[0] + 1;
        0
    }

    /// A driver of Windows, which knows no files.
    unsafe extern "C" fn cuMemCreate(to: *mut u64, _: usize, about: *const u32, _: u64) -> i32 {
        let kinds = about.add(1).read();
        let attributes = about.add(4).cast::<*const u32>().read();
        match kinds {
            0 if attributes.is_null() => {}
            2 if !attributes.is_null() && attributes.read() == 48 => {}
            _ => return 1,
        }
        *to = handle();
        0
    }
    unsafe extern "C" fn cuMemRelease(_: u64) -> i32 {
        0
    }
    unsafe extern "C" fn cuMemGetAllocationPropertiesFromHandle(to: *mut u32, _: u64) -> i32 {
        std::ptr::copy_nonoverlapping([1u32, 2, 1, 0, 7, 7, 0, 0].as_ptr(), to, 8);
        0
    }
    unsafe extern "C" fn cuMemExportToShareableHandle(
        to: *mut u64,
        memory: u64,
        kind: u32,
        _: u64,
    ) -> i32 {
        if kind != 2 {
            return 1;
        }
        *to = memory + 7;
        0
    }
    unsafe extern "C" fn cuMemImportFromShareableHandle(to: *mut u64, from: u64, kind: u32) -> i32 {
        if kind != 2 {
            return 1;
        }
        *to = from - 7 + 0x1_0000_0000;
        0
    }
    unsafe extern "C" fn cuDeviceGetAttribute(to: *mut i32, which: u32, _: i32) -> i32 {
        *to = i32::from([104, 105, 119, 125].contains(&which));
        0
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
            cuModuleGetFunction cuModuleUnload cuFuncGetParamInfo cuKernelGetParamInfo cuLaunchKernel cuStreamCreate
            cuStreamSynchronize cuStreamDestroy_v2 cuEventCreate cuEventRecord cuEventSynchronize
            cuEventQuery cuEventDestroy_v2 cuLaunchHostFunc cuIpcGetMemHandle
            cuIpcOpenMemHandle_v2 cuIpcGetEventHandle cuIpcOpenEventHandle cuMemCreate
            cuMemRelease cuMemGetAllocationPropertiesFromHandle cuMemExportToShareableHandle
            cuMemImportFromShareableHandle cuDeviceGetAttribute
        )
    }
}

/// The runtime, which knows a program's kernels by the addresses the program has for them.
pub mod runtime {
    use super::*;

    #[derive(Default)]
    pub struct Known {
        /// The code of each part, and whether all of it was registered.
        pub parts: Vec<(u64, bool)>,
        /// Each with its part, which it goes with.
        pub kernels: BTreeMap<u64, (u64, String)>,
        pub variables: BTreeMap<u64, (String, usize)>,
        pub removed: Vec<u64>,
        /// What a thread hears that wants a device.
        pub refuses: i32,
    }

    pub static KNOWN: Mutex<Known> = Mutex::new(Known {
        parts: Vec::new(),
        kernels: BTreeMap::new(),
        variables: BTreeMap::new(),
        removed: Vec::new(),
        refuses: 0,
    });

    unsafe extern "C" fn cudaGetDeviceCount(count: *mut i32) -> i32 {
        *count = 1;
        0
    }
    unsafe extern "C" fn cudaGetDevice(device: *mut i32) -> i32 {
        *device = 0;
        0
    }
    unsafe extern "C" fn cudaSetDevice(device: i32) -> i32 {
        let refuses = locked(&KNOWN).refuses;
        if refuses != 0 || device != 0 {
            return refuses.max(101 * i32::from(device != 0));
        }
        driver::set_current(driver::CONTEXT);
        0
    }
    unsafe extern "C" fn cudaRuntimeGetVersion(version: *mut i32) -> i32 {
        *version = 12060;
        0
    }
    unsafe extern "C" fn cudaGetErrorString(error: i32) -> *const i8 {
        match error {
            0 => c"no error",
            _ => c"some error of the runtime",
        }
        .as_ptr()
        .cast()
    }

    unsafe extern "C" fn __cudaRegisterFatBinary(wrapper: *const u64) -> u64 {
        assert_eq!(wrapper.read(), 0x4662_43b1 | 1 << 32);
        let code = wrapper.add(1).read();
        assert_eq!((code as *const u32).read(), 0xba55_ed50);
        let mut known = locked(&KNOWN);
        known.parts.push((code, false));
        known.parts.len() as u64
    }
    unsafe extern "C" fn __cudaRegisterFatBinaryEnd(part: u64) {
        locked(&KNOWN).parts[part as usize - 1].1 = true;
    }
    unsafe extern "C" fn __cudaUnregisterFatBinary(part: u64) {
        let mut known = locked(&KNOWN);
        known.kernels.retain(|_, (of, _)| *of != part);
        known.removed.push(part);
    }
    unsafe extern "C" fn __cudaRegisterFunction(
        part: u64,
        key: u64,
        _: u64,
        name: *const i8,
        _: i32,
        _: u64,
        _: u64,
        _: u64,
        _: u64,
        _: u64,
    ) {
        let mut known = locked(&KNOWN);
        assert!(!known.parts[part as usize - 1].1);
        let name = CStr::from_ptr(name.cast()).to_string_lossy().into_owned();
        known.kernels.insert(key, (part, name));
    }
    unsafe extern "C" fn __cudaRegisterVar(
        _: u64,
        key: u64,
        _: u64,
        name: *const i8,
        _: i32,
        size: usize,
        _: i32,
        _: i32,
    ) {
        let name = CStr::from_ptr(name.cast()).to_string_lossy().into_owned();
        locked(&KNOWN).variables.insert(key, (name, size));
    }
    unsafe extern "C" fn cudaGetFuncBySymbol(to: *mut u64, key: u64) -> i32 {
        *to = match (locked(&KNOWN).kernels.get(&key)).map(|(_, name)| name.as_str()) {
            Some("add") => driver::ADD,
            Some("hold") => driver::HOLD,
            _ => return 98,
        };
        0
    }
    /// The device runs a kernel by the same number here.
    unsafe extern "C" fn cudaGetKernel(to: *mut u64, key: u64) -> i32 {
        cudaGetFuncBySymbol(to, key)
    }
    unsafe extern "C" fn cudaGetSymbolAddress(to: *mut u64, key: u64) -> i32 {
        if !locked(&KNOWN).variables.contains_key(&key) {
            return 13;
        }
        *to = 0x7000;
        0
    }
    unsafe extern "C" fn cudaGetSymbolSize(to: *mut usize, key: u64) -> i32 {
        *to = locked(&KNOWN).variables[&key].1;
        0
    }

    pub fn find(name: &'static str) -> *const () {
        macro_rules! among {
            ($($known:ident)*) => {
                match name {
                    $(stringify!($known) => $known as *const (),)*
                    _ => std::ptr::null(),
                }
            };
        }
        among!(
            cudaGetDeviceCount cudaGetDevice cudaSetDevice cudaRuntimeGetVersion
            cudaGetErrorString __cudaRegisterFatBinary __cudaRegisterFatBinaryEnd
            __cudaUnregisterFatBinary __cudaRegisterFunction __cudaRegisterVar
            cudaGetFuncBySymbol cudaGetKernel cudaGetSymbolAddress cudaGetSymbolSize
        )
    }
}

/// cuBLAS, as far as the tests go: a product and a sum of products, with numbers of the program's or
/// of the device's, both done by the device in its order.
pub mod blas {
    use super::*;

    const HANDLE: u64 = 0x6_0000;
    const PRODUCT: u64 = 0x6_1000;
    const LAYOUT: u64 = 0x6_2000;

    #[derive(Default)]
    struct Known {
        /// Whether the numbers are the device's, for the handle and for a product.
        there: bool,
        product: u32,
        stream: u64,
    }

    static KNOWN: Mutex<Known> = Mutex::new(Known {
        there: false,
        product: 0,
        stream: 0,
    });

    /// The stream the handle was given.
    pub fn stream() -> u64 {
        locked(&KNOWN).stream
    }

    /// A number at `at`, read by the device when it comes to it, or now when it is the program's.
    fn number(at: u64, there: bool) -> Box<dyn Fn() -> f32 + Send> {
        assert_eq!(driver::reaches(at, 4), there, "whose number it is");
        if there {
            return Box::new(move || unsafe { (at as *const f32).read() });
        }
        let now = unsafe { (at as *const f32).read_unaligned() };
        Box::new(move || now)
    }

    unsafe fn product(
        [m, n, k]: [i32; 3],
        (alpha, alpha_there): (u64, bool),
        [a, b, c]: [u64; 3],
        (beta, beta_there): (u64, bool),
    ) -> i32 {
        let [m, n, k] = [m, n, k].map(|size| size as usize);
        for (at, len) in [(a, m * k), (b, k * n), (c, m * n)] {
            if !driver::reaches(at, len as u64 * 4) {
                return 13;
            }
        }
        let (alpha, beta) = (number(alpha, alpha_there), number(beta, beta_there));
        driver::give(Box::new(move || unsafe {
            let [a, b] = [a as *const f32, b as *const f32];
            for column in 0..n {
                for row in 0..m {
                    let each =
                        (0..k).map(|at| a.add(row + at * m).read() * b.add(at + column * k).read());
                    let to = (c as *mut f32).add(row + column * m);
                    to.write(alpha() * each.sum::<f32>() + beta() * to.read());
                }
            }
        }))
    }

    unsafe extern "C" fn cublasCreate_v2(handle: *mut u64) -> i32 {
        *handle = HANDLE;
        0
    }
    unsafe extern "C" fn cublasDestroy_v2(_: u64) -> i32 {
        locked(&KNOWN).there = false;
        0
    }
    unsafe extern "C" fn cublasSetPointerMode_v2(_: u64, mode: u32) -> i32 {
        locked(&KNOWN).there = mode == 1;
        0
    }
    unsafe extern "C" fn cublasSetStream_v2(_: u64, stream: u64) -> i32 {
        locked(&KNOWN).stream = stream;
        0
    }
    unsafe extern "C" fn cublasSgemm_v2(
        _: u64,
        _: u32,
        _: u32,
        m: i32,
        n: i32,
        k: i32,
        alpha: u64,
        a: u64,
        lda: i32,
        b: u64,
        ldb: i32,
        beta: u64,
        c: u64,
        ldc: i32,
    ) -> i32 {
        if (lda, ldb, ldc) != (m, k, m) {
            return 7;
        }
        let there = locked(&KNOWN).there;
        product([m, n, k], (alpha, there), [a, b, c], (beta, there))
    }
    unsafe extern "C" fn cublasGemmEx(
        _: u64,
        _: u32,
        _: u32,
        m: i32,
        n: i32,
        k: i32,
        alpha: u64,
        a: u64,
        a_kind: u32,
        _: i32,
        b: u64,
        _: u32,
        _: i32,
        beta: u64,
        c: u64,
        _: u32,
        _: i32,
        compute: u32,
        algorithm: u32,
    ) -> i32 {
        assert_eq!((a_kind, compute, algorithm), (0, 68, 0));
        let there = locked(&KNOWN).there;
        product([m, n, k], (alpha, there), [a, b, c], (beta, there))
    }
    unsafe extern "C" fn cublasSdot_v2(
        _: u64,
        n: i32,
        x: u64,
        _: i32,
        y: u64,
        _: i32,
        result: u64,
    ) -> i32 {
        let there = locked(&KNOWN).there;
        assert_eq!(driver::reaches(result, 4), there, "whose number it is");
        let work = move || unsafe {
            let [x, y] = [x as *const f32, y as *const f32];
            let each = (0..n as usize).map(|at| x.add(at).read() * y.add(at).read());
            (result as *mut f32).write(each.sum());
        };
        driver::give(Box::new(work));
        // The program looks at its own as soon as the call returns.
        if there {
            0
        } else {
            driver::all()
        }
    }
    unsafe extern "C" fn cublasLtMatmulDescCreate(to: *mut u64, _: u32, _: u32) -> i32 {
        locked(&KNOWN).product = 0;
        *to = PRODUCT;
        0
    }
    unsafe extern "C" fn cublasLtMatmulDescDestroy(_: u64) -> i32 {
        0
    }
    unsafe extern "C" fn cublasLtMatmulDescSetAttribute(
        _: u64,
        which: u32,
        value: *const u32,
        size: usize,
    ) -> i32 {
        if which == 2 {
            assert_eq!(size, 4);
            locked(&KNOWN).product = *value;
        }
        0
    }
    unsafe extern "C" fn cublasLtMatrixLayoutCreate(
        to: *mut u64,
        _: u32,
        rows: u64,
        columns: u64,
        _: i64,
    ) -> i32 {
        *to = LAYOUT + (rows << 32 | columns << 48);
        0
    }
    unsafe extern "C" fn cublasLtMatmul(
        _: u64,
        _: u64,
        alpha: u64,
        a: u64,
        a_layout: u64,
        b: u64,
        b_layout: u64,
        beta: u64,
        c: u64,
        _: u64,
        d: u64,
        _: u64,
        algorithm: u64,
        _: u64,
        _: usize,
        _: u64,
    ) -> i32 {
        assert_eq!((c, algorithm), (d, 0));
        let sizes = |layout: u64| ((layout >> 32 & 0xffff) as i32, (layout >> 48) as i32);
        let ((m, k), (_, n)) = (sizes(a_layout), sizes(b_layout));
        let (alpha_there, beta_there) = match locked(&KNOWN).product {
            0 => (false, false),
            4 => (true, false),
            _ => (true, true),
        };
        product(
            [m, n, k],
            (alpha, alpha_there),
            [a, b, c],
            (beta, beta_there),
        )
    }

    pub fn find(name: &'static str) -> *const () {
        macro_rules! among {
            ($($known:ident)*) => {
                match name {
                    $(stringify!($known) => $known as *const (),)*
                    _ => std::ptr::null(),
                }
            };
        }
        among!(
            cublasCreate_v2 cublasDestroy_v2 cublasSetPointerMode_v2 cublasSetStream_v2
            cublasSgemm_v2 cublasGemmEx cublasSdot_v2 cublasLtMatmulDescCreate
            cublasLtMatmulDescDestroy cublasLtMatmulDescSetAttribute cublasLtMatrixLayoutCreate
            cublasLtMatmul
        )
    }
}

/// cuDNN, as far as the tests go: a convolution with one number for a filter, a graph that multiplies by
/// a number it has by its value, and what looks at how a tensor, a loss and a network are described.
pub mod dnn {
    use super::*;

    /// What was said of a descriptor: which function said it, and the numbers.
    type Said = BTreeMap<&'static str, Vec<i64>>;

    /// The descriptors that are there.
    static THERE: Mutex<BTreeMap<u64, Said>> = Mutex::new(BTreeMap::new());
    /// The streams that handles were given, one after the other.
    pub static STREAMS: Mutex<Vec<u64>> = Mutex::new(Vec::new());
    /// What the last convolution was told.
    pub static LAST: Mutex<Vec<Said>> = Mutex::new(Vec::new());

    /// How many descriptors there are.
    pub fn there() -> usize {
        locked(&THERE).len()
    }

    unsafe extern "C" fn create(to: *mut u64) -> i32 {
        static NEXT: AtomicU64 = AtomicU64::new(0x7_0000);
        let one = NEXT.fetch_add(0x10, Ordering::SeqCst);
        locked(&THERE).insert(one, Said::new());
        *to = one;
        0
    }
    unsafe extern "C" fn destroy(one: u64) -> i32 {
        locked(&THERE).remove(&one).map_or(2000, |_| 0)
    }
    fn said(one: u64) -> Said {
        locked(&THERE).get(&one).cloned().unwrap_or_default()
    }
    fn say(one: u64, what: &'static str, numbers: Vec<i64>) -> i32 {
        match locked(&THERE).get_mut(&one) {
            Some(said) => said.insert(what, numbers).map_or(0, |_| 0),
            None => 2000,
        }
    }
    unsafe fn list(from: *const i32, count: i32) -> Vec<i64> {
        let list = std::slice::from_raw_parts(from, count as usize);
        list.iter().map(|&one| i64::from(one)).collect()
    }

    unsafe extern "C" fn cudnnSetStream(_: u64, stream: u64) -> i32 {
        locked(&STREAMS).push(stream);
        0
    }
    unsafe extern "C" fn cudnnSetTensorNdDescriptor(
        one: u64,
        kind: u32,
        count: i32,
        sizes: *const i32,
        strides: *const i32,
    ) -> i32 {
        if kind > 16 {
            return 2000;
        }
        let numbers = [list(sizes, count), list(strides, count)].concat();
        say(one, "tensor", [vec![i64::from(kind)], numbers].concat())
    }
    unsafe extern "C" fn cudnnGetTensorNdDescriptor(
        one: u64,
        room: i32,
        kind: *mut i32,
        count: *mut i32,
        sizes: *mut i32,
        strides: *mut i32,
    ) -> i32 {
        let said = said(one).remove("tensor").unwrap();
        let dimensions = (said.len() - 1) / 2;
        assert!(dimensions <= room as usize);
        (*kind, *count) = (said[0] as i32, dimensions as i32);
        for at in 0..dimensions {
            *sizes.add(at) = said[1 + at] as i32;
            *strides.add(at) = said[1 + dimensions + at] as i32;
        }
        0
    }
    unsafe extern "C" fn cudnnSetFilterNdDescriptor(
        one: u64,
        kind: u32,
        format: u32,
        count: i32,
        sizes: *const i32,
    ) -> i32 {
        let numbers = vec![i64::from(kind), i64::from(format)];
        say(one, "filter", [numbers, list(sizes, count)].concat())
    }
    unsafe extern "C" fn cudnnSetConvolutionNdDescriptor(
        one: u64,
        count: i32,
        padding: *const i32,
        strides: *const i32,
        dilation: *const i32,
        mode: u32,
        kind: u32,
    ) -> i32 {
        let mut numbers = vec![i64::from(mode), i64::from(kind)];
        for from in [padding, strides, dilation] {
            numbers.extend(list(from, count));
        }
        say(one, "convolution", numbers)
    }
    unsafe extern "C" fn cudnnSetConvolutionGroupCount(one: u64, count: i32) -> i32 {
        say(one, "groups", vec![i64::from(count)])
    }
    unsafe extern "C" fn cudnnSetConvolutionMathType(one: u64, kind: u32) -> i32 {
        say(one, "math", vec![i64::from(kind)])
    }
    unsafe extern "C" fn cudnnSetActivationDescriptor(
        one: u64,
        mode: u32,
        no_number: u32,
        coefficient: f64,
    ) -> i32 {
        let numbers = vec![i64::from(mode), i64::from(no_number), coefficient as i64];
        say(one, "activation", numbers)
    }

    /// The device has `y[..count] = alpha * x[..count] * w[0] + beta * y[..count]`.
    unsafe fn scale([x, w, y]: [u64; 3], count: usize, alpha: f32, beta: f32) -> i32 {
        for (at, count) in [(x, count), (w, 1), (y, count)] {
            assert!(driver::reaches(at, count as u64 * 4));
        }
        driver::give(Box::new(move || unsafe {
            let [x, w, y] = [x, w, y].map(|at| at as *mut f32);
            for at in 0..count {
                let one = alpha * x.add(at).read() * w.read() + beta * y.add(at).read();
                y.add(at).write(one);
            }
        }))
    }

    unsafe extern "C" fn cudnnConvolutionForward(
        _: u64,
        alpha: *const f32,
        of_x: u64,
        x: u64,
        of_w: u64,
        w: u64,
        of_convolution: u64,
        _: u32,
        _: u64,
        _: usize,
        beta: *const f32,
        of_y: u64,
        y: u64,
    ) -> i32 {
        let told = [of_x, of_w, of_convolution, of_y].map(said);
        let count = told[0]["tensor"][1..5].iter().product::<i64>();
        *locked(&LAST) = told.to_vec();
        scale([x, w, y], count as usize, *alpha, *beta)
    }
    unsafe extern "C" fn cudnnBatchNormalizationForwardInference(
        _: u64,
        _: u32,
        alpha: *const f64,
        beta: *const f64,
        _: u64,
        _: u64,
        of_y: u64,
        _: u64,
        _: u64,
        _: u64,
        _: u64,
        _: u64,
        _: u64,
        epsilon: f64,
    ) -> i32 {
        // Doubles, and nothing said of the result.
        assert_eq!(
            (*alpha, beta.is_null(), of_y, epsilon),
            (0.1, true, 0, 1e-5)
        );
        3003
    }
    unsafe extern "C" fn cudnnCTCLoss(
        _: u64,
        _: u64,
        _: u64,
        labels: *const i32,
        label_lengths: *const i32,
        input_lengths: *const i32,
        _: u64,
        _: u64,
        _: u64,
        _: u32,
        _: u64,
        _: u64,
        _: usize,
    ) -> i32 {
        assert_eq!(list(labels, 5), [5, 6, 7, 8, 9]);
        assert_eq!(list(label_lengths, 2), [2, 3]);
        assert_eq!(list(input_lengths, 2), [10, 11]);
        0
    }
    unsafe extern "C" fn cudnnGetRNNWeightParams(
        _: u64,
        _: u64,
        layer: i32,
        size: usize,
        space: u64,
        linear: i32,
        matrix: u64,
        matrix_at: *mut u64,
        bias: u64,
        bias_at: *mut u64,
    ) -> i32 {
        assert_eq!((layer, size, linear), (1, 64, 2));
        (*matrix_at, *bias_at) = (space + 16, space + 48);
        say(matrix, "tensor", vec![0, 1, 3, 4, 12, 4, 1]);
        say(bias, "tensor", vec![0, 4, 1])
    }

    unsafe extern "C" fn cudnnBackendCreateDescriptor(kind: u32, to: *mut u64) -> i32 {
        create(to);
        say(*to, "kind", vec![i64::from(kind)])
    }
    unsafe extern "C" fn cudnnBackendFinalize(one: u64) -> i32 {
        say(one, "whole", Vec::new())
    }
    unsafe extern "C" fn cudnnBackendSetAttribute(
        one: u64,
        attribute: u32,
        kind: u32,
        count: i64,
        values: *const i64,
    ) -> i32 {
        let what = match (attribute, kind) {
            (1000, 3) => "ids",
            (1001, 6) => "pointers",
            (1003, 6) => "workspace",
            (400, 0) => "handle",
            (401, 15) => "engine",
            _ => return 2010,
        };
        let values = std::slice::from_raw_parts(values, count as usize);
        say(one, what, values.to_vec())
    }
    unsafe extern "C" fn cudnnBackendGetAttribute(
        one: u64,
        attribute: u32,
        _: u32,
        room: i64,
        count: *mut i64,
        values: *mut u64,
    ) -> i32 {
        assert_eq!(attribute, 202, "the results of the heuristics");
        *count = 1;
        // The library fills in the descriptor it is given.
        match (room, said(one).is_empty()) {
            (0, _) => 0,
            (_, true) => 2004,
            _ => say(*values, "whole", Vec::new()),
        }
    }
    unsafe extern "C" fn cudnnBackendExecute(_: u64, plan: u64, pack: u64) -> i32 {
        let (plan, pack) = (said(plan), said(pack));
        assert!(plan.contains_key("whole") && pack.contains_key("whole"));
        let at = |id: i64| {
            let place = pack["ids"].iter().position(|&one| one == id).unwrap();
            pack["pointers"][place] as u64
        };
        let number = at(9);
        assert!(!driver::reaches(number, 4), "the number is the program's");
        assert_eq!(pack["workspace"].len(), 1);
        scale([at(5), at(6), at(7)], 4, *(number as *const f32), 0.)
    }
    unsafe extern "C" fn cudnnGetCudartVersion() -> usize {
        120_800
    }
    unsafe extern "C" fn cudnnGetLastErrorString(to: *mut u8, room: usize) {
        let text = b"a shape that is none\0";
        assert!(room >= text.len());
        std::ptr::copy_nonoverlapping(text.as_ptr(), to, text.len());
    }

    pub fn find(name: &'static str) -> *const () {
        let create = create as *const ();
        let destroy = destroy as *const ();
        macro_rules! among {
            ($($known:ident)*) => {
                match name {
                    "cudnnCreate" => create,
                    "cudnnDestroy" | "cudnnBackendDestroyDescriptor" => destroy,
                    _ if name.starts_with("cudnnCreate") => create,
                    _ if name.starts_with("cudnnDestroy") => destroy,
                    $(stringify!($known) => $known as *const (),)*
                    _ => std::ptr::null(),
                }
            };
        }
        among!(
            cudnnSetStream cudnnSetTensorNdDescriptor cudnnGetTensorNdDescriptor
            cudnnSetFilterNdDescriptor cudnnSetConvolutionNdDescriptor
            cudnnSetConvolutionGroupCount cudnnSetConvolutionMathType
            cudnnSetActivationDescriptor cudnnConvolutionForward
            cudnnBatchNormalizationForwardInference cudnnCTCLoss cudnnGetRNNWeightParams
            cudnnBackendCreateDescriptor cudnnBackendFinalize cudnnBackendSetAttribute
            cudnnBackendGetAttribute cudnnBackendExecute cudnnGetCudartVersion
            cudnnGetLastErrorString
        )
    }
}

/// cuFFT, cuSPARSE and cuSOLVER, as far as the tests go: what each of them is told, and work that the
/// device does in its order.
pub mod math {
    use super::*;

    pub static STREAMS: Mutex<Vec<(u64, u64)>> = Mutex::new(Vec::new());
    /// Whether the numbers of cuSPARSE's calls are the device's.
    static THERE: Mutex<bool> = Mutex::new(false);

    unsafe extern "C" fn cufftXtMakePlanMany(
        plan: i32,
        rank: i32,
        n: *const i64,
        inembed: *const i64,
        _: i64,
        _: i64,
        _: u32,
        onembed: *const i64,
        _: i64,
        _: i64,
        _: u32,
        batch: i64,
        size: *mut usize,
        _: u32,
    ) -> i32 {
        assert_eq!((plan, batch), (7, 3));
        assert_eq!(std::slice::from_raw_parts(n, rank as usize), [4, 8]);
        assert!(inembed.is_null() && onembed.is_null());
        *size = 640;
        0
    }
    unsafe extern "C" fn cufftCreate(plan: *mut i32) -> i32 {
        *plan = 7;
        0
    }
    unsafe extern "C" fn cufftDestroy(plan: i32) -> i32 {
        i32::from(plan != 7)
    }
    unsafe extern "C" fn cufftSetStream(plan: i32, stream: u64) -> i32 {
        locked(&STREAMS).push((plan as u64, stream));
        0
    }
    /// Each number doubled, or halved on the way back.
    unsafe extern "C" fn cufftXtExec(_: i32, from: u64, to: u64, direction: i32) -> i32 {
        assert!(driver::reaches(from, 16) && driver::reaches(to, 16));
        let factor = if direction == -1 { 2. } else { 0.5 };
        driver::give(Box::new(move || unsafe {
            for at in 0..4 {
                let one = (from as *const f32).add(at).read();
                (to as *mut f32).add(at).write(one * factor);
            }
        }))
    }

    unsafe extern "C" fn one(to: *mut u64) -> i32 {
        static NEXT: AtomicU64 = AtomicU64::new(0x9_0000);
        *to = NEXT.fetch_add(0x10, Ordering::SeqCst);
        0
    }
    unsafe extern "C" fn gone(_: u64) -> i32 {
        0
    }
    unsafe extern "C" fn cusparseCreateCsr(
        to: *mut u64,
        rows: i64,
        columns: i64,
        count: i64,
        offsets: u64,
        places: u64,
        values: u64,
        _: u32,
        _: u32,
        _: u32,
        _: u32,
    ) -> i32 {
        assert_eq!((rows, columns, count), (2, 2, 3));
        assert!([offsets, places, values]
            .iter()
            .all(|&at| driver::reaches(at, 8)));
        one(to)
    }
    unsafe extern "C" fn cusparseCreateDnVec(to: *mut u64, _: i64, _: u64, _: u32) -> i32 {
        one(to)
    }
    unsafe extern "C" fn cusparseSetPointerMode(_: u64, mode: u32) -> i32 {
        *locked(&THERE) = mode == 1;
        0
    }
    unsafe extern "C" fn cusparseSpMV(
        _: u64,
        _: u32,
        alpha: *const f64,
        _: u64,
        _: u64,
        beta: *const f64,
        _: u64,
        kind: u32,
        _: u32,
        _: u64,
    ) -> i32 {
        for at in [alpha, beta] {
            assert_eq!(
                driver::reaches(at as u64, 8),
                *locked(&THERE),
                "whose number it is"
            );
        }
        // Doubles, and complex ones, which are two.
        assert_eq!((*alpha, *beta), (1.5, 2.5));
        assert!(kind == 1 || (kind == 5 && *alpha.add(1) == -1.5));
        0
    }
    unsafe extern "C" fn cusparseXcsrgeam2Nnz(
        _: u64,
        _: i32,
        _: i32,
        _: u64,
        _: i32,
        _: u64,
        _: u64,
        _: u64,
        _: i32,
        _: u64,
        _: u64,
        _: u64,
        _: u64,
        count: *mut i32,
        _: u64,
    ) -> i32 {
        *count = 11;
        0
    }

    unsafe extern "C" fn cusolverDnXsyevd(
        _: u64,
        _: u64,
        _: u32,
        _: u32,
        n: i64,
        _: u32,
        matrix: u64,
        _: i64,
        _: u32,
        _: u64,
        _: u32,
        _: u64,
        _: usize,
        room: *mut u8,
        size: usize,
        _: u64,
    ) -> i32 {
        assert!(n == 3 && driver::reaches(matrix, 36));
        if size == 0 {
            assert!(room.is_null());
            return 6;
        }
        // All of it is the function's to write.
        room.write_bytes(0xff, size);
        0
    }
    unsafe extern "C" fn cusolverDnSgesvdaStridedBatched(
        _: u64,
        _: u32,
        _: i32,
        _: i32,
        _: i32,
        _: u64,
        _: i32,
        _: i64,
        _: u64,
        _: i64,
        _: u64,
        _: i32,
        _: i64,
        _: u64,
        _: i32,
        _: i64,
        _: u64,
        _: i32,
        _: u64,
        norms: *mut f64,
        batches: i32,
    ) -> i32 {
        for at in 0..batches as usize {
            norms.add(at).write(at as f64 + 0.25);
        }
        0
    }

    pub fn find(name: &'static str) -> *const () {
        macro_rules! among {
            ($($known:ident)*) => {
                match name {
                    "cusparseCreate" | "cusparseCreateMatDescr" | "cusolverDnCreate"
                    | "cusolverDnCreateParams" => one as *const (),
                    "cusparseDestroy" | "cusparseDestroySpMat" | "cusparseDestroyDnVec"
                    | "cusparseDestroyMatDescr" | "cusolverDnDestroy"
                    | "cusolverDnDestroyParams" => gone as *const (),
                    $(stringify!($known) => $known as *const (),)*
                    _ => std::ptr::null(),
                }
            };
        }
        among!(
            cufftCreate cufftDestroy cufftSetStream cufftXtMakePlanMany cufftXtExec
            cusparseCreateCsr cusparseCreateDnVec cusparseSetPointerMode cusparseSpMV
            cusparseXcsrgeam2Nnz cusolverDnXsyevd cusolverDnSgesvdaStridedBatched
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
