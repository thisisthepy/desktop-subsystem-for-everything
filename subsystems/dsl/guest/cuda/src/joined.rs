//! What DSL's other CUDA libraries ask of this one, which has the program's lines to the host.
//!
//! Each of them is a file of its own, as a program loads it by its name, and knows this one only by
//! these functions. The calls of all of them go through the same rings, in the order the program
//! made them.

use crate::memory::{whose, Whose};
use crate::LINES;
use std::cell::RefCell;
use std::ffi::CStr;

thread_local! {
    /// What the last call of this thread gave back, until its next one.
    static ANSWER: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
}

/// Call `number` of the host's side, with `len` bytes at `from` that a `Writer` wrote. What it gives
/// back is at `*to`, `*to_len` bytes, until this thread's next call.
///
/// # Safety
///
/// The bytes are there, and the two places can be written.
#[no_mangle]
pub unsafe extern "C" fn dsl_cuda_call(
    number: u32,
    waits: bool,
    forget: u32,
    from: *const u8,
    len: usize,
    to: *mut *const u8,
    to_len: *mut usize,
) -> i32 {
    // SAFETY: the caller's contract.
    let arguments = unsafe { crate::list::<u8>(from, len) };
    let mut answer = Vec::new();
    let result = LINES.call(
        number,
        waits,
        forget,
        &mut |to_host| to_host.put(arguments),
        &mut |from_host| {
            answer.extend_from_slice(from_host.rest());
            Ok(())
        },
    );
    // A thread that is ending has no place to keep it, and nobody who would look at it.
    let (at, size) = ANSWER
        .try_with(|kept| {
            let mut kept = kept.borrow_mut();
            *kept = answer;
            (kept.as_ptr(), kept.len())
        })
        .unwrap_or((std::ptr::null(), 0));
    // SAFETY: the caller's places.
    unsafe {
        to.write(at);
        to_len.write(size);
    }
    result
}

/// Lends the host `len` bytes at `address`, whole pages, for it to read: 0, or an error.
#[no_mangle]
pub extern "C" fn dsl_cuda_lend(address: u64, len: u64) -> i32 {
    match LINES.lend(address, len, true) {
        Ok(()) => 0,
        Err(error) => error,
    }
}

/// Lends the host the file that this process has at `address`, when all of the `len` bytes there are
/// the file's: whether it did.
#[no_mangle]
pub extern "C" fn dsl_cuda_lend_file(address: u64, len: u64) -> bool {
    matches!(LINES.lend_file(address, len, len), Some((alike, true)) if alike == len)
}

/// The first three numbers of the version of library `which` that this program came with.
///
/// # Safety
///
/// `to` can be written.
#[no_mangle]
pub unsafe extern "C" fn dsl_cuda_version(which: u32, to: *mut [u32; 3]) {
    let version = crate::packages::version_of(which);
    // SAFETY: the caller's place.
    unsafe { to.write(version) };
}

/// Whose memory `at` is: 0 for the device's, 1 for the program's alone, and 2 for the program's that
/// the host has at `*there`.
///
/// # Safety
///
/// `there` can be written.
#[no_mangle]
pub unsafe extern "C" fn dsl_cuda_whose(at: u64, there: *mut u64) -> u32 {
    match whose(at, 1) {
        Whose::Device => 0,
        Whose::Program => 1,
        Whose::Lent(at) => {
            // SAFETY: the caller's place.
            unsafe { there.write(at) };
            2
        }
    }
}

/// Says that this subsystem has no `name`, once, and gives the error for it.
///
/// # Safety
///
/// `name` is a text.
#[no_mangle]
pub unsafe extern "C" fn dsl_cuda_unsupported(name: *const std::ffi::c_char) -> i32 {
    // SAFETY: the caller's contract.
    LINES.unsupported(&unsafe { CStr::from_ptr(name) }.to_string_lossy())
}
