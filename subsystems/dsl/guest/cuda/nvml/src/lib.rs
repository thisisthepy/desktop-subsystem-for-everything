//! `libnvidia-ml.so.1` of DSL's guest: NVIDIA's management library, asked of the host's.
//!
//! The exported functions are made from `calls/nvml.calls`. Those here are about processes, which
//! the guest and the host number differently: the host's library lists programs of the host, whose
//! numbers would be other programs' in the guest, so the lists of the guest are empty.

use dsl_cuda_calls::wire::{Malformed, Reader, Writer};
use dsl_cuda_calls::Library;
use dsl_cuda_link::{chosen, told, Errors, Export, Lines};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;

/// The exported functions, and in `wire` what goes to the host for each.
#[allow(
    non_snake_case,
    clippy::all,
    clippy::missing_safety_doc,
    unused_variables
)]
pub mod calls {
    use super::*;
    include!(concat!(env!("OUT_DIR"), "/calls.rs"));
}

/// `NVML_ERROR_UNINITIALIZED`.
const UNINITIALIZED: i32 = 1;
const INVALID: i32 = calls::INVALID;

/// This process's lines to the host.
pub static LINES: Management = Management {
    lines: Lines::new(
        Library::Nvml,
        calls::HASH,
        Errors {
            unsupported: calls::UNSUPPORTED,
            lost: calls::LOST,
            nothing: calls::NOTHING,
            copied: UNINITIALIZED,
        },
        copied,
    ),
    begun: Mutex::new(0),
    of: AtomicU64::new(0),
};

extern "C" fn copied() {
    LINES.lines.anew();
}

/// The lines, and how often the program began to use the library. A process that is copied from
/// one that uses it goes on using it, and is another process to the host, where it has to begin
/// again.
pub struct Management {
    lines: Lines,
    begun: Mutex<u32>,
    /// Which copy of the process `begun` was told to the host for.
    of: AtomicU64,
}

impl Management {
    fn call(
        &'static self,
        number: u32,
        waits: bool,
        forget: u32,
        put: &mut dyn FnMut(&mut Writer),
        take: &mut dyn FnMut(&mut Reader<'_>) -> Result<(), Malformed>,
    ) -> i32 {
        let now = self.lines.copies();
        if self.of.load(Ordering::SeqCst) != now {
            let begun = self.begun.lock().unwrap_or_else(|held| held.into_inner());
            if self.of.swap(now, Ordering::SeqCst) != now {
                for _ in 0..*begun {
                    // SAFETY: a call without arguments.
                    unsafe { calls::wire::nvmlInit_v2() };
                }
            }
        }
        self.lines.call(number, waits, forget, put, take)
    }

    fn unsupported(&self, name: &str) -> i32 {
        self.lines.unsupported(name)
    }

    fn began(&self, result: i32) -> i32 {
        if result == 0 {
            *self.begun.lock().unwrap_or_else(|held| held.into_inner()) += 1;
        }
        result
    }
}

/// The names of errors, as NVIDIA's documentation of `nvmlReturn_t` has them. The host's own text
/// is used when there is a host.
fn text_of(result: i32) -> &'static std::ffi::CStr {
    static TEXTS: Mutex<std::collections::BTreeMap<i32, &'static std::ffi::CStr>> =
        Mutex::new(std::collections::BTreeMap::new());
    let mut texts = TEXTS.lock().unwrap_or_else(|held| held.into_inner());
    if let Some(text) = texts.get(&result) {
        return text;
    }
    let (mut bytes, mut size) = ([0u8; 256], 0usize);
    // SAFETY: room for as many bytes, and a word.
    let told = unsafe {
        calls::wire::text(
            result,
            bytes.as_mut_ptr(),
            bytes.len(),
            (&raw mut size).cast(),
        )
    };
    if told != 0 {
        // Not kept: the host may be there the next time.
        return match result {
            0 => c"Success",
            calls::NOTHING => c"Driver Not Loaded",
            calls::LOST => c"GPU is lost",
            calls::UNSUPPORTED => c"Not Supported",
            UNINITIALIZED => c"Uninitialized",
            _ => c"Unknown Error",
        };
    }
    let text = std::ffi::CString::new(&bytes[..size.min(bytes.len())]).unwrap_or_default();
    let text = Box::leak(text.into_boxed_c_str());
    texts.insert(result, text);
    text
}

/// The functions the definition says are the guest's own.
#[allow(non_snake_case, clippy::missing_safety_doc, unsafe_op_in_unsafe_fn)]
mod own {
    use super::*;

    pub unsafe fn nvmlInit_v2() -> i32 {
        LINES.began(calls::wire::nvmlInit_v2())
    }

    pub unsafe fn nvmlInit() -> i32 {
        LINES.began(calls::wire::nvmlInit())
    }

    pub unsafe fn nvmlInitWithFlags(flags: u32) -> i32 {
        LINES.began(calls::wire::nvmlInitWithFlags(flags))
    }

    pub unsafe fn nvmlShutdown() -> i32 {
        let result = calls::wire::nvmlShutdown();
        if result == 0 {
            let mut begun = LINES.begun.lock().unwrap_or_else(|held| held.into_inner());
            *begun = begun.saturating_sub(1);
        }
        result
    }

    /// `result` of having the count put to `to`, as one of the GPUs that a container was given.
    unsafe fn count(chosen: &[u32], result: i32, to: *mut u8) -> i32 {
        if result == 0 && !chosen.is_empty() {
            to.cast::<u32>().write_unaligned(chosen.len() as u32);
        }
        result
    }

