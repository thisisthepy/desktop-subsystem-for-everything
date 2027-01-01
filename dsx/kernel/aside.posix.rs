//! [`super::does`] on a thread for it. No call of the kernel's waits for a guest process on these hosts so far.

use super::Work;
use std::sync::{Arc, Mutex, PoisonError};

/// Has a thread do `work`, or gives it back.
pub(super) fn give(work: Work) -> Result<(), Work> {
    let given = Arc::new(Mutex::new(Some(work)));
    let theirs = given.clone();
    let take = |it: &Mutex<Option<Work>>| it.lock().unwrap_or_else(PoisonError::into_inner).take();
    let does = move || {
        if let Some(work) = take(&theirs) {
            work();
        }
    };
    match std::thread::Builder::new()
        .name("dsx-aside".into())
        .spawn(does)
    {
        Ok(_) => Ok(()),
        Err(_) => take(&given).map_or(Ok(()), Err),
    }
}
