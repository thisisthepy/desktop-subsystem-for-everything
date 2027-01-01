//! A word that macOS gives to all programs (`notify(3)`), followed on a queue of this one's: no thread waits for it.

use block2::{Block, RcBlock};
use objc2::runtime::AnyObject;
use std::ffi::{c_char, c_int, c_void, CStr};
use std::io::{Error, Result};

extern "C" {
    fn notify_register_dispatch(
        name: *const c_char,
        token: *mut c_int,
        queue: *mut c_void,
        handler: &Block<dyn Fn(c_int)>,
    ) -> u32;
    fn notify_cancel(token: c_int) -> u32;
    fn dispatch_queue_create(label: *const c_char, attributes: *const c_void) -> *mut AnyObject;
    fn dispatch_release(object: *mut c_void);
    fn dispatch_sync_f(queue: *mut c_void, context: *mut c_void, work: extern "C" fn(*mut c_void));
}

pub(crate) struct Notification {
    token: c_int,
    queue: *mut c_void,
}

// SAFETY: a queue and a token are used from any thread.
unsafe impl Send for Notification {}
// SAFETY: as above; nothing of it changes.
unsafe impl Sync for Notification {}

impl Notification {
    /// Calls `changed` when `name` is posted, on a queue that is called `label`.
    pub(crate) fn new(
        name: &CStr,
        label: &CStr,
        changed: Box<dyn Fn() + Send + Sync>,
    ) -> Result<Self> {
        // SAFETY: a C string, and no attributes: one block after the other.
        let queue =
            unsafe { dispatch_queue_create(label.as_ptr(), std::ptr::null()) }.cast::<c_void>();
        if queue.is_null() {
            return Err(Error::other("no queue"));
        }
        let handler = RcBlock::new(move |_: c_int| changed());
        let mut token = 0;
        // SAFETY: a C string, a number to be written, a queue that is there, and a block of the type that is documented,
        // which the call copies.
        let status =
            unsafe { notify_register_dispatch(name.as_ptr(), &mut token, queue, &handler) };
        if status != 0 {
            // SAFETY: made above, and nobody has it.
            unsafe { dispatch_release(queue) };
            return Err(Error::other(format!(
                "macOS does not tell of it ({status})"
            )));
        }
        Ok(Self { token, queue })
    }
}

impl Drop for Notification {
    fn drop(&mut self) {
        extern "C" fn nothing(_: *mut c_void) {}
        // SAFETY: the token and the queue are this one's. What the queue has begun is over once it did nothing.
        unsafe {
            notify_cancel(self.token);
            dispatch_sync_f(self.queue, std::ptr::null_mut(), nothing);
            dispatch_release(self.queue);
        }
    }
}
