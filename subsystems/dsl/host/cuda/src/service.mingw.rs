//! What the guest's kernel connects programs that use the GPU to.
//!
//! The service listens where the kernel looks for `/dev/host-cuda`. It hears who connects and
//! gives the connection to the process that works for that program of the guest, `dsl-cuda`
//! ([`crate::worker`]), which it starts at the first one. The driver's library is only ever
//! loaded there. When that process ends, for whatever reason, its connections end and the program
//! of the guest hears that; the service and every other program go on.
//!
//! The memory a program lends comes over a pipe of its own for each loan (`dsx_memory`'s
//! `lent.mingw.rs` says what is in it), and lasts as long as that pipe. The service has these
//! pipes and not the worker: the driver may have the device write into the memory until the
//! worker's process is gone altogether, and only then does the guest's kernel hear that nobody
//! uses it any more.

use crate::ROOM;
use dsl_cuda_calls::generate::Table;
use dsl_cuda_calls::{Hello, Library, LineKind, CUDA, NVML};
use dsx_files::lent_file::LentFile;
use dsx_memory::Lent;
use dsx_process::pipe::{event, first_of, raw, set, Allowed, Pipe, Under};
use std::collections::HashMap;
use std::io::{self, Read, Write};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;
use windows_sys::Win32::Foundation::{DuplicateHandle, DUPLICATE_SAME_ACCESS, HANDLE};
use windows_sys::Win32::System::SystemInformation::GetSystemDirectoryW;
use windows_sys::Win32::System::Threading::{GetCurrentProcess, CREATE_NO_WINDOW};

/// What the guest calls the service: `/dev/host-cuda`.
pub const LINK: &str = "cuda";
/// The driver's libraries, by which there is one to use at all.
pub const CUDA_LIBRARY: &str = "nvcuda.dll";
pub const NVML_LIBRARY: &str = "nvml.dll";

/// What a message to a worker begins with: what it is, and two words that belong to it.
///
/// - [`LINE`]: a connection, as a handle of the worker's, and the process that has its other end.
///   The [`Hello`] follows.
/// - [`LOAN`]: memory the guest's program lent, by a number, and how many bytes follow, which
///   are the [`Lent`].
/// - [`FILE`]: a part of a file that it lent, in the same way: a [`LentFile`] follows.
///
/// A worker says one word: the number of a loan it is done with.
pub(crate) const LINE: u64 = 0;
pub(crate) const LOAN: u64 = 1;
pub(crate) const FILE: u64 = 2;
pub(crate) const HEAD: usize = 24;

/// The folder the host has its own libraries in.
pub fn system_folder() -> Option<PathBuf> {
    let mut room = [0u16; 512];
    // SAFETY: room of the length given.
    let len = unsafe { GetSystemDirectoryW(room.as_mut_ptr(), room.len() as u32) } as usize;
    let path = room.get(..len).filter(|path| !path.is_empty())?;
    Some(PathBuf::from(String::from_utf16_lossy(path)))
}

/// Whether the host has a driver with CUDA.
pub fn has_driver() -> bool {
    system_folder().is_some_and(|folder| folder.join(CUDA_LIBRARY).is_file())
}

/// Listens for as long as it is kept.
pub struct Service {
    place: String,
    stop: Arc<OwnedHandle>,
    thread: Option<JoinHandle<()>>,
}

struct Shared {
    place: String,
    allowed: Allowed,
    worker: PathBuf,
    /// The workers by what the programs of the guest are known by.
    workers: Mutex<HashMap<[u64; 2], Arc<Worker>>>,
    hashes: [u64; 2],
}

struct Worker {
    library: Library,
    /// The process that has the other end: only its loans are taken.
    lender: u32,
    process: OwnedHandle,
    input: Mutex<ChildStdin>,
}

