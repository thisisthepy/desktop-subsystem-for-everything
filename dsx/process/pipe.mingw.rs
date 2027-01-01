// SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0
//! Named pipes, on which a thread may read while another writes: how one is made, waited for, read,
//! written and let go of, once for every link of the host. `service_pipe` and
//! [`crate::link_listener`] are made of this, and a program that waits for several things at once
//! uses [`Under`]. Nothing here waits on a timer.

use dsx_base::user::token_user_sid;
use dsx_base::wait::new_event;
use std::io::{self, Read, Write};
use std::os::windows::io::{AsHandle, AsRawHandle, BorrowedHandle, FromRawHandle, OwnedHandle};
use std::ptr::{null, null_mut};
use std::sync::Mutex;
use windows_sys::Win32::Foundation::{
    LocalFree, ERROR_BROKEN_PIPE, ERROR_IO_PENDING, ERROR_NO_DATA, ERROR_PIPE_CONNECTED, HANDLE,
    INVALID_HANDLE_VALUE, WAIT_OBJECT_0,
};
use windows_sys::Win32::Security::Authorization::{
    ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows_sys::Win32::Security::{
    RevertToSelf, PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES, TOKEN_QUERY,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, ReadFile, WriteFile, FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_FLAG_OVERLAPPED,
    FILE_GENERIC_WRITE, OPEN_EXISTING, PIPE_ACCESS_DUPLEX,
};
use windows_sys::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, GetNamedPipeClientProcessId, ImpersonateNamedPipeClient,
    PeekNamedPipe, PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE, PIPE_UNLIMITED_INSTANCES,
};
use windows_sys::Win32::System::Threading::{
    GetCurrentThread, OpenThreadToken, SetEvent, WaitForMultipleObjects, INFINITE,
};
use windows_sys::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};

/// `text` as the host's calls take it.
pub fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

pub fn raw(handle: &OwnedHandle) -> HANDLE {
    handle.as_raw_handle()
}

/// An event that stays set until it is reset, or until what it is given to begins.
pub fn event() -> io::Result<OwnedHandle> {
    let event = new_event()?;
    let raw = event.0;
    std::mem::forget(event);
    // SAFETY: the event was just made, and the forgotten owner does not close it.
    Ok(unsafe { OwnedHandle::from_raw_handle(raw) })
}

pub fn set(event: &OwnedHandle) {
    // SAFETY: an event that is there.
    unsafe { SetEvent(raw(event)) };
}

/// Waits until one of `events` is set, and says which. The first that is counts.
pub fn first_of(events: &[HANDLE]) -> io::Result<usize> {
    // SAFETY: handles that the caller has.
    let which =
        unsafe { WaitForMultipleObjects(events.len() as u32, events.as_ptr(), 0, INFINITE) };
    match which.wrapping_sub(WAIT_OBJECT_0) as usize {
        which if which < events.len() => Ok(which),
        _ => Err(io::Error::last_os_error()),
    }
}

/// Begins a read, a write or a wait for a program with `start`. Whether it is still under way:
/// `event` is set once it is over.
///
/// # Safety
///
/// `under` and what `start` gives the host stay in place until [`over`] or [`cancel`] returned.
unsafe fn begin(
    pipe: HANDLE,
    event: &OwnedHandle,
    under: &mut OVERLAPPED,
    start: impl FnOnce(HANDLE, *mut OVERLAPPED) -> i32,
) -> io::Result<bool> {
    under.hEvent = raw(event);
    if start(pipe, under) != 0 {
        return Ok(false);
    }
    let error = io::Error::last_os_error();
    if code(&error) == ERROR_IO_PENDING {
        Ok(true)
    } else {
        Err(error)
    }
}

