//! The process that has the driver's library for one program of the guest.
//!
//! [`crate::service`] starts it and hands it the program's connections and the memory the
//! program lends, over its standard input. It ends when the program does, or when the service
//! does. Whatever goes wrong with the driver goes wrong in here.
//!
//! What the driver writes to standard output and standard error is the program's: a kernel that
//! prints has the driver do so. It is kept and given to the program with the answer of the call
//! that waited for the kernel ([`Program::printed`]). This process's own lines go to the standard
//! error it was started with.

use crate::published::{Came, Fetching};
use crate::serve::{serve, Library as Calls, Order};
use crate::service::{
    ANSWER, CUDA_LIBRARY, DONE, FILE, FIND, HEAD, LINE, NVML_LIBRARY, SHARE, UNSHARE,
};
use crate::ROOM;
use crate::{cuda, nvml, published, word_at, Contents, Memory, Opened, Program};
use dsl_cuda_calls::generate::{ERRORS, OUTPUT};
use dsl_cuda_calls::ring::{Bell, Region, REGION};
use dsl_cuda_calls::{
    variables, Ask, Hello, Library, LineKind, Package, Shared, HANDLE as NAME, LONGEST_ENVIRONMENT,
    TAKEN,
};
use dsx_files::lent_file::{BorrowedFile, LentFile, MappedFile};
use dsx_memory::{Borrowed, Lent};
use dsx_process::pipe::{first_of, wide, Pipe, Under};
use std::collections::BTreeMap;
use std::ffi::{c_char, c_int, CString};
use std::fs::File;
use std::io::{self, Read, Write};
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::{AsHandle, FromRawHandle, IntoRawHandle, OwnedHandle};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock};
use windows_sys::Win32::Foundation::{HANDLE, HMODULE};
use windows_sys::Win32::System::Console::{SetStdHandle, STD_ERROR_HANDLE, STD_OUTPUT_HANDLE};
use windows_sys::Win32::System::LibraryLoader::{
    GetProcAddress, LoadLibraryExW, LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR, LOAD_LIBRARY_SEARCH_SYSTEM32,
};
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, OpenProcess, TerminateProcess, PROCESS_DUP_HANDLE,
};

extern "C" {
    fn _putenv_s(name: *const c_char, value: *const c_char) -> c_int;
    fn _open_osfhandle(handle: isize, flags: c_int) -> c_int;
    fn _dup2(from: c_int, to: c_int) -> c_int;
}

fn locked<T>(what: &Mutex<T>) -> MutexGuard<'_, T> {
    what.lock().unwrap_or_else(|held| held.into_inner())
}

/// Ends this process at once. What is under way on the device is the driver's to end, and nobody
/// waits for it.
fn end(code: u32) -> ! {
    // SAFETY: this process, which nothing here has to be left tidy for.
    unsafe { TerminateProcess(GetCurrentProcess(), code) };
    std::process::exit(code as i32)
}

/// What the driver writes to one of the standard files.
struct Printed {
    pipe: Pipe,
    kept: Mutex<Vec<u8>>,
}

impl Printed {
    /// Has everything of this process's that writes to standard file `number` write here.
    fn new(number: c_int) -> io::Result<Self> {
        let name = format!(r"\\.\pipe\dsl-cuda-{}-printed-{number}", std::process::id());
        let (pipe, theirs) = Pipe::pair(&name, ROOM)?;
        let which = if number == 1 {
            STD_OUTPUT_HANDLE
        } else {
            STD_ERROR_HANDLE
        };
        // For a C library that comes with the driver, and for the one of the host. The file is
        // the C library's from here on, and stays as long as the process.
        // SAFETY: a file of this process's own, and numbers.
        unsafe {
            let handle = theirs.into_raw_handle();
            if SetStdHandle(which, handle.cast()) == 0 {
                return Err(io::Error::last_os_error());
            }
            let file = _open_osfhandle(handle as isize, 0);
            if file < 0 || _dup2(file, number) != 0 {
                return Err(io::Error::last_os_error());
            }
        }
        Ok(Self {
            pipe,
            kept: Mutex::default(),
        })
    }

