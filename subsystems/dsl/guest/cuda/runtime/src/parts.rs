//! A program's kernels and variables, which the compiler has it register as it is loaded.
//!
//! PyTorch registers more than twenty thousand, in hundreds of parts with hundreds of megabytes of
//! code, before it is asked for anything. They are written down here, and the host hears of all of
//! them at once with the program's first call that works on a device. The code itself is not sent:
//! the host maps the file it is in.

use crate::{error, wire, WAITING};
use dsl_cuda_joined::lend_file;
use std::collections::BTreeMap;
use std::ffi::{c_char, CStr};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard, RwLock};

/// A kernel, by the address the program knows it by.
struct Kernel {
    key: u64,
    /// The compiler's, which stays as long as the program has the part.
    name: *const c_char,
    limit: i32,
}

struct Variable {
    key: u64,
    name: *const c_char,
    size: u64,
    external: bool,
    constant: bool,
    global: bool,
}

#[derive(Default)]
struct Part {
    /// Where its code is, and how long.
    code: (u64, u64),
    kernels: Vec<Kernel>,
    variables: Vec<Variable>,
    /// The program has written all of it down.
    whole: bool,
    told: bool,
}

// SAFETY: the names are the program's own constants.
unsafe impl Send for Part {}

/// By a number, which is also what the program has for a handle.
static PARTS: Mutex<BTreeMap<u64, Part>> = Mutex::new(BTreeMap::new());

fn parts() -> MutexGuard<'static, BTreeMap<u64, Part>> {
    PARTS.lock().unwrap_or_else(|held| held.into_inner())
}

/// The host's kernels by device and address, once they were asked for.
static KNOWN: RwLock<BTreeMap<(i32, u64), u64>> = RwLock::new(BTreeMap::new());

/// What the compiler puts around the code: this, a version, the code, and more of it in version 2.
const WRAPPER: u32 = 0x4662_43b1;
const FAT: u32 = 0xba55_ed50;

/// Writes down the code at `wrapper`.
///
/// # Safety
///
/// `wrapper` is null or what the compiler made.
pub unsafe fn add(wrapper: *const u8) -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    let mut part = Part::default();
    // SAFETY: the caller's contract. The code begins with its own size.
    unsafe {
        if !wrapper.is_null() && wrapper.cast::<u32>().read_unaligned() == WRAPPER {
            let code = wrapper.add(8).cast::<*const u8>().read_unaligned();
            if !code.is_null() && code.cast::<u32>().read_unaligned() == FAT {
                let head = u64::from(code.add(6).cast::<u16>().read_unaligned());
                let rest = code.add(8).cast::<u64>().read_unaligned();
                part.code = (code as u64, head.saturating_add(rest));
            }
        }
    }
    // As an address, which a program may look at: never null, and aligned.
    let id = NEXT.fetch_add(1, Ordering::Relaxed) * 16;
    parts().insert(id, part);
    id
}

pub fn finish(part: u64) {
    if let Some(part) = parts().get_mut(&part) {
        part.whole = true;
        WAITING.store(true, Ordering::Release);
    }
}

pub fn add_kernel(part: u64, key: u64, name: *const c_char, limit: i32) {
    if let Some(part) = parts().get_mut(&part) {
        part.kernels.push(Kernel { key, name, limit });
    }
}

pub fn add_variable(
    part: u64,
    key: u64,
    name: *const c_char,
    size: u64,
    [external, constant, global]: [bool; 3],
) {
    if let Some(part) = parts().get_mut(&part) {
        part.variables.push(Variable {
            key,
            name,
            size,
            external,
            constant,
            global,
        });
    }
}

/// The library with the part is unloaded, or the program ends.
pub fn remove(part: u64) {
    let had = parts().remove(&part);
    if had.is_some_and(|part| part.told) {
        KNOWN
            .write()
            .unwrap_or_else(|held| held.into_inner())
            .clear();
        // SAFETY: a number.
        unsafe { wire::unregister(part) };
    }
}

/// What the parts' code is in: ranges of whole pages, each with whether the host has it as a file.
fn lend(codes: &[(u64, u64)]) -> Result<Vec<[u64; 3]>, i32> {
    const PAGE: u64 = 4096;
    /// Parts of one library lie side by side.
    const NEAR: u64 = 1 << 20;
    let mut codes: Vec<_> = codes.iter().filter(|code| code.1 > 0).collect();
    codes.sort_unstable();
    let mut ranges: Vec<(u64, u64)> = Vec::new();
    for &&(at, len) in &codes {
        let (from, end) = (at / PAGE * PAGE, at + len);
        match ranges.last_mut() {
            Some(last) if from <= last.1 + NEAR => last.1 = last.1.max(end),
            _ => ranges.push((from, end)),
        }
    }
    let lend = |(from, end): (u64, u64)| {
        if lend_file(from, end - from) {
            return Ok([from, end - from, 1]);
        }
        // Of no file, or of one the host cannot open: it copies the code once.
        let whole = end.next_multiple_of(PAGE) - from;
        dsl_cuda_joined::lend(from, whole).map(|()| [from, whole, 0])
    };
    ranges.into_iter().map(lend).collect()
}

