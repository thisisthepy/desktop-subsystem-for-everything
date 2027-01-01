//! The connection itself, by the request that Windows' port driver for disks has for a driver that tells of something.

use std::io;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use dsx_transport::{Closer, Connection, FrameSender, TransportError};
use windows_sys::core::{w, GUID};
use windows_sys::Win32::Devices::DeviceAndDriverInstallation::{
    CM_Get_Device_Interface_ListW, CM_Get_Device_Interface_List_SizeW,
    CM_GET_DEVICE_INTERFACE_LIST_PRESENT, CR_SUCCESS,
};
use windows_sys::Win32::Foundation::{
    ERROR_ACCESS_DENIED, ERROR_FILE_NOT_FOUND, ERROR_GRACEFUL_DISCONNECT, ERROR_IO_PENDING,
    ERROR_OPERATION_ABORTED, GENERIC_READ, GENERIC_WRITE, HANDLE, INVALID_HANDLE_VALUE,
    WAIT_FAILED, WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAG_OVERLAPPED, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
};
use windows_sys::Win32::System::Threading::{
    CreateEventW, SetEvent, WaitForMultipleObjects, INFINITE,
};
use windows_sys::Win32::System::IO::{
    CancelIoEx, DeviceIoControl, GetOverlappedResult, OVERLAPPED,
};

/// Port drivers of disks give their devices this interface (`GUID_DEVINTERFACE_STORAGEPORT`).
const PORTS: GUID = GUID::from_u128(0x2ACCFE60_C130_11D2_B082_00A0C91EFB8B);
/// `IOCTL_MINIPORT_PROCESS_SERVICE_IRP`: of the kind 4, number 0x40E, for who may read and write.
const REQUEST: u32 = 4 << 16 | 3 << 14 | 0x40E << 2;

// What a request begins with: the mark, and what is asked for. The numbers are those of the driver.
const MARK: u32 = u32::from_le_bytes(*b"DSWL");
const OPEN: u32 = 0;
const SEND: u32 = 1;
const NEXT: u32 = 2;
/// The longest message.
const LONGEST: usize = 512 << 10;

fn head(what: u32) -> [u8; 8] {
    let [mark, what] = [MARK, what].map(u32::to_le_bytes);
    std::array::from_fn(|at| if at < 4 { mark[at] } else { what[at - 4] })
}

fn event() -> io::Result<OwnedHandle> {
    // SAFETY: an event of this process's own, that is reset by hand and not set.
    let event = unsafe { CreateEventW(null(), 1, 0, null()) };
    match event.is_null() {
        true => Err(io::Error::last_os_error()),
        // SAFETY: it was made just now, and nobody else has it.
        false => Ok(unsafe { OwnedHandle::from_raw_handle(event) }),
    }
}

/// The name of the device of the guest's disk.
fn device() -> io::Result<Vec<u16>> {
    let disk = w!("ROOT\\DSWDISK\\0000");
    let there = CM_GET_DEVICE_INTERFACE_LIST_PRESENT;
    let mut len = 0;
    // SAFETY: the texts end with a zero, and there is room for the length.
    let asked = unsafe { CM_Get_Device_Interface_List_SizeW(&mut len, &PORTS, disk, there) };
    let mut names = vec![0u16; len as usize];
    let got = match asked {
        // SAFETY: there is as much room as said.
        CR_SUCCESS => unsafe {
            CM_Get_Device_Interface_ListW(&PORTS, disk, names.as_mut_ptr(), len, there)
        },
        failed => failed,
    };
    if got != CR_SUCCESS {
        return Err(io::Error::other(format!(
            "asking for the guest's disk: {got}"
        )));
    }
    // One name behind the other, each with a zero at its end.
    let first = names.split_inclusive(|unit| *unit == 0).next();
    let first = first.filter(|name| name.len() > 1);
    first
        .map(<[u16]>::to_vec)
        .ok_or_else(|| io::Error::from_raw_os_error(ERROR_FILE_NOT_FOUND as i32))
}

/// A request that the driver has, with the memory that it works in. Neither moves until the driver is done with them.
struct Asked {
    device: Arc<OwnedHandle>,
    done: OwnedHandle,
    state: Box<OVERLAPPED>,
    head: Box<[u8]>,
    room: Box<[u8]>,
    is_under_way: bool,
}

// SAFETY: what the state points to is this one's own event, and any thread may wait for it.
unsafe impl Send for Asked {}