impl Service {
    /// Begins to listen for programs of the guest, whose kernel's process the host calls `kernel`
    /// (`Container::kernel_of` of the core): that one connects for each of them. `worker` is the
    /// program that is started for each.
    pub fn start(kernel: &str, worker: &Path) -> io::Result<Self> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let place = format!(
            r"\\.\pipe\dsl-cuda-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        );
        let user = dsx_base::user::current_user_sid()?;
        // This user, and the kernel's process, which runs in a container at low integrity.
        let allowed = Allowed::new(&format!(
            "D:P(A;;GA;;;{user})(A;;GRGW;;;{kernel})S:(ML;;NW;;;LW)"
        ))?;
        let hash = |calls| Table::parse(calls).map(|table| table.hash());
        let wrong = |error| io::Error::other(format!("the definition of the calls: {error}"));
        let shared = Arc::new(Shared {
            place: place.clone(),
            allowed,
            worker: worker.to_owned(),
            workers: Mutex::default(),
            hashes: [hash(CUDA).map_err(wrong)?, hash(NVML).map_err(wrong)?],
        });
        let first = Pipe::listen(&place, Some(&shared.allowed), true, ROOM)?;
        let stop = Arc::new(event()?);
        let thread = std::thread::Builder::new().name("cuda".into()).spawn({
            let stop = Arc::clone(&stop);
            move || shared.listen(first, &stop)
        })?;
        Ok(Self {
            place,
            stop,
            thread: Some(thread),
        })
    }

    /// Where the guest's kernel connects to.
    pub fn place(&self) -> &str {
        &self.place
    }
}

