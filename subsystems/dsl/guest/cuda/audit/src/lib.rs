//! `dsl-audit.so`: a program's loader asks it where a library is (`LD_AUDIT`, rtld-audit(7)).
//!
//! PyTorch and others come with NVIDIA's CUDA runtime for Linux beside them, and say in their own
//! libraries that it is there, which no list of the system's comes before. NVIDIA's runtime only
//! works with NVIDIA's own driver library. So those names, and no others, lead to this subsystem's
//! libraries, whoever asks and by whatever path.
//!
//! Every program of a shell opens this file, so it is as small as it can be: one function that
//! compares a name, no C library, which the loader would have to open a second time for it, and
//! nothing for the loader to put right in it.
#![cfg_attr(not(test), no_std)]

/// Where the libraries are (`additions.rs`).
macro_rules! places {
    ($($name:literal),* $(,)?) => {
        /// Where the library of the name at `last` is instead, if it is one of ours.
        ///
        /// # Safety
        ///
        /// `last` is a text that ends with a zero.
        unsafe fn place(last: *const u8) -> Option<&'static [u8]> {
            $(
                // SAFETY: the caller's contract.
                if unsafe { is(last, concat!($name, "\0").as_bytes()) } {
                    return Some(concat!("/run/dsl/cuda/", $name, "\0").as_bytes());
                }
            )*
            None
        }
    };
}

places![
    "libcuda.so.1",
    "libcudart.so.12",
    "libcudart.so.13",
    "libcublas.so.12",
    "libcublas.so.13",
    "libcublasLt.so.12",
    "libcublasLt.so.13",
    "libcudnn.so.9",
    "libcufft.so.11",
    "libcufft.so.12",
    "libcusparse.so.12",
    "libcusolver.so.11",
    "libcusolver.so.12",
    "libnvidia-ml.so.1",
];

/// Whether the text at `at` is `name`, both with their zeros.
///
/// # Safety
///
/// `at` is a text that ends with a zero.
unsafe fn is(at: *const u8, name: &[u8]) -> bool {
    let mut place = 0;
    while place < name.len() {
        // SAFETY: up to the zero, which ends both or is the first difference. Read as it is, or the
        // compiler would call a function of a C library.
        let same = unsafe { at.add(place).read_volatile() } == name[place];
        if !same {
            return false;
        }
        place += 1;
    }
    true
}

/// The version of the interface, which is the loader's own: what is used here is in every one.
#[cfg_attr(not(test), no_mangle)]
pub extern "C" fn la_version(version: u32) -> u32 {
    version
}

/// # Safety
///
/// `name` is a text that ends with a zero, as the loader has it.
#[cfg_attr(not(test), no_mangle)]
pub unsafe extern "C" fn la_objsearch(
    name: *const u8,
    _cookie: *mut usize,
    flag: u32,
) -> *const u8 {
    /// `LA_SER_ORIG`: as it was asked for, before anything was looked for.
    const ORIGINAL: u32 = 1;
    if flag != ORIGINAL {
        return name;
    }
    let (mut last, mut at) = (name, name);
    // SAFETY: up to the zero.
    unsafe {
        loop {
            match at.read_volatile() {
                0 => break,
                b'/' => last = at.add(1),
                _ => {}
            }
            at = at.add(1);
        }
        match place(last) {
            Some(place) => place.as_ptr(),
            None => name,
        }
    }
}

#[cfg(not(test))]
#[panic_handler]
fn panic(_: &core::panic::PanicInfo<'_>) -> ! {
    loop {}
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::CStr;

    fn asked(name: &CStr, flag: u32) -> &CStr {
        // SAFETY: texts that end.
        unsafe {
            CStr::from_ptr(la_objsearch(name.as_ptr().cast(), std::ptr::null_mut(), flag).cast())
        }
    }

    #[test]
    fn lfr8_a_wheels_own_runtime_is_the_guests_and_every_other_library_is_as_it_was() {
        let ours = c"/run/dsl/cuda/libcudart.so.12";
        assert_eq!(asked(c"libcudart.so.12", 1), ours);
        assert_eq!(asked(c"libcudnn.so.9", 1), c"/run/dsl/cuda/libcudnn.so.9");
        // Programs made with CUDA 13 look for others.
        assert_eq!(
            asked(c"libcudart.so.13", 1),
            c"/run/dsl/cuda/libcudart.so.13"
        );
        // One name is the beginning of the other.
        for name in [c"libcublas.so.12", c"libcublasLt.so.12"] {
            let ours = asked(name, 1).to_str().unwrap();
            assert_eq!(ours.strip_prefix("/run/dsl/cuda/"), name.to_str().ok());
        }
        assert_eq!(
            asked(
                c"/v/site-packages/nvidia/cuda_runtime/lib/libcudart.so.12",
                1
            ),
            ours
        );
        for other in [
            c"libcudart.so.1",
            c"libcublas.so.1",
            c"libcublasLt.so",
            c"libcudnn.so",
            c"libcudnn_graph.so.9",
            c"libcudart.so.14",
            c"libcufft.so.10",
            c"libcudart.so.12.6.77",
            c"xlibcudart.so.12",
            c"libcudart.so.12/x.so",
            c"libc.so.6",
            c"",
        ] {
            assert_eq!(asked(other, 1).as_ptr(), other.as_ptr());
        }
        // A place the loader looks at itself is not asked about again.
        assert_eq!(
            asked(c"/usr/lib/libcudart.so.12", 8),
            c"/usr/lib/libcudart.so.12"
        );
    }
}