    /// Takes in what was written so far, and says whether there is anything.
    fn gather(&self) -> bool {
        let mut kept = locked(&self.kept);
        loop {
            let waiting = self.pipe.waiting();
            if waiting == 0 {
                return !kept.is_empty();
            }
            let had = kept.len();
            kept.resize(had + waiting, 0);
            let read = (&self.pipe).read(&mut kept[had..]).unwrap_or(0);
            kept.truncate(had + read);
            if read == 0 {
                return !kept.is_empty();
            }
        }
    }
}

/// Memory the program lent, as this process has it.
struct Loan {
    /// Unmapped before the service is told.
    memory: Option<Borrowed>,
    number: u64,
    this: Arc<This>,
}

impl Memory for Loan {
    fn at(&self) -> u64 {
        self.memory.as_ref().map_or(0, |it| it.as_ptr() as u64)
    }

    fn len(&self) -> u64 {
        self.memory.as_ref().map_or(0, |it| it.len() as u64)
    }
}

impl Drop for Loan {
    fn drop(&mut self) {
        self.memory = None;
        self.this.done(self.number);
    }
}

/// A part of a file the program lent, as this process reads it.
struct FileLoan {
    /// Closed before the service is told, which the next one does.
    file: BorrowedFile,
    _done: FileDone,
}

/// Tells the service that the file of a loan is closed here.
struct FileDone {
    number: u64,
    this: Arc<This>,
}

impl Drop for FileDone {
    fn drop(&mut self) {
        self.this.done(self.number);
    }
}

/// The same before it is opened, for as many reads at a time as who uses it says.
struct FileCame {
    lent: LentFile,
    lender: Option<Arc<OwnedHandle>>,
    done: FileDone,
}

/// A part of a file the program lent, as memory of this process.
struct View {
    /// Unmapped before the service is told.
    view: MappedFile,
    _done: FileDone,
}

impl Memory for View {
    fn at(&self) -> u64 {
        self.view.as_ptr() as u64
    }

    fn len(&self) -> u64 {
        self.view.len()
    }
}

impl Contents for FileLoan {
    fn before(&self, at: u64) -> usize {
        self.file.before(at)
    }

    unsafe fn begin(
        &mut self,
        piece: usize,
        at: u64,
        into: *mut u8,
        room: usize,
    ) -> io::Result<()> {
        // SAFETY: the caller's contract.
        unsafe { self.file.begin(piece, at, into, room) }
    }

    fn end(&mut self, piece: usize, at: u64) -> io::Result<usize> {
        self.file.end(piece, at).map(|(_, count)| count)
    }
}

/// The memory the program lent, by where it begins and how long it is.
type Loans = BTreeMap<(u64, u64), Vec<Option<Loan>>>;

/// This process.
struct This {
    /// Where the service hears of loans that are over, and is asked about what programs share.
    service: Mutex<File>,
    /// What it answers, one question at a time.
    told: Mutex<Receiver<Vec<u8>>>,
    /// Where this process's own lines go.
    log: Mutex<File>,
    output: Printed,
    errors: Printed,
    /// What came and nobody asked for yet, by address and length. `None` could not be had.
    loans: Mutex<Loans>,
    came: Condvar,
    /// The files, in the same way.
    files: Mutex<BTreeMap<(u64, u64), Vec<FileCame>>>,
    file_came: Condvar,
    /// Where NVIDIA's libraries are that were fetched.
    store: PathBuf,
    /// Those that are on their way, by name, and how far each was the last time.
    fetching: Mutex<BTreeMap<&'static str, (Arc<Fetching>, u64)>>,
    /// The program's line, and the answers that come over it, one question at a time.
    line: OnceLock<Pipe>,
    answers: Mutex<Receiver<u64>>,
    order: Order,
    library: OnceLock<Loaded>,
}

/// What the lines of this process call.
enum Loaded {
    Cuda(Arc<cuda::Process>),
    Nvml(Arc<nvml::Process>),
}

impl Program for This {
    fn lent(&self, address: u64, len: u64) -> Option<Arc<dyn Memory>> {
        let mut loans = locked(&self.loans);
        loop {
            if let Some(these) = loans.get_mut(&(address, len)) {
                let loan = these.pop();
                if these.is_empty() {
                    loans.remove(&(address, len));
                }
                let loan = loan.flatten()?;
                return Some(Arc::new(loan));
            }
            // What is lent comes, or the program's line ends and this process with it.
            loans = self
                .came
                .wait(loans)
                .unwrap_or_else(|held| held.into_inner());
        }
    }