impl Asked {
    /// Asks for `what`, saying `message`, with `room` for the answer.
    fn begin(
        device: &Arc<OwnedHandle>,
        what: u32,
        message: &[&[u8]],
        room: usize,
    ) -> io::Result<Asked> {
        let done = event()?;
        let mut all = head(what).to_vec();
        message.iter().for_each(|part| all.extend_from_slice(part));
        let mut asked = Asked {
            device: Arc::clone(device),
            state: Box::new(OVERLAPPED {
                hEvent: done.as_raw_handle(),
                // SAFETY: numbers and an address, which are all nothing.
                ..unsafe { std::mem::zeroed() }
            }),
            done,
            head: all.into(),
            room: vec![0; room].into(),
            is_under_way: false,
        };
        // SAFETY: all of it stays where it is until the driver is done, which `drop` waits for.
        let done = unsafe {
            DeviceIoControl(
                asked.device.as_raw_handle(),
                REQUEST,
                asked.head.as_ptr().cast(),
                asked.head.len() as u32,
                asked.room.as_mut_ptr().cast(),
                room as u32,
                null_mut(),
                &mut *asked.state,
            )
        };
        if done == 0 {
            let why = io::Error::last_os_error();
            if why.raw_os_error() != Some(ERROR_IO_PENDING as i32) {
                return Err(why);
            }
        }
        // Also one that was done at once sets the event and has its result there.
        asked.is_under_way = true;
        Ok(asked)
    }

    /// What came, when the driver is done.
    fn result(&mut self, waits: bool) -> io::Result<&[u8]> {
        let mut len = 0;
        // SAFETY: the request is this one's, and there is room for the length.
        let done = unsafe {
            GetOverlappedResult(
                self.device.as_raw_handle(),
                &*self.state,
                &mut len,
                waits.into(),
            )
        };
        self.is_under_way = false;
        match done {
            0 => Err(io::Error::last_os_error()),
            _ => Ok(self.room.get(..len as usize).unwrap_or_default()),
        }
    }
}

impl Drop for Asked {
    fn drop(&mut self) {
        if self.is_under_way {
            // SAFETY: the request is this one's. The driver gives it back at once, and until then the memory stays.
            unsafe { CancelIoEx(self.device.as_raw_handle(), &*self.state) };
            let _ = self.result(true);
        }
    }
}

/// What the connection and whoever sends on it or closes it have together.
struct Shared {
    device: Arc<OwnedHandle>,
    /// Set for good when it is over.
    ended: OwnedHandle,
    is_over: AtomicBool,
    /// One says something at a time, so that messages keep their order.
    says: Mutex<()>,
    /// The request to begin, which the driver has as long as this is there: by it the host hears that the program is gone.
    /// It is given back before the device is closed.
    open: Mutex<Option<Asked>>,
}

impl Shared {
    fn end(&self) {
        self.is_over.store(true, Ordering::SeqCst);
        // SAFETY: the event is this one's.
        unsafe { SetEvent(self.ended.as_raw_handle()) };
        drop(
            self.open
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .take(),
        );
    }

    /// Waits until the driver is done with `asked`, the connection is over, or `end` is there.
    fn wait(&self, asked: &Asked, end: Option<Instant>) -> Result<(), TransportError> {
        let both: [HANDLE; 2] = [self.ended.as_raw_handle(), asked.done.as_raw_handle()];
        let left = end.map(|end| end.saturating_duration_since(Instant::now()));
        // A part of a millisecond is one, so that nobody comes too early and asks again.
        let left = left.map(|left| left.as_micros().div_ceil(1000));
        let left = left.map_or(INFINITE, |left| {
            u32::try_from(left)
                .unwrap_or(INFINITE - 1)
                .min(INFINITE - 1)
        });
        // SAFETY: both are events that are there as long as this waits.
        match unsafe { WaitForMultipleObjects(2, both.as_ptr(), 0, left) } {
            WAIT_OBJECT_0 => Err(TransportError::Closed),
            WAIT_TIMEOUT => Err(TransportError::Timeout),
            WAIT_FAILED => Err(io::Error::last_os_error().into()),
            _ => Ok(()),
        }
    }

    fn send(&self, parts: &[&[u8]]) -> Result<(), TransportError> {
        let len: usize = parts.iter().map(|part| part.len()).sum();
        if len > LONGEST {
            let max = LONGEST;
            return Err(TransportError::FrameTooLarge { len, max });
        }
        let _one = self.says.lock().unwrap_or_else(PoisonError::into_inner);
        if self.is_over.load(Ordering::SeqCst) {
            return Err(TransportError::Closed);
        }
        let mut asked = Asked::begin(&self.device, SEND, parts, 0).map_err(why)?;
        self.wait(&asked, None)?;
        asked.result(false).map(|_| ()).map_err(why)
    }
}

