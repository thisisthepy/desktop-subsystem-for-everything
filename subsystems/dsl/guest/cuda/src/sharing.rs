//! Memory and events that another program of the guest opens.
//!
//! The driver of the host does the sharing, between the processes that have it for the two
//! programs. What a program gives the other is 64 bytes that say nothing: the host knows by them
//! what is meant, and nobody can guess them. A program that has them was given them.
//!
//! Memory made for it can also be given as a file (`CU_MEM_HANDLE_TYPE_POSIX_FILE_DESCRIPTOR`).
//! That is a connection to the host with the 64 bytes in it, which stay there for everyone who
//! has the file. The host keeps the memory for as long as anyone does.

use crate::calls::wire;
use crate::{either, error, give, Bytes, LINES};
use dsl_cuda_calls::{Shared, HANDLE};
use std::collections::BTreeSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard};

/// `CU_MEM_HANDLE_TYPE_POSIX_FILE_DESCRIPTOR`, and the kind the host's driver has for it.
const FILE: u32 = 1;
const HOSTS: u32 = 2;

/// The events another program may know, and whether there ever was one.
static EVENTS: Mutex<BTreeSet<u64>> = Mutex::new(BTreeSet::new());
static ANY: AtomicBool = AtomicBool::new(false);

fn events() -> MutexGuard<'static, BTreeSet<u64>> {
    EVENTS.lock().unwrap_or_else(|held| held.into_inner())
}

fn shared(event: u64) {
    events().insert(event);
    ANY.store(true, Ordering::Release);
}

fn is_shared(event: u64) -> bool {
    ANY.load(Ordering::Acquire) && events().contains(&event)
}

/// A call that only writes itself down is done when the host comes to it. Among the calls of one
/// program that is in order. Another program hears of this one by other ways, and its calls have
/// to find what this one did before it said anything.
fn told(event: u64, result: i32) -> i32 {
    if result != 0 || !is_shared(event) {
        return result;
    }
    // A mark nobody made: the host has nothing to wait for but the calls before.
    // SAFETY: a number.
    unsafe { wire::reach(u32::MAX) }
}

/// The kinds of handles a program of the guest knows, from those the host's driver has.
pub fn kinds(of_host: u32) -> u32 {
    if of_host & HOSTS != 0 {
        FILE
    } else {
        0
    }
}

fn share(what: Shared, of: u64, to: *mut u8) -> i32 {
    if to.is_null() {
        return error::INVALID_VALUE;
    }
    // SAFETY: the caller's room, of a handle's size.
    unsafe { wire::share(what as u32, of, to, HANDLE) }
}

/// `CUdevice_attribute`, those whose answer is another one here.
mod device {
    pub const FILES: i32 = 103;
    pub const HOSTS_HANDLES: i32 = 104;
    pub const HOSTS_NUMBERS: i32 = 105;
    pub const POOLS: i32 = 119;
}

/// The exported functions.
#[allow(non_snake_case, clippy::missing_safety_doc, unsafe_op_in_unsafe_fn)]
pub mod exports {
    use super::*;
    use crate::done;

    pub unsafe fn cuIpcGetMemHandle(pHandle: *mut u8, dptr: u64) -> i32 {
        share(Shared::Memory, dptr, pHandle)
    }

    pub unsafe fn cuIpcOpenMemHandle_v2(pdptr: *mut u8, handle: Bytes<64>, Flags: u32) -> i32 {
        wire::open_shared_memory(pdptr, handle.0.as_ptr(), HANDLE, Flags)
    }

    pub unsafe fn cuIpcOpenMemHandle(pdptr: *mut u8, handle: Bytes<64>, Flags: u32) -> i32 {
        cuIpcOpenMemHandle_v2(pdptr, handle, Flags)
    }

    pub unsafe fn cuIpcGetEventHandle(pHandle: *mut u8, event: u64) -> i32 {
        share(Shared::Event, event, pHandle)
    }

    pub unsafe fn cuIpcOpenEventHandle(phEvent: *mut u8, handle: Bytes<64>) -> i32 {
        if phEvent.is_null() {
            return error::INVALID_VALUE;
        }
        let mut event = 0u64;
        done!(wire::open_shared_event(
            (&raw mut event).cast(),
            handle.0.as_ptr(),
            HANDLE
        ));
        shared(event);
        give(phEvent, event);
        0
    }