    fn lent_file(&self, address: u64, len: u64, pieces: usize) -> Option<Box<dyn Contents>> {
        let FileCame { lent, lender, done } = self.file(address, len)?;
        let file = match &lender {
            Some(lender) => BorrowedFile::new(&lent, lender.as_handle(), pieces),
            None => Err(io::ErrorKind::NotConnected.into()),
        };
        match file {
            Ok(file) => Some(Box::new(FileLoan { file, _done: done })),
            Err(error) => {
                self.say(&format!("a file a program lent cannot be read: {error}"));
                None
            }
        }
    }

    fn lent_view(&self, address: u64, len: u64) -> Option<Arc<dyn Memory>> {
        let FileCame { lent, lender, done } = self.file(address, len)?;
        let view = match &lender {
            Some(lender) => MappedFile::new(&lent, lender.as_handle()),
            None => Err(io::ErrorKind::NotConnected.into()),
        };
        match view {
            Ok(view) => Some(Arc::new(View { view, _done: done })),
            Err(error) => {
                self.say(&format!("a file a program lent cannot be mapped: {error}"));
                None
            }
        }
    }

    fn open_package(&self, package: &'static Package, version: &str, fetch: bool) -> Opened {
        let found = match published::find(&self.store, package, version) {
            Some(folder) => Ok(folder),
            None if !fetch => {
                return match published::offer(&self.store, package, version) {
                    Ok(line) => Opened::Later(line),
                    Err(why) => Opened::None(format!(
                        "this program needs NVIDIA's {} {version}, which this computer cannot \
                         fetch: {why}",
                        package.what
                    )),
                }
            }
            None => {
                let (fetching, told) = {
                    let mut fetching = locked(&self.fetching);
                    let begin = || (Fetching::begin(&self.store, package, version), 0);
                    let one = fetching.entry(package.name).or_insert_with(begin);
                    (Arc::clone(&one.0), one.1)
                };
                match fetching.wait(told) {
                    Came::Percent(percent) => {
                        if let Some(one) = locked(&self.fetching).get_mut(package.name) {
                            one.1 = percent;
                        }
                        return Opened::Coming(percent);
                    }
                    Came::Done(done) => {
                        locked(&self.fetching).remove(package.name);
                        done
                    }
                }
            }
        };
        let opened = found.and_then(|folder| {
            let mut modules = Vec::new();
            for file in published::files(&folder, package) {
                let module =
                    load_file(&file).map_err(|why| format!("{}: {why}", file.display()))?;
                modules.push(module as usize);
            }
            self.say(&format!("a program uses {}", folder.display()));
            Ok(modules)
        });
        match opened {
            Ok(modules) => Opened::Here(Box::new(move |name| {
                let mut found = modules.iter().map(|&module| find(module as HMODULE, name));
                let found = found.find(|found| !found.is_null());
                found.unwrap_or(std::ptr::null())
            })),
            Err(why) => Opened::None(why),
        }
    }

    fn ask(&self, id: u64, given: [u64; 2]) -> u64 {
        // One at a time: the answers do not say to what.
        let answers = locked(&self.answers);
        let Some(mut line) = self.line.get() else {
            return 0;
        };
        match line.write_all(&Ask { id, given }.to_bytes()) {
            Ok(()) => answers.recv().unwrap_or(0),
            Err(_) => 0,
        }
    }

    fn share(&self, what: Shared, known: &[u8; NAME]) -> Option<[u8; NAME]> {
        self.ask_service(SHARE, what, known)
    }

    fn shared(&self, what: Shared, name: &[u8; NAME]) -> Option<[u8; NAME]> {
        self.ask_service(FIND, what, name)
    }

    fn unshare(&self, name: &[u8; NAME]) {
        let _ = self.tell(UNSHARE, 0, name);
    }

    fn close(&self, handle: u64) {
        // SAFETY: the service made it for this process, and says so once.
        drop(unsafe { OwnedHandle::from_raw_handle(handle as usize as _) });
    }

