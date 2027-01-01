//! What Windows refuses a guest process's host process, who asks for names for one, and the kernel's
//! process, from its first instruction on: it is said where the process is made, Windows' own kernel
//! keeps to it, and nothing in the process can take it back.
//!
//! A guest process runs a program of ours, Windows' own libraries and nothing else. It starts no
//! program, shows no window, makes no code of its own and changes none: a guest's code is in its
//! compartment, whose pages this process maps as data.
//!
//! Control flow guard is not among these. Windows checks only programs that were built with it,
//! which these are not, and it adds a check to every indirect call.

use std::io::{Error, Result};
use std::ptr::{null, null_mut};
use windows_sys::Win32::System::Threading::{
    UpdateProcThreadAttribute, LPPROC_THREAD_ATTRIBUTE_LIST,
    PROC_THREAD_ATTRIBUTE_CHILD_PROCESS_POLICY, PROC_THREAD_ATTRIBUTE_MITIGATION_POLICY,
};
use windows_sys::Win32::System::WindowsProgramming::PROCESS_CREATION_CHILD_PROCESS_RESTRICTED;

/// One entry of a start's list, whose value the list names by where it is.
pub(crate) enum Limit {
    Children(&'static u32),
    Mitigations(&'static u64),
}

// Windows' own headers name these, and the crate its other calls come from does not. Each is the
// policy's "always on".
/// A heap whose own records were written over ends the process.
const NO_BROKEN_HEAPS: u64 = 1 << 12;
/// A call with a handle that is none raises an exception.
const STRICT_HANDLE_CHECKS: u64 = 1 << 24;
/// No call reaches win32k, the part of Windows' kernel for windows and drawing.
const NO_WIN32K: u64 = 1 << 28;
/// None of the libraries that other programs have Windows load everywhere: AppInit libraries,
/// layered socket providers, global hooks, old input methods.
const NO_EXTENSION_POINTS: u64 = 1 << 32;
/// No memory becomes code, and no code is changed.
const NO_DYNAMIC_CODE: u64 = 1 << 36;
/// No library from another computer.
const NO_REMOTE_IMAGES: u64 = 1 << 52;
/// No library that a program of low integrity could have written.
const NO_LOW_IMAGES: u64 = 1 << 56;

static NO_PROGRAMS: u32 = PROCESS_CREATION_CHILD_PROCESS_RESTRICTED;
static GUESTS: u64 = NO_BROKEN_HEAPS
    | STRICT_HANDLE_CHECKS
    | NO_WIN32K
    | NO_EXTENSION_POINTS
    | NO_DYNAMIC_CODE
    | NO_REMOTE_IMAGES
    | NO_LOW_IMAGES;
static KERNELS: u64 = NO_BROKEN_HEAPS | NO_EXTENSION_POINTS | NO_REMOTE_IMAGES | NO_LOW_IMAGES;

/// What a guest process is refused, and who asks the host for names for one.
pub(crate) static OF_A_GUEST: [Limit; 2] =
    [Limit::Children(&NO_PROGRAMS), Limit::Mitigations(&GUESTS)];

/// What the kernel's process is refused. It starts the guest processes, and the guest's kernel makes
/// code of the guest's packet filters. The host's libraries for sound, video and cameras, and those
/// that a device's maker adds to them, run in it: they may use win32k, and one that closes a handle
/// twice is not to end the guest.
pub(crate) static OF_THE_KERNEL: [Limit; 1] = [Limit::Mitigations(&KERNELS)];

/// Has the start that `list` is for refuse its process all of `limits`.
///
/// # Safety
///
/// `list` was begun with room for as many more entries.
pub(crate) unsafe fn add(list: LPPROC_THREAD_ATTRIBUTE_LIST, limits: &[Limit]) -> Result<()> {
    for limit in limits {
        let (which, value, size) = match *limit {
            Limit::Children(value) => (
                PROC_THREAD_ATTRIBUTE_CHILD_PROCESS_POLICY,
                std::ptr::from_ref(value).cast(),
                size_of_val(value),
            ),
            Limit::Mitigations(value) => (
                PROC_THREAD_ATTRIBUTE_MITIGATION_POLICY,
                std::ptr::from_ref(value).cast(),
                size_of_val(value),
            ),
        };
        // SAFETY: the caller's contract, and the values are there for good.
        let added = unsafe {
            UpdateProcThreadAttribute(list, 0, which as usize, value, size, null_mut(), null())
        };
        if added == 0 {
            return Err(Error::last_os_error());
        }
    }
    Ok(())
}