    pub unsafe fn cuEventCreate(phEvent: *mut u8, Flags: u32) -> i32 {
        /// `CU_EVENT_INTERPROCESS`.
        const INTERPROCESS: u32 = 4;
        if phEvent.is_null() {
            return error::INVALID_VALUE;
        }
        let mut event = 0u64;
        done!(wire::cuEventCreate((&raw mut event).cast(), Flags));
        if Flags & INTERPROCESS != 0 {
            shared(event);
        }
        give(phEvent, event);
        0
    }

    pub unsafe fn cuEventDestroy_v2(hEvent: u64) -> i32 {
        destroyed(hEvent, wire::cuEventDestroy_v2(hEvent))
    }

    pub unsafe fn cuEventDestroy(hEvent: u64) -> i32 {
        destroyed(hEvent, wire::cuEventDestroy(hEvent))
    }

    fn destroyed(event: u64, result: i32) -> i32 {
        if result == 0 && ANY.load(Ordering::Acquire) {
            events().remove(&event);
        }
        result
    }

    pub unsafe fn cuEventRecord(hEvent: u64, hStream: u64, own: bool) -> i32 {
        let result = either!(own, cuEventRecord, cuEventRecord_ptsz, (hEvent, hStream));
        told(hEvent, result)
    }

    pub unsafe fn cuEventRecordWithFlags(hEvent: u64, hStream: u64, flags: u32, own: bool) -> i32 {
        let result = either!(
            own,
            cuEventRecordWithFlags,
            cuEventRecordWithFlags_ptsz,
            (hEvent, hStream, flags)
        );
        told(hEvent, result)
    }

    /// It waits for what was recorded by now, and the other program may record again as soon as
    /// it hears that this was called.
    pub unsafe fn cuStreamWaitEvent(hStream: u64, hEvent: u64, Flags: u32, own: bool) -> i32 {
        let result = either!(
            own,
            cuStreamWaitEvent,
            cuStreamWaitEvent_ptsz,
            (hStream, hEvent, Flags)
        );
        told(hEvent, result)
    }

    pub unsafe fn cuMemExportToShareableHandle(
        shareableHandle: u64,
        handle: u64,
        handleType: u32,
        flags: u64,
    ) -> i32 {
        if shareableHandle == 0 || flags != 0 {
            return error::INVALID_VALUE;
        }
        if handleType != FILE {
            return LINES.unsupported("sharing memory of the GPU as something else than a file");
        }
        let mut name = [0u8; HANDLE];
        done!(share(Shared::Allocation, handle, name.as_mut_ptr()));
        match LINES.hand_over(&name) {
            Ok(file) => {
                give(shareableHandle as *mut u8, file);
                0
            }
            Err(error) => error,
        }
    }

    /// For a file the value itself is its number, and not an address.
    pub unsafe fn cuMemImportFromShareableHandle(
        handle: *mut u8,
        osHandle: u64,
        shHandleType: u32,
    ) -> i32 {
        if handle.is_null() {
            return error::INVALID_VALUE;
        }
        if shHandleType != FILE {
            return LINES.unsupported("memory of the GPU shared as something else than a file");
        }
        match LINES.handed(osHandle as i32) {
            Ok(name) => wire::import_memory(handle, name.as_ptr(), HANDLE),
            Err(_) => error::INVALID_HANDLE,
        }
    }

    pub unsafe fn cuMemGetAllocationPropertiesFromHandle(prop: *mut u8, handle: u64) -> i32 {
        if prop.is_null() {
            return error::INVALID_VALUE;
        }
        // CUmemAllocationProp: a type, the kinds of handles, a place, and a word of the host's.
        let mut found = [0u32; 8];
        done!(wire::cuMemGetAllocationPropertiesFromHandle(
            found.as_mut_ptr().cast(),
            handle
        ));
        found[1] = kinds(found[1]);
        (found[4], found[5]) = (0, 0);
        give(prop, found);
        0
    }

    pub unsafe fn cuDeviceGetAttribute(pi: *mut u8, attrib: u32, dev: i32) -> i32 {
        let asked = match attrib as i32 {
            device::FILES => device::HOSTS_HANDLES as u32,
            _ => attrib,
        };
        done!(wire::cuDeviceGetAttribute(pi, asked, dev));
        // Handles of the host's are nothing a program here could use, and pools are not shared.
        if [device::HOSTS_HANDLES, device::HOSTS_NUMBERS, device::POOLS].contains(&(attrib as i32))
        {
            give(pi, 0i32);
        }
        0
    }
}