    fn say(&self, line: &str) {
        let _ = writeln!(locked(&self.log), "cuda: {line}");
    }

    fn printed(&self) -> u64 {
        let mut printed = 0;
        for (this, which) in [(&self.output, OUTPUT), (&self.errors, ERRORS)] {
            if this.gather() {
                printed |= which;
            }
        }
        printed
    }

    fn take_printed(&self, which: u64) -> Vec<u8> {
        let this = if which == ERRORS {
            &self.errors
        } else {
            &self.output
        };
        std::mem::take(&mut locked(&this.kept))
    }
}

/// The connection of one of the program's threads, as what wakes it and is waited on.
struct Line<'a>(&'a Pipe);

impl Bell for Line<'_> {
    fn ring(&self) -> io::Result<()> {
        (&mut &*self.0).write_all(&[1])
    }

    fn wait(&self) -> io::Result<()> {
        (&mut &*self.0).read_exact(&mut [0])
    }
}

/// What the program `dsl-cuda` does. It gives nothing back.
pub fn main() -> ! {
    match run() {
        Ok(()) => end(0),
        Err(error) => {
            eprintln!("cuda: the driver's process of a program cannot run: {error}");
            end(1)
        }
    }
}

/// A copy of a standard file of this process, from before it is the driver's.
fn standard(file: impl AsHandle) -> io::Result<File> {
    Ok(File::from(file.as_handle().try_clone_to_owned()?))
}

fn run() -> io::Result<()> {
    let store = std::env::args_os()
        .nth(1)
        .ok_or(io::ErrorKind::InvalidInput)?;
    let mut input = standard(io::stdin())?;
    let service = Mutex::new(standard(io::stdout())?);
    let log = Mutex::new(standard(io::stderr())?);
    let (says, answers) = channel();
    let (tells, told) = channel();
    let this = Arc::new(This {
        service,
        told: Mutex::new(told),
        log,
        output: Printed::new(1)?,
        errors: Printed::new(2)?,
        loans: Mutex::default(),
        came: Condvar::new(),
        files: Mutex::default(),
        file_came: Condvar::new(),
        store: store.into(),
        fetching: Mutex::default(),
        line: OnceLock::new(),
        answers: Mutex::new(answers),
        order: Order::default(),
        library: OnceLock::new(),
    });
    // The driver would wait for room once so much was printed that the pipe holds no more.
    let printing = Arc::clone(&this);
    std::thread::Builder::new()
        .name("printed".into())
        .spawn(move || printing.gather_all())?;
    let mut says = Some(says);
    let mut lender = None;
    loop {
        let mut head = [0; HEAD];
        // The end of the input: the service is gone, or done with this process.
        if input.read_exact(&mut head).is_err() {
            this.over();
            return Ok(());
        }
        let [kind, first, second] = [0, 8, 16].map(|at| word_at(&head, at));
        if kind == LINE {
            let mut hello = [0; Hello::LEN];
            input.read_exact(&mut hello)?;
            // SAFETY: the service made it for this process, and says so once.
            let pipe = unsafe { OwnedHandle::from_raw_handle(first as HANDLE) };
            let pipe = Pipe::new(pipe)?;
            let Some((said, more)) = Hello::from_bytes(&hello) else {
                continue;
            };
            match said.line {
                LineKind::Process => {
                    lender = Some(Arc::new(opened(second as u32)?));
                    let Some(says) = says.take() else { continue };
                    this.begin(pipe, said.library, more, says)?;
                }
                LineKind::Thread => {
                    let this = Arc::clone(&this);
                    std::thread::Builder::new()
                        .name("calls".into())
                        .spawn(move || this.serve(&pipe, more))?;
                }
                // The service has those itself.
                LineKind::Shared | LineKind::Manager => {}
            }
        } else if kind == ANSWER {
            let mut bytes = vec![0; second as usize];
            input.read_exact(&mut bytes)?;
            let _ = tells.send(bytes);
        } else if kind == FILE {
            let mut bytes = vec![0; second as usize];
            input.read_exact(&mut bytes)?;
            let lent = LentFile::read(&mut &bytes[..])?;
            let place = (lent.address, lent.len);
            let came = FileCame {
                lent,
                lender: lender.clone(),
                done: FileDone {
                    number: first,
                    this: Arc::clone(&this),
                },
            };
            // The oldest is given first.
            let mut files = locked(&this.files);
            files.entry(place).or_default().insert(0, came);
            this.file_came.notify_all();
        } else {
            let mut bytes = vec![0; second as usize];
            input.read_exact(&mut bytes)?;
            let lent = Lent::read(&mut &bytes[..])?;
            let memory = match &lender {
                Some(lender) => Borrowed::new(&lent, lender.as_handle()),
                None => Err(io::ErrorKind::NotConnected.into()),
            };
            if let Err(error) = &memory {
                this.say(&format!("memory a program lent cannot be had: {error}"));
            }
            let mapped = memory.is_ok();
            let loan = Loan {
                memory: memory.ok(),
                number: first,
                this: Arc::clone(&this),
            };
            let mut loans = locked(&this.loans);
            let these = loans.entry((lent.address, lent.len)).or_default();
            // The oldest is given first.
            these.insert(0, mapped.then_some(loan));
            this.came.notify_all();
        }
    }
}