/// Sleeps until what was begun with `under` is over, and gives how many bytes it moved.
///
/// # Safety
///
/// `under` is what [`begin`] was given for `pipe`, which succeeded.
unsafe fn over(pipe: HANDLE, under: &OVERLAPPED) -> io::Result<usize> {
    let mut moved = 0;
    // SAFETY: what was begun, as the caller says, and a number to write.
    if unsafe { GetOverlappedResult(pipe, under, &mut moved, 1) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(moved as usize)
}

/// Ends what was begun with `under`, and returns once the host has let go of it: with the bytes it
/// moved, when it was over just before.
///
/// # Safety
///
/// As for [`over`].
unsafe fn cancel(pipe: HANDLE, under: &OVERLAPPED) -> io::Result<usize> {
    // SAFETY: what was begun, as the caller says.
    unsafe {
        CancelIoEx(pipe, under);
        over(pipe, under)
    }
}

fn code(error: &io::Error) -> u32 {
    error.raw_os_error().unwrap_or_default() as u32
}

/// Does one read, write or wait for a program from its beginning to its end, and gives how many
/// bytes it moved. `is_over` is asked when it does not end at once: it sleeps until `event` is
/// set, or until something else that it waits for, which it answers with `false`. What was begun
/// is cancelled then, and `None` says so, unless it was over just before.
///
/// What `start` gives the host has to stay in place until this returns.
pub(crate) fn run(
    pipe: &OwnedHandle,
    event: &OwnedHandle,
    start: impl FnOnce(HANDLE, *mut OVERLAPPED) -> i32,
    is_over: impl FnOnce() -> bool,
) -> io::Result<Option<usize>> {
    let pipe = raw(pipe);
    // SAFETY: zeros are what it begins as.
    let mut under: OVERLAPPED = unsafe { std::mem::zeroed() };
    // SAFETY: the host has let go of `under`, and of what `start` gave, on every way out.
    unsafe {
        if begin(pipe, event, &mut under, start)? && !is_over() {
            return Ok(cancel(pipe, &under).ok());
        }
        over(pipe, &under).map(Some)
    }
}

/// Waits with `is_over`, as [`run`] does, until a program is connected to `pipe`. `Some(false)`
/// when it left already, and `None` when something else came first.
pub(crate) fn connected(
    pipe: &OwnedHandle,
    event: &OwnedHandle,
    is_over: impl FnOnce() -> bool,
) -> io::Result<Option<bool>> {
    let mut waited = false;
    // SAFETY: a pipe that listens, and a state that `run` keeps until this is over.
    let start = |pipe, under: *mut OVERLAPPED| unsafe { ConnectNamedPipe(pipe, under) };
    let came = run(pipe, event, start, || {
        waited = true;
        is_over()
    });
    match came {
        Ok(came) => Ok(came.map(|_| true)),
        Err(_) if waited => Ok(Some(false)),
        Err(error) => match code(&error) {
            ERROR_PIPE_CONNECTED => Ok(Some(true)),
            ERROR_NO_DATA => Ok(Some(false)),
            _ => Err(error),
        },
    }
}

/// Who may open a pipe, as the host writes it down.
pub struct Allowed(PSECURITY_DESCRIPTOR);

// SAFETY: it is only read, by calls that may run on any thread.
unsafe impl Send for Allowed {}
// SAFETY: as above.
unsafe impl Sync for Allowed {}

impl Allowed {
    pub fn new(rules: &str) -> io::Result<Self> {
        let mut made = null_mut();
        // SAFETY: the text ends with a zero, and what is made is freed when this is dropped.
        let done = unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                wide(rules).as_ptr(),
                SDDL_REVISION_1,
                &mut made,
                null_mut(),
            )
        };
        if done == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Self(made))
    }

    /// As the calls that make something take it, which read it while this is there.
    pub fn attributes(&self) -> SECURITY_ATTRIBUTES {
        SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: self.0,
            bInheritHandle: 0,
        }
    }
}

impl Drop for Allowed {
    fn drop(&mut self) {
        // SAFETY: made by the host for this value, and freed once.
        unsafe { LocalFree(self.0) };
    }
}

