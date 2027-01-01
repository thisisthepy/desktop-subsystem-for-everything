//! The Mac's name of the computer, and macOS's word to all programs that it changed (`kNotifySCHostNameChange` of
//! `notify_keys.h`).

use std::ffi::{c_char, c_int};
use std::io::Result;

use crate::notification::Notification;

extern "C" {
    fn gethostname(name: *mut c_char, length: usize) -> c_int;
}

pub(super) fn now() -> Option<String> {
    let mut name = [0u8; 256];
    // SAFETY: room of as many bytes as is said.
    if unsafe { gethostname(name.as_mut_ptr().cast(), name.len()) } != 0 {
        return None;
    }
    let length = name.iter().position(|byte| *byte == 0)?;
    super::without_domain(&String::from_utf8_lossy(&name[..length]))
}

pub(super) struct Watch(#[allow(dead_code)] Notification);

impl Watch {
    pub(super) fn new(changed: Box<dyn Fn() + Send + Sync>) -> Result<Self> {
        let label = c"org.thisisthepy.dsx.host-name";
        Notification::new(c"com.apple.system.hostname", label, changed).map(Self)
    }
}