impl Drop for Service {
    fn drop(&mut self) {
        set(&self.stop);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn say(line: &str) {
    eprintln!("cuda: {line}");
}

impl Shared {
    fn workers(&self) -> MutexGuard<'_, HashMap<[u64; 2], Arc<Worker>>> {
        self.workers.lock().unwrap_or_else(|held| held.into_inner())
    }

    fn listen(self: Arc<Self>, mut pipe: Pipe, stop: &OwnedHandle) {
        loop {
            let connected = Under::connect(&pipe).and_then(|mut under| {
                match first_of(&[raw(stop), under.event()])? {
                    0 => Ok(false),
                    _ => under.finish().map(|_| true),
                }
            });
            // The next is there before this one is heard, so that nobody finds none.
            let next = match connected {
                Ok(false) => return,
                _ => Pipe::listen(&self.place, Some(&self.allowed), false, ROOM),
            };
            let next = match next {
                Ok(next) => next,
                Err(error) => {
                    say(&format!("no further program can use the GPU: {error}"));
                    return;
                }
            };
            let came = std::mem::replace(&mut pipe, next);
            if connected.is_ok() {
                let this = Arc::clone(&self);
                let heard = std::thread::Builder::new().name("cuda program".into());
                // Without a thread the connection just ends, which its program is told.
                let _ = heard.spawn(move || {
                    if let Err(error) = this.hear(came) {
                        say(&format!("a program of the guest was refused: {error}"));
                    }
                });
            }
        }
    }

    /// Hears what a connection is, and gives it to the worker of its program.
    fn hear(&self, pipe: Pipe) -> io::Result<()> {
        let mut hello = [0; Hello::LEN];
        (&pipe).read_exact(&mut hello)?;
        let (said, _) = Hello::from_bytes(&hello)
            .ok_or_else(|| io::Error::other("it is not one of this subsystem's libraries"))?;
        let ours = self.hashes[said.library as usize];
        if said.hash != ours {
            return Err(io::Error::other(format!(
                "its library was built from another definition of the calls (hash {:016x}, \
                 expected {ours:016x})",
                said.hash
            )));
        }
        let lender = pipe.client()?;
        match said.line {
            LineKind::Thread => {
                let worker = self.workers().get(&said.key).cloned();
                let worker = worker
                    .filter(|worker| worker.library == said.library && worker.lender == lender)
                    .ok_or_else(|| io::Error::other("its process is not known, or is gone"))?;
                worker.give(pipe, &hello)
            }
            LineKind::Process => self.work(said, lender, pipe, &hello),
        }
    }

    /// Starts a worker, and stays with it until it ends.
    fn work(
        &self,
        said: Hello,
        lender: u32,
        pipe: Pipe,
        hello: &[u8; Hello::LEN],
    ) -> io::Result<()> {
        let [first, second] = said.key;
        let place = format!("{}.{first:016x}{second:016x}", self.place);
        // It listens before the program hears that it was taken, and may lend. That it is the
        // first says that no other program has the key.
        let loans = Pipe::listen(&place, Some(&self.allowed), true, ROOM)?;
        let (output, theirs) = Pipe::pair(&format!("{place}.done"), ROOM)?;
        let mut child = Command::new(&self.worker)
            .stdin(Stdio::piped())
            .stdout(Stdio::from(theirs))
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .map_err(|error| {
                io::Error::other(format!("starting {}: {error}", self.worker.display()))
            })?;
        let input = child.stdin.take().ok_or(io::ErrorKind::BrokenPipe)?;
        let worker = Arc::new(Worker {
            library: said.library,
            lender,
            process: copy(child.as_raw_handle().cast(), current())?,
            input: Mutex::new(input),
        });
        self.workers().insert(said.key, Arc::clone(&worker));
        let given = worker.give(pipe, hello);
        let mut lent = HashMap::new();
        let stayed =
            given.and_then(|()| worker.stay(loans, &place, &self.allowed, &output, &mut lent));
        self.workers().remove(&said.key);
        // Its input ends with the last of these, and it with its input.
        drop(worker);
        ended(&mut child);
        // Only now is nobody left who may write into what the program lent.
        drop(lent);
        stayed
    }
}

fn ended(child: &mut Child) {
    match child.wait() {
        Ok(status) if status.success() => {}
        Ok(status) => say(&format!(
            "the driver's process of a program of the guest ended by itself ({status})"
        )),
        Err(error) => say(&format!("waiting for the driver's process: {error}")),
    }
}

fn current() -> HANDLE {
    // SAFETY: gives a constant.
    unsafe { GetCurrentProcess() }
}

/// `handle` of this process, as one of `process`. What is given back is only this process's own
/// when that is `process`.
fn duplicate(handle: HANDLE, process: HANDLE) -> io::Result<HANDLE> {
    let mut made = std::ptr::null_mut();
    // SAFETY: handles this process has, and one to write.
    let done = unsafe {
        DuplicateHandle(
            current(),
            handle,
            process,
            &mut made,
            0,
            0,
            DUPLICATE_SAME_ACCESS,
        )
    };
    if done == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(made)
}

fn copy(handle: HANDLE, process: HANDLE) -> io::Result<OwnedHandle> {
    let made = duplicate(handle, process)?;
    // SAFETY: made just now for this process, and nobody else has it.
    Ok(unsafe { OwnedHandle::from_raw_handle(made.cast()) })
}

/// What the guest's program lent over `pipe`, and the bytes that say which.
fn loan(mut pipe: &Pipe) -> io::Result<(u64, Vec<u8>)> {
    let mut first = [0; 8];
    pipe.read_exact(&mut first)?;
    let mut all = (&first[..]).chain(pipe);
    if u64::from_le_bytes(first) == LentFile::MARK {
        return Ok((FILE, LentFile::read(&mut all)?.to_bytes()));
    }
    Ok((LOAN, Lent::read(&mut all)?.to_bytes()))
}

impl Worker {
    fn send(&self, head: [u64; 3], rest: &[u8]) -> io::Result<()> {
        let mut message = Vec::with_capacity(HEAD + rest.len());
        for word in head {
            message.extend_from_slice(&word.to_le_bytes());
        }
        message.extend_from_slice(rest);
        let mut input = self.input.lock().unwrap_or_else(|held| held.into_inner());
        input.write_all(&message)?;
        input.flush()
    }