/// One more end of the pipe `name` for a program that opens it: for overlapped use, and closed to
/// other computers. The `first` is refused when somebody else has such a pipe. Without `allowed`
/// the host's own rule says who may open it. The host keeps `room` bytes on their way in each
/// direction, and what is more waits until it is read.
pub fn instance(
    name: &str,
    allowed: Option<&Allowed>,
    first: bool,
    room: u32,
) -> io::Result<OwnedHandle> {
    let attributes = SECURITY_ATTRIBUTES {
        nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: allowed.map_or(null_mut(), |allowed| allowed.0),
        bInheritHandle: 0,
    };
    let only = if first {
        FILE_FLAG_FIRST_PIPE_INSTANCE
    } else {
        0
    };
    // SAFETY: the name ends with a zero, and the rules outlive the call.
    let pipe = unsafe {
        CreateNamedPipeW(
            wide(name).as_ptr(),
            PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED | only,
            PIPE_TYPE_BYTE | PIPE_REJECT_REMOTE_CLIENTS,
            PIPE_UNLIMITED_INSTANCES,
            room,
            room,
            0,
            &attributes,
        )
    };
    if pipe == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: just made, and nobody else has it.
    Ok(unsafe { OwnedHandle::from_raw_handle(pipe) })
}

/// The process at the other end of a pipe that a program is connected to.
pub fn client(pipe: &OwnedHandle) -> io::Result<u32> {
    let mut id = 0;
    // SAFETY: a pipe, and a number to write.
    if unsafe { GetNamedPipeClientProcessId(raw(pipe), &mut id) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(id)
}

/// The user that the program at the other end of a pipe runs as, as an `S-1-...` string. Windows knows it
/// once something was read from the pipe, whatever process has that end by now.
pub fn client_user(pipe: &OwnedHandle) -> io::Result<String> {
    let mut token = null_mut();
    // SAFETY: a connected pipe. This thread takes the program's identity for the one call between, and has
    // its own again before anything else is done.
    let (opened, why) = unsafe {
        if ImpersonateNamedPipeClient(raw(pipe)) == 0 {
            return Err(io::Error::last_os_error());
        }
        let opened = OpenThreadToken(GetCurrentThread(), TOKEN_QUERY, 1, &mut token);
        let why = io::Error::last_os_error();
        if RevertToSelf() == 0 {
            // Going on as somebody else would give every later call the wrong rights.
            std::process::abort();
        }
        (opened, why)
    };
    if opened == 0 {
        return Err(why);
    }
    token_user_sid(&dsx_base::user::OwnedHandle(token))
}

/// An end of a pipe.
pub struct Pipe {
    handle: OwnedHandle,
    /// What says that a read, or a write, is over. Held during one.
    reads: Mutex<OwnedHandle>,
    writes: Mutex<OwnedHandle>,
}

impl Pipe {
    /// `handle` is an end that was made or opened for overlapped use.
    pub fn new(handle: OwnedHandle) -> io::Result<Self> {
        Ok(Self {
            handle,
            reads: Mutex::new(event()?),
            writes: Mutex::new(event()?),
        })
    }

    /// An end of the pipe `name` for the next program that opens it, as [`instance`] makes it.
    pub fn listen(
        name: &str,
        allowed: Option<&Allowed>,
        first: bool,
        room: u32,
    ) -> io::Result<Self> {
        Self::new(instance(name, allowed, first, room)?)
    }

    /// An end to read from, and one for a program to write to as to a file.
    pub fn pair(name: &str, room: u32) -> io::Result<(Self, OwnedHandle)> {
        let ours = Self::listen(name, None, true, room)?;
        // SAFETY: the name ends with a zero.
        let theirs = unsafe {
            CreateFileW(
                wide(name).as_ptr(),
                FILE_GENERIC_WRITE,
                0,
                null(),
                OPEN_EXISTING,
                0,
                null_mut(),
            )
        };
        if theirs == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: just opened, and nobody else has it.
        Ok((ours, unsafe { OwnedHandle::from_raw_handle(theirs) }))
    }

    pub fn into_handle(self) -> OwnedHandle {
        self.handle
    }

    /// The process at the other end.
    pub fn client(&self) -> io::Result<u32> {
        client(&self.handle)
    }

    /// How many bytes wait to be read.
    pub fn waiting(&self) -> usize {
        let mut waiting = 0;
        // SAFETY: a pipe, and a number to write.
        let asked = unsafe {
            PeekNamedPipe(
                raw(&self.handle),
                null_mut(),
                0,
                null_mut(),
                &mut waiting,
                null_mut(),
            )
        };
        if asked == 0 {
            0
        } else {
            waiting as usize
        }
    }

    /// Does one read or write, which only its own end ends.
    fn whole(
        &self,
        event: &Mutex<OwnedHandle>,
        start: impl FnOnce(HANDLE, *mut OVERLAPPED) -> i32,
    ) -> io::Result<usize> {
        let event = event.lock().unwrap_or_else(|held| held.into_inner());
        // `run` itself sleeps until the end.
        run(&self.handle, &event, start, || true).map(Option::unwrap_or_default)
    }
}

impl AsHandle for Pipe {
    fn as_handle(&self) -> BorrowedHandle<'_> {
        self.handle.as_handle()
    }
}

