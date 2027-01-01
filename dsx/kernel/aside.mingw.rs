//! [`super::does`] by the thread pool that Windows keeps for the process, which waits for the ends of guest processes
//! and for the host's programs too.

use super::Work;
use std::ffi::c_void;
use windows_sys::Win32::System::Threading::{
    CallbackMayRunLong, TrySubmitThreadpoolCallback, PTP_CALLBACK_INSTANCE,
};

/// Has a thread of the pool do `work`, or gives it back.
pub(super) fn give(work: Work) -> Result<(), Work> {
    let given: *mut Work = Box::into_raw(Box::new(work));
    // SAFETY: the call back gets `given` once, or never when this says so.
    if unsafe { TrySubmitThreadpoolCallback(Some(does), given.cast(), std::ptr::null()) } == 0 {
        // SAFETY: nobody else has it.
        return Err(*unsafe { Box::from_raw(given) });
    }
    Ok(())
}

unsafe extern "system" fn does(instance: PTP_CALLBACK_INSTANCE, given: *mut c_void) {
    // It may wait for the end of a process, which the pool tells on another of its threads.
    // SAFETY: the instance is this call's.
    unsafe { CallbackMayRunLong(instance) };
    // SAFETY: what `give` handed over, once.
    (unsafe { Box::from_raw(given.cast::<Work>()) })();
}