/// How the driver says that the host has ended it, as the connection does.
fn why(error: io::Error) -> TransportError {
    match error.raw_os_error().map(|code| code as u32) {
        Some(ERROR_GRACEFUL_DISCONNECT | ERROR_OPERATION_ABORTED) => TransportError::Closed,
        Some(ERROR_ACCESS_DENIED) => TransportError::Unsupported(
            "only a program that runs as the system itself talks with the host".to_owned(),
        ),
        _ => error.into(),
    }
}

/// The host, for one program of the guest's system. Another program that comes takes its place.
pub struct Host {
    shared: Arc<Shared>,
    /// The request for the next message, which waits on when the time of a caller is over.
    next: Option<Asked>,
}

impl Host {
    /// Begins to talk with the host.
    pub fn connect() -> Result<Host, TransportError> {
        let name = device()?;
        // SAFETY: the name ends with a zero, and nothing else is given.
        let device = unsafe {
            CreateFileW(
                name.as_ptr(),
                GENERIC_READ | GENERIC_WRITE,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                null(),
                OPEN_EXISTING,
                FILE_FLAG_OVERLAPPED,
                null_mut(),
            )
        };
        if device == INVALID_HANDLE_VALUE {
            return Err(why(io::Error::last_os_error()));
        }
        // SAFETY: it was opened just now, and nobody else has it.
        let device = Arc::new(unsafe { OwnedHandle::from_raw_handle(device) });
        let shared = Arc::new(Shared {
            device,
            ended: event()?,
            is_over: AtomicBool::new(false),
            says: Mutex::new(()),
            open: Mutex::new(None),
        });
        // One that is refused is so at once, and any other stays with the driver.
        let asked = Asked::begin(&shared.device, OPEN, &[], 0).map_err(why)?;
        *shared.open.lock().unwrap_or_else(PoisonError::into_inner) = Some(asked);
        Ok(Host { shared, next: None })
    }
}

impl Connection for Host {
    fn send(&mut self, frame: &[u8]) -> Result<(), TransportError> {
        self.shared.send(&[frame])
    }

    fn send_parts(&mut self, parts: &[&[u8]]) -> Result<(), TransportError> {
        self.shared.send(parts)
    }

    fn recv(&mut self, timeout: Option<Duration>) -> Result<Vec<u8>, TransportError> {
        let end = timeout.map(|timeout| Instant::now() + timeout);
        if self.shared.is_over.load(Ordering::SeqCst) {
            return Err(TransportError::Closed);
        }
        let asked = match self.next.take() {
            Some(asked) => asked,
            None => Asked::begin(&self.shared.device, NEXT, &[], LONGEST).map_err(why)?,
        };
        let asked = self.next.insert(asked);
        self.shared.wait(asked, end)?;
        let message = asked.result(false).map(<[u8]>::to_vec).map_err(why);
        self.next = None;
        message
    }

    fn close(&mut self) {
        self.shared.end();
        self.next = None;
    }

    fn try_clone_sender(&self) -> Option<Box<dyn FrameSender>> {
        Some(Box::new(Says(Arc::clone(&self.shared))))
    }

    fn closer(&self) -> Result<Closer, TransportError> {
        let shared = Arc::clone(&self.shared);
        Ok(Closer::new(move || shared.end()))
    }
}

impl Drop for Host {
    fn drop(&mut self) {
        self.close();
    }
}

struct Says(Arc<Shared>);

impl FrameSender for Says {
    fn send(&mut self, frame: &[u8]) -> Result<(), TransportError> {
        self.0.send(&[frame])
    }

    fn send_parts(&mut self, parts: &[&[u8]]) -> Result<(), TransportError> {
        self.0.send(parts)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn w_fr5_a_request_begins_as_the_driver_reads_it() {
        assert_eq!(head(NEXT), *b"DSWL\x02\0\0\0");
        assert_eq!(MARK, 0x4C57_5344);
        // As Windows' headers have it.
        assert_eq!(REQUEST, 0x0004_D038);
    }

    #[test]
    fn w_fr5_a_computer_without_the_guests_disk_has_no_host_to_talk_with() {
        // The host of a guest is no guest: nothing there is opened.
        assert!(Host::connect().is_err());
    }
}