    /// Hands a connection over.
    fn give(&self, pipe: Pipe, hello: &[u8; Hello::LEN]) -> io::Result<()> {
        let theirs = duplicate(raw(&pipe.into_handle()), raw(&self.process))?;
        self.send([LINE, theirs as u64, self.lender.into()], hello)
    }

    /// Takes the memory the program lends until the worker ends. What is still lent then stays in
    /// `lent`, by the numbers the worker knows it by.
    fn stay(
        &self,
        mut next: Pipe,
        place: &str,
        allowed: &Allowed,
        output: &Pipe,
        lent: &mut HashMap<u64, Pipe>,
    ) -> io::Result<()> {
        let mut number = 0;
        let mut done: Vec<u8> = Vec::new();
        let mut released = Under::read(output, 512)?;
        loop {
            let came = {
                let mut connected = Under::connect(&next)?;
                loop {
                    if first_of(&[released.event(), connected.event()])? != 0 {
                        break connected.finish().is_ok();
                    }
                    match released.finish() {
                        Ok(bytes) if !bytes.is_empty() => done.extend_from_slice(bytes),
                        // The worker has ended, or is about to.
                        _ => return Ok(()),
                    }
                    let whole = done.len() / 8 * 8;
                    for loan in done.drain(..whole).collect::<Vec<_>>().chunks_exact(8) {
                        lent.remove(&crate::word_at(loan, 0));
                    }
                    released = match Under::read(output, 512) {
                        Ok(released) => released,
                        Err(_) => return Ok(()),
                    };
                }
            };
            let pipe =
                std::mem::replace(&mut next, Pipe::listen(place, Some(allowed), false, ROOM)?);
            if !came || pipe.client()? != self.lender {
                continue;
            }
            let Ok((kind, bytes)) = loan(&pipe) else {
                continue;
            };
            number += 1;
            lent.insert(number, pipe);
            if self
                .send([kind, number, bytes.len() as u64], &bytes)
                .is_err()
            {
                return Ok(());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ptr::null_mut;
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Authorization::{
        ConvertSecurityDescriptorToStringSecurityDescriptorW, GetSecurityInfo, SDDL_REVISION_1,
        SE_KERNEL_OBJECT,
    };
    use windows_sys::Win32::Security::DACL_SECURITY_INFORMATION;

    /// Who may use the pipe `pipe`, as the host writes it down.
    fn rules(pipe: &std::fs::File) -> String {
        let (mut descriptor, mut text, mut length) = (null_mut(), null_mut(), 0);
        // SAFETY: an open handle, places of this function's for the answers, and what the host
        // made for them freed once after its last use.
        unsafe {
            let read = GetSecurityInfo(
                pipe.as_raw_handle().cast(),
                SE_KERNEL_OBJECT,
                DACL_SECURITY_INFORMATION,
                null_mut(),
                null_mut(),
                null_mut(),
                null_mut(),
                &mut descriptor,
            );
            assert_eq!(read, 0);
            let done = ConvertSecurityDescriptorToStringSecurityDescriptorW(
                descriptor,
                SDDL_REVISION_1,
                DACL_SECURITY_INFORMATION,
                &mut text,
                &mut length,
            );
            assert_ne!(done, 0, "{}", io::Error::last_os_error());
            let words = std::slice::from_raw_parts(text, length as usize);
            let rules = String::from_utf16_lossy(words);
            LocalFree(text.cast());
            LocalFree(descriptor);
            rules.trim_end_matches('\0').to_owned()
        }
    }

    #[test]
    fn l_fr8_only_this_user_and_the_kernels_process_connect() {
        // As the core names a kernel's process.
        let kernel = "S-1-15-3-1024-1-2-3-4-5-6-7-8";
        let service = Service::start(kernel, Path::new("none")).unwrap();
        let pipe = std::fs::File::options()
            .read(true)
            .write(true)
            .open(service.place())
            .unwrap();
        let rules = rules(&pipe);
        assert_eq!(rules.matches("(A;").count(), 2, "{rules}");
        assert!(rules.ends_with(&format!(";;;{kernel})")), "{rules}");
    }
}