/// Tells the host of every part it does not know yet.
pub fn tell() -> Result<(), i32> {
    if !WAITING.load(Ordering::Acquire) {
        return Ok(());
    }
    let mut parts = parts();
    if !WAITING.swap(false, Ordering::AcqRel) {
        return Ok(());
    }
    let result = send(&mut parts);
    if result.is_err() {
        // The next call tries again, and says the same if it is no better.
        WAITING.store(true, Ordering::Release);
    }
    result
}

fn send(parts: &mut BTreeMap<u64, Part>) -> Result<(), i32> {
    let waiting = || (parts.iter()).filter(|(_, part)| part.whole && !part.told);
    if waiting().any(|(_, part)| part.code.1 == 0) {
        return Err(error::INVALID_IMAGE);
    }
    let ranges = lend(&waiting().map(|(_, part)| part.code).collect::<Vec<_>>())?;
    let mut words = vec![ranges.len() as u64];
    words.extend(ranges.iter().flatten());
    let mut names = Vec::new();
    let mut name = |at: *const c_char| {
        let place = names.len() as u64;
        // SAFETY: the compiler's name of a kernel or a variable.
        names.extend_from_slice(unsafe { CStr::from_ptr(at) }.to_bytes_with_nul());
        place
    };
    words.push(waiting().count() as u64);
    for (&id, part) in waiting() {
        words.extend([id, part.code.0, part.code.1]);
        words.extend([part.kernels.len() as u64, part.variables.len() as u64]);
        for kernel in &part.kernels {
            words.extend([kernel.key, name(kernel.name), kernel.limit as u32 as u64]);
        }
        for variable in &part.variables {
            let flags = u64::from(variable.external)
                | u64::from(variable.constant) << 1
                | u64::from(variable.global) << 2;
            words.extend([variable.key, name(variable.name), variable.size, flags]);
        }
    }
    let mut all: Vec<u8> = words.iter().flat_map(|word| word.to_le_bytes()).collect();
    all.extend_from_slice(&names);
    // SAFETY: the bytes.
    match unsafe { wire::register(all.as_ptr(), all.len()) } {
        0 => {}
        error => return Err(error),
    }
    for part in parts.values_mut() {
        if part.whole && !part.told {
            // The host has it now.
            (part.kernels, part.variables) = (Vec::new(), Vec::new());
            part.told = true;
        }
    }
    Ok(())
}

/// The driver's handle of the kernel the program knows by `key`, on this thread's device.
pub fn kernel(key: u64) -> Result<u64, i32> {
    crate::begin()?;
    let place = (crate::device()?, key);
    let known = KNOWN.read().unwrap_or_else(|held| held.into_inner());
    if let Some(&function) = known.get(&place) {
        return Ok(function);
    }
    drop(known);
    let mut function = 0u64;
    // SAFETY: a word to write.
    match unsafe { wire::function((&raw mut function).cast(), key) } {
        0 => {}
        error => return Err(error),
    }
    let mut known = KNOWN.write().unwrap_or_else(|held| held.into_inner());
    known.insert(place, function);
    Ok(function)
}

/// The kernel itself that the program knows by `key`, which is the same on every device.
pub fn whole_kernel(key: u64) -> Result<u64, i32> {
    crate::begin()?;
    let mut kernel = 0u64;
    // SAFETY: a word to write.
    match unsafe { wire::kernel_of((&raw mut kernel).cast(), key) } {
        0 => Ok(kernel),
        error => Err(error),
    }
}

/// Forgets which kernels are where: a device was begun anew.
pub fn forget() {
    let mut known = KNOWN.write().unwrap_or_else(|held| held.into_inner());
    known.clear();
}

/// What the compiler has a program call as it is loaded.
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]
mod compiler {
    use super::*;

    #[no_mangle]
    pub unsafe extern "C" fn __cudaRegisterFatBinary(wrapper: *const u8) -> u64 {
        // SAFETY: the compiler's own call.
        unsafe { add(wrapper) }
    }

    #[no_mangle]
    pub extern "C" fn __cudaRegisterFatBinaryEnd(part: u64) {
        finish(part);
    }

    #[no_mangle]
    pub extern "C" fn __cudaUnregisterFatBinary(part: u64) {
        remove(part);
    }

    /// Whether the program's code is ready, which it is when it is asked for.
    #[no_mangle]
    pub extern "C" fn __cudaInitModule(_part: u64) -> c_char {
        1
    }

    #[no_mangle]
    pub extern "C" fn __cudaRegisterFunction(
        part: u64,
        key: u64,
        _device_function: u64,
        name: *const c_char,
        limit: i32,
        _thread: u64,
        _block: u64,
        _block_size: u64,
        _grid_size: u64,
        _words: u64,
    ) {
        add_kernel(part, key, name, limit);
    }

    #[no_mangle]
    pub extern "C" fn __cudaRegisterVar(
        part: u64,
        key: u64,
        _device_address: u64,
        name: *const c_char,
        external: i32,
        size: usize,
        constant: i32,
        global: i32,
    ) {
        let flags = [external, constant, global].map(|flag| flag != 0);
        add_variable(part, key, name, size as u64, flags);
    }
}
