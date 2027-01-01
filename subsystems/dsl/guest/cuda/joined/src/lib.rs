//! How a library that stands on `libcuda.so.1` asks the host: through that one, which has the
//! program's lines (`src/joined.rs` there). A library has [`Lines`] of its own for the code that is
//! generated from the definition of its calls, and the few things that code needs beside.

use dsl_cuda_calls::wire::{Malformed, Reader, Writer};
use std::ffi::{c_char, CString};

extern "C" {
    fn dsl_cuda_call(
        number: u32,
        waits: bool,
        forget: u32,
        from: *const u8,
        len: usize,
        to: *mut *const u8,
        to_len: *mut usize,
    ) -> i32;
    fn dsl_cuda_open(which: u32) -> i32;
    fn dsl_cuda_version(which: u32, to: *mut [u32; 3]);
    fn dsl_cuda_whose(at: u64, there: *mut u64) -> u32;
    fn dsl_cuda_unsupported(name: *const c_char) -> i32;
    fn dsl_cuda_lend(address: u64, len: u64) -> i32;
    fn dsl_cuda_lend_file(address: u64, len: u64) -> bool;
}

/// Lends the host `len` bytes at `address`, whole pages, for it to read. The host copies them.
pub fn lend(address: u64, len: u64) -> Result<(), i32> {
    // SAFETY: numbers. The guest's kernel looks at the memory.
    match unsafe { dsl_cuda_lend(address, len) } {
        0 => Ok(()),
        error => Err(error),
    }
}

/// The first three numbers of the version of a package that this program came with.
pub fn version(package: u32) -> [u32; 3] {
    let mut version = [0; 3];
    // SAFETY: a place to write.
    unsafe { dsl_cuda_version(package, &mut version) };
    version
}

/// Whose memory an address is that may be anybody's.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Whose {
    Device,
    /// The program's alone.
    Program,
    /// The program's, and the host has it there.
    Lent(u64),
}

/// Whose `at` is. Null is nobody's, and as good as the device's.
pub fn whose(at: u64) -> Whose {
    if at == 0 {
        return Whose::Device;
    }
    let mut there = 0;
    // SAFETY: a number, and a place to write.
    match unsafe { dsl_cuda_whose(at, &mut there) } {
        0 => Whose::Device,
        1 => Whose::Program,
        _ => Whose::Lent(there),
    }
}

/// Lends the host the file this process has there, when all of it is the file's: whether it did.
pub fn lend_file(address: u64, len: u64) -> bool {
    // SAFETY: as above.
    unsafe { dsl_cuda_lend_file(address, len) }
}

/// The calls of one library, whose package of NVIDIA's the host has to have open for them.
pub struct Lines {
    package: u32,
    /// The library's own number for an error of the way there, which has the driver's.
    error: fn(i32) -> i32,
}

impl Lines {
    pub const fn new(package: u32, error: fn(i32) -> i32) -> Self {
        Self { package, error }
    }

    pub fn call(
        &self,
        number: u32,
        waits: bool,
        forget: u32,
        put: &mut dyn FnMut(&mut Writer),
        take: &mut dyn FnMut(&mut Reader<'_>) -> Result<(), Malformed>,
    ) -> i32 {
        /// The host is not this library's other half: `CUDA_ERROR_UNKNOWN`.
        const UNKNOWN: i32 = 999;
        // SAFETY: a number.
        let opened = unsafe { dsl_cuda_open(self.package) };
        if opened != 0 {
            return (self.error)(opened);
        }
        let mut to_host = Writer::default();
        put(&mut to_host);
        let (mut at, mut len) = (std::ptr::null(), 0);
        // SAFETY: the bytes, and two places to write.
        let result = unsafe {
            let bytes = &to_host.bytes;
            dsl_cuda_call(
                number,
                waits,
                forget,
                bytes.as_ptr(),
                bytes.len(),
                &mut at,
                &mut len,
            )
        };
        if len == 0 {
            // A call that did not come through, or gives nothing back.
            return (self.error)(result);
        }
        // SAFETY: what the call gave back stays until this thread's next one.
        let answer = unsafe { std::slice::from_raw_parts(at, len) };
        match take(&mut Reader::new(answer)) {
            Ok(()) => (self.error)(result),
            Err(Malformed) => (self.error)(UNKNOWN),
        }
    }

    /// Says once that this subsystem has no `name`, and gives the error for it.
    pub fn unsupported(&self, name: &str) -> i32 {
        let name = CString::new(name).unwrap_or_default();
        // SAFETY: a text.
        (self.error)(unsafe { dsl_cuda_unsupported(name.as_ptr()) })
    }
}

/// An exported function by its name, for who looks for one.
#[derive(Clone, Copy)]
pub struct Export(pub *const ());

// SAFETY: the address of a function.
unsafe impl Send for Export {}
// SAFETY: as above.
unsafe impl Sync for Export {}

/// An argument of some bytes that goes by value.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct Bytes<const N: usize>(pub [u8; N]);

/// The number at `at`, and 0 for null.
///
/// # Safety
///
/// `at` is null or can be read.
pub unsafe fn told<T: Copy + Default>(at: *const T) -> T {
    if at.is_null() {
        T::default()
    } else {
        // SAFETY: the caller's contract.
        unsafe { at.read_unaligned() }
    }
}

/// Gives `value` back through a pointer that may be null.
///
/// # Safety
///
/// `to` is null or can be written.
pub unsafe fn give<T>(to: u64, value: T) {
    if to != 0 {
        // SAFETY: the caller's contract.
        unsafe { (to as *mut T).write_unaligned(value) };
    }
}
