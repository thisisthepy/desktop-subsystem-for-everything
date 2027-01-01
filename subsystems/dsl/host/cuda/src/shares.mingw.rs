//! What programs of the guest share of the GPU: which name leads to what of which worker.
//!
//! A program has a name of chance for what it shares, and the service alone knows what the name
//! leads to at the driver. A program that has one was given it by who shares.

use dsl_cuda_calls::{Shared, HANDLE};
use std::collections::HashMap;
use std::io;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use windows_sys::Win32::Foundation::{
    DuplicateHandle, DUPLICATE_CLOSE_SOURCE, DUPLICATE_SAME_ACCESS, HANDLE as Raw,
};
use windows_sys::Win32::Security::Cryptography::{
    BCryptGenRandom, BCRYPT_USE_SYSTEM_PREFERRED_RNG,
};
use windows_sys::Win32::System::Threading::GetCurrentProcess;

pub type Name = [u8; HANDLE];

enum Known {
    /// The driver's own name for it.
    Driver(Name),
    /// A hold on the memory itself.
    Memory(OwnedHandle),
}

struct Share {
    what: Shared,
    known: Known,
    /// Whose it ends with. `None`: with the file that stands for it.
    of: Option<[u64; 2]>,
}

#[derive(Default)]
pub struct Shares(HashMap<Name, Share>);

fn chance() -> io::Result<Name> {
    let mut name = [0; HANDLE];
    // SAFETY: room for as many bytes, and the host's own source of them.
    let made = unsafe {
        BCryptGenRandom(
            std::ptr::null_mut(),
            name.as_mut_ptr(),
            name.len() as u32,
            BCRYPT_USE_SYSTEM_PREFERRED_RNG,
        )
    };
    if made < 0 {
        return Err(io::Error::other(format!("no chance: {made:#x}")));
    }
    Ok(name)
}

/// `handle` of process `from` as one of `to`, both of which this process may do that with.
fn passed(from: Raw, handle: Raw, to: Raw, more: u32) -> io::Result<Raw> {
    let mut made = std::ptr::null_mut();
    // SAFETY: two processes, a number the first knows a handle by, and a place to write.
    let done = unsafe {
        DuplicateHandle(
            from,
            handle,
            to,
            &mut made,
            0,
            0,
            DUPLICATE_SAME_ACCESS | more,
        )
    };
    if done == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(made)
}

fn current() -> Raw {
    // SAFETY: gives a constant.
    unsafe { GetCurrentProcess() }
}

fn word(bytes: &Name) -> u64 {
    crate::word_at(bytes, 0)
}

impl Shares {
    /// Worker `of`, whose process is `process`, shares what its driver knows by `known`.
    pub fn add(
        &mut self,
        what: Shared,
        known: &Name,
        of: [u64; 2],
        process: Raw,
    ) -> io::Result<Name> {
        let known = match what {
            Shared::Allocation => {
                let theirs = word(known) as usize as Raw;
                let ours = passed(process, theirs, current(), DUPLICATE_CLOSE_SOURCE)?;
                // SAFETY: made just now for this process, and nobody else has it.
                Known::Memory(unsafe { OwnedHandle::from_raw_handle(ours.cast()) })
            }
            Shared::Memory | Shared::Event => Known::Driver(*known),
        };
        let name = chance()?;
        let of = Some(of);
        self.0.insert(name, Share { what, known, of });
        Ok(name)
    }

    /// What `name` leads to, for the driver in `process`.
    pub fn find(&self, what: Shared, name: &Name, process: Raw) -> Option<Name> {
        let share = self.0.get(name).filter(|share| share.what == what)?;
        match &share.known {
            Known::Driver(known) => Some(*known),
            Known::Memory(ours) => {
                let theirs = passed(current(), ours.as_raw_handle().cast(), process, 0).ok()?;
                let mut known = [0; HANDLE];
                crate::put_word(&mut known, 0, theirs as usize as u64);
                Some(known)
            }
        }
    }

    /// A file stands for the memory `name` leads to from now on. Whether there is such memory,
    /// which had none and is of worker `of`.
    pub fn held(&mut self, name: &Name, of: [u64; 2]) -> bool {
        match self.0.get_mut(name) {
            Some(share) if share.what == Shared::Allocation && share.of == Some(of) => {
                share.of = None;
                true
            }
            _ => false,
        }
    }

    pub fn remove(&mut self, name: &Name) {
        self.0.remove(name);
    }

    /// Worker `of` shares `name` no more.
    pub fn unshare(&mut self, name: &Name, of: [u64; 2]) {
        if self.0.get(name).is_some_and(|share| share.of == Some(of)) {
            self.0.remove(name);
        }
    }

    /// The worker `of` ended, and the driver with it.
    pub fn over(&mut self, of: [u64; 2]) {
        self.0.retain(|_, share| share.of != Some(of));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dsx_process::pipe::event;
    use std::os::windows::io::IntoRawHandle;

    const FIRST: [u64; 2] = [1, 2];
    const SECOND: [u64; 2] = [3, 4];

    fn allocation() -> Name {
        let mut known = [0; HANDLE];
        let handle = event().unwrap().into_raw_handle();
        crate::put_word(&mut known, 0, handle as usize as u64);
        known
    }

    fn close(known: &Name) {
        // SAFETY: a handle that was made for this process, once.
        drop(unsafe { OwnedHandle::from_raw_handle(word(known) as usize as _) });
    }

    #[test]
    fn lfr8_only_a_name_that_was_given_leads_to_what_a_program_shares() {
        let mut shares = Shares::default();
        let known = [7; HANDLE];
        let name = shares
            .add(Shared::Memory, &known, FIRST, current())
            .unwrap();
        assert_ne!(name, known, "the driver's own name got out");
        let find = |shares: &Shares, what, name| shares.find(what, name, current());
        assert_eq!(find(&shares, Shared::Memory, &name), Some(known));
        assert_eq!(find(&shares, Shared::Event, &name), None);
        assert_eq!(find(&shares, Shared::Memory, &known), None);
        let mut near = name;
        near[63] ^= 1;
        assert_eq!(find(&shares, Shared::Memory, &near), None);
        let again = shares
            .add(Shared::Memory, &known, FIRST, current())
            .unwrap();
        assert_ne!(again, name);
        // Another program cannot take it away.
        shares.unshare(&name, SECOND);
        assert!(find(&shares, Shared::Memory, &name).is_some());
        shares.unshare(&name, FIRST);
        assert_eq!(find(&shares, Shared::Memory, &name), None);
        shares.over(FIRST);
        assert_eq!(find(&shares, Shared::Memory, &again), None);
    }

    #[test]
    fn lfr8_memory_given_as_a_file_outlives_the_program_that_made_it() {
        let mut shares = Shares::default();
        let add = |shares: &mut Shares| {
            shares
                .add(Shared::Allocation, &allocation(), FIRST, current())
                .unwrap()
        };
        let (file, none) = (add(&mut shares), add(&mut shares));
        assert!(!shares.held(&file, SECOND));
        assert!(shares.held(&file, FIRST) && !shares.held(&file, FIRST));
        shares.over(FIRST);
        assert!(shares.find(Shared::Allocation, &none, current()).is_none());
        let found = shares.find(Shared::Allocation, &file, current()).unwrap();
        close(&found);
        // The last one who had the file closed it.
        shares.remove(&file);
        assert!(shares.find(Shared::Allocation, &file, current()).is_none());
    }
}