/// Reading and writing need the pipe alone for themselves only against another of their kind.
impl Read for &Pipe {
    fn read(&mut self, room: &mut [u8]) -> io::Result<usize> {
        let (to, len) = (room.as_mut_ptr(), length(room.len()));
        // SAFETY: room for the bytes asked for, which outlives the read.
        let read =
            |pipe, under: *mut OVERLAPPED| unsafe { ReadFile(pipe, to, len, null_mut(), under) };
        match self.whole(&self.reads, read) {
            Err(error) if code(&error) == ERROR_BROKEN_PIPE => Ok(0),
            read => read,
        }
    }
}

impl Write for &Pipe {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let (from, len) = (bytes.as_ptr(), length(bytes.len()));
        // SAFETY: the bytes outlive the write.
        let write =
            |pipe, under: *mut OVERLAPPED| unsafe { WriteFile(pipe, from, len, null_mut(), under) };
        self.whole(&self.writes, write)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// `bytes` as one read or write takes them at most.
pub(crate) fn length(bytes: usize) -> u32 {
    u32::try_from(bytes).unwrap_or(u32::MAX)
}

/// Something on a pipe that is waited for among other things.
pub struct Under<'a> {
    pipe: &'a Pipe,
    /// Where the host has it, so they stay in place. They are the host's until it is over.
    state: Box<OVERLAPPED>,
    room: Box<[u8]>,
    event: OwnedHandle,
    over: bool,
}

impl<'a> Under<'a> {
    fn begin(
        pipe: &'a Pipe,
        room: usize,
        start: impl FnOnce(HANDLE, *mut u8, *mut OVERLAPPED) -> i32,
    ) -> io::Result<Self> {
        let mut this = Self {
            pipe,
            // SAFETY: zeros are what it begins as.
            state: Box::new(unsafe { std::mem::zeroed() }),
            room: vec![0; room].into_boxed_slice(),
            event: event()?,
            over: false,
        };
        let to = this.room.as_mut_ptr();
        // SAFETY: the room and the state stay in place until it is over: dropping this waits.
        let begun = unsafe {
            begin(
                raw(&pipe.handle),
                &this.event,
                &mut this.state,
                |pipe, under| start(pipe, to, under),
            )
        };
        if let Err(error) = begun {
            this.over = true;
            match code(&error) {
                // A program was there already, or was and went: reading says which.
                ERROR_PIPE_CONNECTED | ERROR_NO_DATA => set(&this.event),
                _ => return Err(error),
            }
        }
        Ok(this)
    }

    /// Waits for a program to open the pipe.
    pub fn connect(pipe: &'a Pipe) -> io::Result<Self> {
        // SAFETY: the state stays until it is over.
        Self::begin(pipe, 0, |pipe, _, under| unsafe {
            ConnectNamedPipe(pipe, under)
        })
    }

    /// Reads at most `len` bytes.
    pub fn read(pipe: &'a Pipe, len: usize) -> io::Result<Self> {
        // SAFETY: the room and the state stay until it is over.
        Self::begin(pipe, len, |pipe, room, under| unsafe {
            ReadFile(pipe, room, length(len), null_mut(), under)
        })
    }

    /// What is set when it is over.
    pub fn event(&self) -> HANDLE {
        raw(&self.event)
    }

    /// Waits for its end, and gives what was read.
    pub fn finish(&mut self) -> io::Result<&[u8]> {
        if self.over {
            return Ok(&[]);
        }
        self.over = true;
        // SAFETY: what was begun with this state.
        let count = unsafe { over(raw(&self.pipe.handle), &self.state) }?;
        Ok(&self.room[..count])
    }
}

