//! A file that one process at a time holds. The host lets go of it when that process ends, however
//! it ends, so nothing is left behind that has to be cleaned up.

use std::fs::File;
use std::io;
use std::path::Path;

#[cfg_attr(windows, path = "lock.mingw.rs")]
#[cfg_attr(not(windows), path = "lock.posix.rs")]
mod host;

/// Holds the file until this is dropped.
#[derive(Debug)]
pub struct Lock {
    /// On Windows it is only kept open.
    #[cfg_attr(windows, expect(dead_code))]
    file: File,
    /// Another program holds it too.
    #[cfg(not(windows))]
    given: std::sync::atomic::AtomicBool,
}

impl Lock {
    /// Holds the file at `path`, which is made if there is none. `None` when another process
    /// has it.
    pub fn take(path: &Path) -> io::Result<Option<Lock>> {
        Ok(host::take(path)?.map(Lock::of))
    }

    /// [`Lock::take`], sleeping while another process has it. The host wakes this one when that
    /// lets go.
    pub fn wait(path: &Path) -> io::Result<Lock> {
        host::wait(path).map(Lock::of)
    }

    fn of(file: File) -> Lock {
        Lock {
            file,
            #[cfg(not(windows))]
            given: false.into(),
        }
    }

    /// The open file, for a program that is given it. It holds it too then, also after this is
    /// dropped.
    #[cfg(not(windows))]
    pub fn give(&self) -> &File {
        self.given.store(true, std::sync::atomic::Ordering::Relaxed);
        &self.file
    }
}

/// A program that this process starts meanwhile has a copy of every open file until it runs, and
/// the host counts one with such a copy as held. So it is let go of in words, for every copy.
#[cfg(not(windows))]
impl Drop for Lock {
    fn drop(&mut self) {
        if !*self.given.get_mut() {
            host::let_go(&self.file);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_is_held_once_at_a_time() {
        let path = std::env::temp_dir().join(format!("dsx-lock-{}", std::process::id()));
        let held = Lock::take(&path).unwrap();
        assert!(held.is_some());
        assert!(Lock::take(&path).unwrap().is_none());
        drop(held);
        assert!(Lock::take(&path).unwrap().is_some());
        std::fs::remove_file(&path).unwrap();
    }

    /// As a program has it that was just started and does not run yet.
    #[cfg(not(windows))]
    #[test]
    fn a_copy_of_the_open_file_holds_it_only_when_it_was_given() {
        let path = std::env::temp_dir().join(format!("dsx-lock-copy-{}", std::process::id()));
        let held = Lock::take(&path).unwrap().unwrap();
        let copy = held.file.try_clone().unwrap();
        drop(held);
        let held = Lock::take(&path).unwrap().expect("a copy holds it");
        drop(copy);
        let given = held.give().try_clone().unwrap();
        drop(held);
        assert!(Lock::take(&path).unwrap().is_none());
        drop(given);
        assert!(Lock::take(&path).unwrap().is_some());
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn a_wait_ends_when_the_holder_lets_go() {
        let path = std::env::temp_dir().join(format!("dsx-lock-wait-{}", std::process::id()));
        let held = Lock::take(&path).unwrap().unwrap();
        let (says, hears) = std::sync::mpsc::channel();
        let place = path.clone();
        let waiting = std::thread::spawn(move || {
            let held = Lock::wait(&place).unwrap();
            says.send(()).unwrap();
            drop(held);
        });
        assert!(hears.try_recv().is_err());
        drop(held);
        hears.recv().unwrap();
        waiting.join().unwrap();
        std::fs::remove_file(&path).unwrap();
    }
}
