//! Has the host run what the user waits for on its fastest processors, where they are not all alike: for whoever
//! measures what that brings ([`Trial::Fast`]). The host takes it as a wish of the process's (CPU sets) and
//! goes on deciding where each thread runs. No thread is tied to a processor.

use super::Level;
use dsx_kernel::processors::Trial;
use std::sync::OnceLock;
use windows_sys::Win32::Foundation::HANDLE;
use windows_sys::Win32::System::SystemInformation::{
    GetSystemCpuSetInformation, SYSTEM_CPU_SET_INFORMATION,
};
use windows_sys::Win32::System::Threading::SetProcessDefaultCpuSets;

/// The numbers of the host's fastest processors, by the number and the class of each. None where all are of one
/// class: there is nothing to choose then.
fn fastest(all: &[(u32, u8)]) -> Vec<u32> {
    let class = all.iter().map(|one| one.1).max().unwrap_or(0);
    let fast: Vec<u32> = (all.iter())
        .filter(|one| one.1 == class)
        .map(|one| one.0)
        .collect();
    match fast.len() == all.len() {
        true => Vec::new(),
        false => fast,
    }
}

/// Every processor of the host's, by its number for the calls below and its class: a higher one is faster.
fn processors() -> Vec<(u32, u8)> {
    let mut length = 0;
    // SAFETY: with no room, the call only says how much it needs. No process is named.
    unsafe {
        GetSystemCpuSetInformation(
            std::ptr::null_mut(),
            0,
            &mut length,
            std::ptr::null_mut(),
            0,
        )
    };
    let one = size_of::<SYSTEM_CPU_SET_INFORMATION>();
    let mut sets = vec![SYSTEM_CPU_SET_INFORMATION::default(); length as usize / one];
    // SAFETY: the buffer has room for `length` bytes, and each entry is one structure long.
    let read = unsafe {
        GetSystemCpuSetInformation(
            sets.as_mut_ptr(),
            length,
            &mut length,
            std::ptr::null_mut(),
            0,
        )
    };
    if read == 0 {
        return Vec::new();
    }
    (sets.iter())
        // SAFETY: the system knows no other kind of entry, and wrote each.
        .map(|set| unsafe { set.Anonymous.CpuSet })
        .map(|set| (set.Id, set.EfficiencyClass))
        .collect()
}

/// Tells the host what `level` means for the process of `process`: one that the user waits for is to run on the
/// fastest processors, and any other wherever the host likes.
pub(super) fn tell(process: HANDLE, level: Level) {
    static FASTEST: OnceLock<Vec<u32>> = OnceLock::new();
    if Trial::asked() != Trial::Fast {
        return;
    }
    let fast = FASTEST.get_or_init(|| {
        let all = processors();
        let fast = fastest(&all);
        eprintln!(
            "processors: {} of {} are the fastest",
            fast.len(),
            all.len()
        );
        fast
    });
    let (sets, count) = match level {
        Level::Raised if !fast.is_empty() => (fast.as_ptr(), fast.len() as u32),
        _ => (std::ptr::null(), 0),
    };
    // SAFETY: the caller's handle is open, and the numbers are as many as the call is told.
    if unsafe { SetProcessDefaultCpuSets(process, sets, count) } == 0 {
        eprintln!(
            "processors: the host was not told of a process: {}",
            std::io::Error::last_os_error()
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nfr10_only_a_host_whose_processors_differ_has_fastest_ones() {
        assert_eq!(fastest(&[(256, 1), (257, 0), (258, 1)]), [256, 258]);
        assert_eq!(fastest(&[(256, 0), (257, 0)]), []);
        assert_eq!(fastest(&[]), []);
    }
}