impl Drop for Under<'_> {
    fn drop(&mut self) {
        if !self.over {
            // SAFETY: what was begun with this state. The memory goes once it is over.
            let _ = unsafe { cancel(raw(&self.pipe.handle), &self.state) };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::File;
    use std::sync::atomic::{AtomicU32, Ordering};
    use windows_sys::Win32::Foundation::ERROR_ACCESS_DENIED;
    use windows_sys::Win32::System::Pipes::GetNamedPipeInfo;

    const ROOM: u32 = 4096;

    fn name() -> String {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let next = NEXT.fetch_add(1, Ordering::Relaxed);
        format!(r"\\.\pipe\dsx-pipe-{}-{next}", std::process::id())
    }

    #[test]
    fn x_fr29_a_pipe_whose_name_somebody_has_is_refused_as_the_first() {
        let name = name();
        let _first = instance(&name, None, true, ROOM).unwrap();
        let _next = instance(&name, None, false, ROOM).unwrap();
        let again = instance(&name, None, true, ROOM).unwrap_err();
        assert_eq!(code(&again), ERROR_ACCESS_DENIED);
    }

    #[test]
    fn x_fr29_the_host_keeps_the_room_that_was_asked_for_each_way() {
        for room in [4096, 64 * 1024] {
            let pipe = instance(&name(), None, true, room).unwrap();
            let (mut out, mut into) = (0, 0);
            // SAFETY: a pipe, and two numbers to write.
            let asked = unsafe {
                GetNamedPipeInfo(raw(&pipe), null_mut(), &mut out, &mut into, null_mut())
            };
            assert_ne!(asked, 0);
            assert_eq!((out, into), (room, room));
        }
    }

    #[test]
    fn x_fr29_what_was_written_is_read_after_the_writer_left_and_then_the_end() {
        let (ours, theirs) = Pipe::pair(&name(), ROOM).unwrap();
        File::from(theirs).write_all(b"last").unwrap();
        assert_eq!(ours.waiting(), 4);
        let mut said = Vec::new();
        (&ours).read_to_end(&mut said).unwrap();
        assert_eq!(said, b"last");
    }

    #[test]
    fn x_fr29_one_of_several_waits_ends_and_another_that_is_dropped_takes_nothing() {
        let name = name();
        let pipe = Pipe::listen(&name, None, true, ROOM).unwrap();
        let stop = event().unwrap();
        let connects = Under::connect(&pipe).unwrap();
        set(&stop);
        let first = first_of(&[raw(&stop), connects.event()]).unwrap();
        assert_eq!(first, 0);
        drop(connects);

        // The end still listens, and a program that came before the wait counts.
        let mut theirs = File::options().write(true).open(&name).unwrap();
        let mut connects = Under::connect(&pipe).unwrap();
        assert_eq!(first_of(&[connects.event()]).unwrap(), 0);
        connects.finish().unwrap();
        assert_eq!(pipe.client().unwrap(), std::process::id());

        drop(Under::read(&pipe, 16).unwrap());
        theirs.write_all(b"word").unwrap();
        let mut reads = Under::read(&pipe, 16).unwrap();
        assert_eq!(reads.finish().unwrap(), b"word");
    }

    #[test]
    fn x_fr29_a_read_that_something_else_ends_takes_nothing() {
        let (ours, theirs) = Pipe::pair(&name(), ROOM).unwrap();
        let done = event().unwrap();
        let mut bytes = [0u8; 4];
        let mut read = |is_over: bool| {
            let to = bytes.as_mut_ptr();
            // SAFETY: the room outlives the read, which `run` waits for.
            let start =
                |pipe, under: *mut OVERLAPPED| unsafe { ReadFile(pipe, to, 4, null_mut(), under) };
            run(&ours.handle, &done, start, || is_over).unwrap()
        };
        assert_eq!(read(false), None);
        File::from(theirs).write_all(b"word").unwrap();
        assert_eq!(read(true), Some(4));
        assert_eq!(&bytes, b"word");
    }
}
