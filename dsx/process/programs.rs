//! The two programs a subsystem ships to run its guest: the kernel's process and the host
//! process of each guest process. Each subsystem names them as its own, so its programs carry
//! its name and its version information, and each of its binaries is a `fn main` that calls
//! [`kernel`] or [`guest`].
//!
//! The program of a guest process is linked as `link_guest_program.rs` says: a subsystem's
//! build script includes that file (`include!`) and calls it with its binary's name.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

/// What a subsystem calls its kernel's program and the program of a guest process.
pub struct Kernel<'a> {
    /// The kernel's program, as its usage line and the devices' handshakes name it.
    pub name: &'a str,
    /// Its version, which the devices' handshakes give.
    pub version: &'a str,
    /// The file name of the program of a guest process, without the host's suffix for
    /// programs: the one beside the kernel's program, which the kernel starts when no
    /// `--guest-program` names another.
    pub guest_program: &'a str,
}

impl Kernel<'_> {
    /// The program of a guest process beside the kernel's program `own`.
    pub fn guest_program(&self, own: &Path) -> PathBuf {
        own.with_file_name(format!(
            "{}{}",
            self.guest_program,
            std::env::consts::EXE_SUFFIX
        ))
    }
}

/// The kernel's process, as `program` names it. It ends the process, with all of the code that
/// the host keeps.
pub fn kernel(program: &Kernel<'_>) -> ! {
    kernel_with(program, "")
}

/// [`kernel`], which adds `test_words` to the kernel's command line when it was made to be tested
/// (the feature `settle-dump`), and to no other: what has the guest say how far its start is.
pub fn kernel_with(program: &Kernel<'_>, test_words: &str) -> ! {
    run(program, std::env::args_os().skip(1).collect(), test_words)
}

/// [`kernel`] with `arguments` in the place of those the program was started with: for a subsystem whose
/// kernel a user starts by hand, with what is installed beside its program.
pub fn kernel_given(program: &Kernel<'_>, arguments: Vec<OsString>) -> ! {
    run(program, arguments, "")
}

fn run(program: &Kernel<'_>, arguments: Vec<OsString>, test_words: &str) -> ! {
    #[cfg(any(
        all(windows, any(target_arch = "x86_64", target_arch = "aarch64")),
        all(
            target_os = "linux",
            any(target_arch = "x86_64", target_arch = "aarch64")
        ),
        all(target_os = "macos", target_arch = "aarch64")
    ))]
    crate::ended::end(crate::kernel_main::run(program, arguments, test_words));
    #[cfg(not(any(
        all(windows, any(target_arch = "x86_64", target_arch = "aarch64")),
        all(
            target_os = "linux",
            any(target_arch = "x86_64", target_arch = "aarch64")
        ),
        all(target_os = "macos", target_arch = "aarch64")
    )))]
    {
        let _ = (program, arguments, test_words);
        eprintln!("this host has no compartments to run a guest's processes in yet");
        std::process::exit(crate::exit_code::NOT_RUN.into())
    }
}

/// What the program of a guest process says beside its `fn main`, once: its heap is the one whose blocks
/// are overwritten as they are let go of ([`dsx_base::wiped_heap`]). Without it no process of that
/// program is ever the next child's ([`crate::ahead::Mode::TakenOver`]).
#[cfg(not(all(windows, feature = "settle-dump")))]
#[macro_export]
macro_rules! guest_heap {
    () => {
        #[cfg(windows)]
        #[global_allocator]
        static HEAP: $crate::programs::Wipes = $crate::programs::Wipes;
    };
}

/// In a kernel made to be tested every program that has this package has that heap already, with the
/// notes of who holds it (`heap_sites.mingw.rs`).
#[cfg(all(windows, feature = "settle-dump"))]
#[macro_export]
macro_rules! guest_heap {
    () => {};
}

pub use dsx_base::wiped_heap::Wipes;

/// The program that a host starts before a guest process is ended, where a host has such a thing: Windows.
/// It ends once the guest process has. It has no console and no window, as Windows has whoever waits for the
/// end wait for those too. Its file is where only administrators write.
pub fn notice() {
    #[cfg(all(windows, any(target_arch = "x86_64", target_arch = "aarch64")))]
    crate::told_ends::notice();
}

/// The host process of one guest process: the status it ends with.
///
/// On Linux the program is built static and position-independent, as it moves itself where the
/// guest's kernel sets aside the host's pages of the process:
/// `cargo rustc --bin <its name> -- -C target-feature=+crt-static`.
pub fn guest() -> i32 {
    #[cfg(any(
        all(windows, any(target_arch = "x86_64", target_arch = "aarch64")),
        all(
            target_os = "linux",
            any(target_arch = "x86_64", target_arch = "aarch64")
        ),
        all(target_os = "macos", target_arch = "aarch64")
    ))]
    {
        // A test build has one heap below for this program and the kernel's, which keeps the host's.
        #[cfg(windows)]
        dsx_base::heap::without_containers();
        // Not `std::io::stdin`: it keeps 8 KiB for as long as the process runs, and all that ever
        // comes is one line.
        let input = crate::input::standard();
        crate::ended::now(crate::guest::main(std::io::BufReader::with_capacity(
            512, &*input,
        )))
    }
    #[cfg(not(any(
        all(windows, any(target_arch = "x86_64", target_arch = "aarch64")),
        all(
            target_os = "linux",
            any(target_arch = "x86_64", target_arch = "aarch64")
        ),
        all(target_os = "macos", target_arch = "aarch64")
    )))]
    {
        eprintln!("this host runs a guest process without a host process of its own");
        1
    }
}

#[cfg(any(
    all(windows, any(target_arch = "x86_64", target_arch = "aarch64")),
    all(
        target_os = "linux",
        any(target_arch = "x86_64", target_arch = "aarch64")
    ),
    all(target_os = "macos", target_arch = "aarch64")
))]
pub use crate::kernel_main::{usage, Command};
