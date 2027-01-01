//! The Mac's time zone: `/etc/localtime` leads to it, and macOS tells all programs when that changed
//! (`kNotifyTimeZoneChange` of `notify_keys.h`).

use std::io::Result;
use std::path::Path;

use crate::notification::Notification;

pub(super) fn now() -> Option<String> {
    super::of_link(Path::new("/etc/localtime"))
}

pub(super) struct Watch(#[allow(dead_code)] Notification);

impl Watch {
    pub(super) fn new(changed: Box<dyn Fn() + Send + Sync>) -> Result<Self> {
        let label = c"org.thisisthepy.dsx.time-zone";
        Notification::new(c"com.apple.system.timezone", label, changed).map(Self)
    }
}
