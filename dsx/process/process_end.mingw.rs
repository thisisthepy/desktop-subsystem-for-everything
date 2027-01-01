//! By the program's handle, which one of Windows' own waiting threads waits for with others.

use std::ffi::c_void;
use std::io;

use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_INVALID_PARAMETER, HANDLE, INVALID_HANDLE_VALUE,
};
use windows_sys::Win32::System::Threading::{
    OpenProcess, RegisterWaitForSingleObject, UnregisterWaitEx, INFINITE, PROCESS_SYNCHRONIZE,
    WT_EXECUTEONLYONCE,
};

/// A program that is open, for as long as this is there.
pub struct Program(HANDLE);

impl Drop for Program {
    fn drop(&mut self) {
        // SAFETY: the handle that `open` made, closed once.
        unsafe { CloseHandle(self.0) };
    }
}

type Ended = Box<dyn FnMut() + Send>;

pub struct Follows {
    wait: HANDLE,
    ended: *mut Ended,
    _program: Program,
}

// SAFETY: the wait may be ended from any thread, and what it calls is `Send` and is called by one thread once.
unsafe impl Send for Follows {}

/// The program, or `None` for one that is gone.
pub fn open(process: u32) -> io::Result<Option<Program>> {
    // SAFETY: a call that takes numbers.
    let handle = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, 0, process) };
    if handle.is_null() {
        let why = io::Error::last_os_error();
        // What Windows says of a number that no program has.
        return match why.raw_os_error() {
            Some(code) if code as u32 == ERROR_INVALID_PARAMETER => Ok(None),
            _ => Err(why),
        };
    }
    Ok(Some(Program(handle)))
}

unsafe extern "system" fn over(ended: *mut c_void, _: bool) {
    // SAFETY: the box that `follow` made, which lives until the wait is over.
    let ended = unsafe { &mut *ended.cast::<Ended>() };
    // A panic must not cross into Windows.
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(ended));
}

pub fn follow(program: Program, ended: impl FnMut() + Send + 'static) -> io::Result<Follows> {
    let ended = Box::into_raw(Box::new(Box::new(ended) as Ended));
    let mut wait: HANDLE = std::ptr::null_mut();
    // SAFETY: the handle and the box live until Drop has ended the wait.
    let registered = unsafe {
        RegisterWaitForSingleObject(
            &mut wait,
            program.0,
            Some(over),
            ended.cast::<c_void>(),
            INFINITE,
            WT_EXECUTEONLYONCE,
        )
    };
    if registered == 0 {
        let why = io::Error::last_os_error();
        // SAFETY: no wait has it.
        drop(unsafe { Box::from_raw(ended) });
        return Err(why);
    }
    Ok(Follows {
        wait,
        ended,
        _program: program,
    })
}

impl Drop for Follows {
    fn drop(&mut self) {
        // SAFETY: waits until a call that is under way has returned, so nobody has the box after.
        unsafe {
            UnregisterWaitEx(self.wait, INVALID_HANDLE_VALUE);
            drop(Box::from_raw(self.ended));
        }
    }
}