fn opened(process: u32) -> io::Result<OwnedHandle> {
    // SAFETY: a number, and what is opened is owned by what is given back.
    unsafe {
        let handle = OpenProcess(PROCESS_DUP_HANDLE, 0, process);
        if handle.is_null() {
            return Err(io::Error::last_os_error());
        }
        Ok(OwnedHandle::from_raw_handle(handle.cast()))
    }
}

impl This {
    /// Waits for a file the program lent.
    fn file(&self, address: u64, len: u64) -> Option<FileCame> {
        let mut files = locked(&self.files);
        loop {
            if let Some(these) = files.get_mut(&(address, len)) {
                let came = these.pop();
                if these.is_empty() {
                    files.remove(&(address, len));
                }
                return came;
            }
            // As with memory.
            files = self
                .file_came
                .wait(files)
                .unwrap_or_else(|held| held.into_inner());
        }
    }

    fn tell(&self, kind: u64, number: u64, bytes: &[u8]) -> io::Result<()> {
        let mut message = Vec::with_capacity(HEAD + bytes.len());
        for word in [kind, number, bytes.len() as u64] {
            message.extend_from_slice(&word.to_le_bytes());
        }
        message.extend_from_slice(bytes);
        locked(&self.service).write_all(&message)
    }

    /// The service is told that a loan is over.
    fn done(&self, number: u64) {
        let _ = self.tell(DONE, number, &[]);
    }

    fn ask_service(&self, kind: u64, what: Shared, bytes: &[u8; NAME]) -> Option<[u8; NAME]> {
        // One at a time: the answers do not say to what.
        let told = locked(&self.told);
        self.tell(kind, what as u64, bytes).ok()?;
        told.recv().ok()?.try_into().ok()
    }

    /// Takes in what is printed as it comes.
    fn gather_all(&self) {
        let both = [&self.output, &self.errors];
        loop {
            let under = both.map(|this| Under::read(&this.pipe, 0));
            let [Ok(output), Ok(errors)] = under else {
                return;
            };
            let Ok(which) = first_of(&[output.event(), errors.event()]) else {
                return;
            };
            drop([output, errors]);
            both[which].gather();
        }
    }

    /// The program is gone, or uses the GPU no more.
    fn over(&self) {
        if let Some(Loaded::Cuda(process)) = self.library.get() {
            process.over();
        }
    }