    /// The host's number for the GPU that a container has as `index`.
    fn number(chosen: &[u32], index: u32) -> Option<u32> {
        if chosen.is_empty() {
            return Some(index);
        }
        chosen.get(index as usize).copied()
    }

    pub unsafe fn nvmlDeviceGetCount_v2(deviceCount: *mut u8) -> i32 {
        let result = calls::wire::nvmlDeviceGetCount_v2(deviceCount);
        count(chosen(), result, deviceCount)
    }

    pub unsafe fn nvmlDeviceGetCount(deviceCount: *mut u8) -> i32 {
        let result = calls::wire::nvmlDeviceGetCount(deviceCount);
        count(chosen(), result, deviceCount)
    }

    pub unsafe fn nvmlDeviceGetHandleByIndex_v2(index: u32, device: *mut u8) -> i32 {
        number(chosen(), index).map_or(INVALID, |index| {
            calls::wire::nvmlDeviceGetHandleByIndex_v2(index, device)
        })
    }

    pub unsafe fn nvmlDeviceGetHandleByIndex(index: u32, device: *mut u8) -> i32 {
        number(chosen(), index).map_or(INVALID, |index| {
            calls::wire::nvmlDeviceGetHandleByIndex(index, device)
        })
    }

    pub unsafe fn nvmlDeviceGetIndex(device: u64, index: *mut u8) -> i32 {
        let result = calls::wire::nvmlDeviceGetIndex(device, index);
        if result == 0 {
            let to = index.cast::<u32>();
            let host = to.read_unaligned();
            if let Some(here) = chosen().iter().position(|&one| one == host) {
                to.write_unaligned(here as u32);
            }
        }
        result
    }

    pub unsafe fn nvmlErrorString(result: i32) -> *const u8 {
        text_of(result).as_ptr().cast()
    }

    /// The name of a process of the guest, as its kernel has it.
    pub unsafe fn nvmlSystemGetProcessName(pid: u32, name: u64, length: u32) -> i32 {
        /// `NVML_ERROR_NOT_FOUND`.
        const NOT_FOUND: i32 = 6;
        if name == 0 || length == 0 {
            return INVALID;
        }
        let Ok(line) = std::fs::read(format!("/proc/{pid}/cmdline")) else {
            return NOT_FOUND;
        };
        let program = line.split(|&byte| byte == 0).next().unwrap_or(&[]);
        let len = program.len().min(length as usize - 1);
        std::ptr::copy_nonoverlapping(program.as_ptr(), name as *mut u8, len);
        (name as *mut u8).add(len).write(0);
        0
    }

    /// No processes, for every version of the lists, which begin alike.
    unsafe fn none(count: u64) -> i32 {
        if count == 0 {
            return INVALID;
        }
        (count as *mut u32).write_unaligned(0);
        0
    }

    macro_rules! lists {
        ($($name:ident)*) => {$(
            pub unsafe fn $name(_device: u64, infoCount: u64, _infos: u64) -> i32 {
                none(infoCount)
            }
        )*};
    }

    lists!(
        nvmlDeviceGetComputeRunningProcesses nvmlDeviceGetComputeRunningProcesses_v2
        nvmlDeviceGetComputeRunningProcesses_v3 nvmlDeviceGetGraphicsRunningProcesses
        nvmlDeviceGetGraphicsRunningProcesses_v2 nvmlDeviceGetGraphicsRunningProcesses_v3
        nvmlDeviceGetMPSComputeRunningProcesses nvmlDeviceGetMPSComputeRunningProcesses_v2
        nvmlDeviceGetMPSComputeRunningProcesses_v3
    );

    /// `nvmlProcessDetailList_t` has a version, a mode, and then how many there are.
    pub unsafe fn nvmlDeviceGetRunningProcessDetailList(_device: u64, plist: u64) -> i32 {
        if plist == 0 {
            return INVALID;
        }
        none(plist + 8)
    }

    pub unsafe fn nvmlDeviceGetAccountingPids(_device: u64, count: u64, _pids: u64) -> i32 {
        none(count)
    }

    pub unsafe fn nvmlDeviceGetAccountingStats(_device: u64, _pid: u32, _stats: u64) -> i32 {
        /// `NVML_ERROR_NOT_FOUND`: no such process.
        const NOT_FOUND: i32 = 6;
        NOT_FOUND
    }

    pub unsafe fn nvmlDeviceGetProcessUtilization(
        _device: u64,
        _utilization: u64,
        processSamplesCount: u64,
        _lastSeenTimeStamp: u64,
    ) -> i32 {
        none(processSamplesCount)
    }

    /// `nvmlProcessesUtilizationInfo_t` has a version, and then how many there are.
    pub unsafe fn nvmlDeviceGetProcessesUtilizationInfo(_device: u64, info: u64) -> i32 {
        if info == 0 {
            return INVALID;
        }
        none(info + 4)
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn lfr8_a_container_counts_the_gpus_it_was_given() {
            assert_eq!(number(&[], 4), Some(4));
            let given = [1, 3];
            let numbers = [0, 1, 2].map(|index| number(&given, index));
            assert_eq!(numbers, [Some(1), Some(3), None]);
            for (given, result, expected) in [(&given[..], 0, 2), (&given, 1, 7), (&[], 0, 7)] {
                let mut told = 7u32;
                // SAFETY: a number to write.
                let said = unsafe { count(given, result, (&raw mut told).cast()) };
                assert_eq!((said, told), (result, expected));
            }
        }
    }
}