    /// The program's own line: what the driver starts with, and then answers.
    fn begin(
        self: &Arc<Self>,
        pipe: Pipe,
        library: Library,
        environment: u64,
        says: Sender<u64>,
    ) -> io::Result<()> {
        let len = usize::try_from(environment)
            .ok()
            .filter(|&len| len <= LONGEST_ENVIRONMENT)
            .ok_or(io::ErrorKind::InvalidData)?;
        let mut environment = vec![0; len];
        (&pipe).read_exact(&mut environment)?;
        let program: Arc<dyn Program> = Arc::clone(self) as _;
        let loaded = match library {
            Library::Cuda => {
                for (name, value) in variables(&environment) {
                    set_variable(name, value.as_deref());
                }
                let module = load(CUDA_LIBRARY)?;
                // SAFETY: the driver's functions, by the names its maker gives them.
                Loaded::Cuda(unsafe {
                    let api = cuda::Api::load(&mut |name| find(module, name));
                    cuda::Process::new(api, program)
                })
            }
            Library::Nvml => {
                let module = load(NVML_LIBRARY)?;
                // SAFETY: as above.
                Loaded::Nvml(unsafe {
                    let api = nvml::Api::load(&mut |name| find(module, name));
                    nvml::Process::new(api, program)
                })
            }
        };
        let _ = self.library.set(loaded);
        let _ = self.line.set(pipe);
        let this = Arc::clone(self);
        std::thread::Builder::new()
            .name("answers".into())
            .spawn(move || {
                if let Some(mut line) = this.line.get() {
                    let mut answer = [0; 8];
                    while line.read_exact(&mut answer).is_ok() {
                        let _ = says.send(u64::from_le_bytes(answer));
                    }
                }
                // The program is gone, or uses the GPU no more.
                this.over();
                end(0);
            })?;
        let mut line = self.line.get().ok_or(io::ErrorKind::NotConnected)?;
        line.write_all(&[TAKEN])
    }

    /// Does the calls of one of the program's threads.
    fn serve(self: Arc<Self>, mut pipe: &Pipe, ring: u64) {
        if pipe.write_all(&[TAKEN]).is_err() {
            return;
        }
        let Some(memory) = self.lent(ring, REGION as u64) else {
            // Without its ring the thread would wait for ever, so its connection ends.
            return;
        };
        // SAFETY: the memory is a ring's, new to both sides, and stays until this returns.
        let region = unsafe { Region::new(memory.at() as *mut u8) };
        let mut state: Box<dyn Calls> = match self.library.get() {
            Some(Loaded::Cuda(process)) => Box::new(cuda::State::new(process)),
            Some(Loaded::Nvml(process)) => Box::new(nvml::State::new(process)),
            None => return,
        };
        if let Err(error) = serve(region, &Line(pipe), &self.order, &*self, &mut *state) {
            // Its connection ends, and nothing else does.
            self.say(&format!("a thread's calls ended: {error}"));
        }
    }
}

/// Sets a variable of the environment for the driver, or takes it away.
fn set_variable(name: &str, value: Option<&str>) {
    let value = match value {
        // An empty value takes a variable away here. No device at all is said so as well.
        Some("") if name == "CUDA_VISIBLE_DEVICES" => "-1",
        Some(value) => value,
        None => "",
    };
    if let (Ok(name), Ok(value)) = (CString::new(name), CString::new(value)) {
        // SAFETY: texts that end with a zero. The driver, which reads them, is not loaded yet.
        unsafe { _putenv_s(name.as_ptr(), value.as_ptr()) };
    }
}

fn load(name: &str) -> io::Result<HMODULE> {
    // SAFETY: the name ends with a zero, and the library is one of the host's own folder.
    let module = unsafe {
        LoadLibraryExW(
            wide(name).as_ptr(),
            std::ptr::null_mut(),
            LOAD_LIBRARY_SEARCH_SYSTEM32,
        )
    };
    if module.is_null() {
        let error = io::Error::last_os_error();
        return Err(io::Error::other(format!("loading {name}: {error}")));
    }
    Ok(module)
}

/// Opens one of NVIDIA's libraries by its whole path, and those it needs from its own folder and the
/// host's.
fn load_file(file: &Path) -> io::Result<HMODULE> {
    let name: Vec<u16> = file.as_os_str().encode_wide().chain([0]).collect();
    // SAFETY: a path that ends with a zero.
    let module = unsafe {
        LoadLibraryExW(
            name.as_ptr(),
            std::ptr::null_mut(),
            LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_SYSTEM32,
        )
    };
    if module.is_null() {
        return Err(io::Error::last_os_error());
    }
    Ok(module)
}

fn find(module: HMODULE, name: &str) -> *const () {
    let Ok(name) = CString::new(name) else {
        return std::ptr::null();
    };
    // SAFETY: a library that stays loaded, and a name that ends with a zero.
    let found = unsafe { GetProcAddress(module, name.as_ptr().cast()) };
    found.map_or(std::ptr::null(), |found| found as *const ())
}
