//! The sockets that a guest process and who answers for it make for the kernel's process on macOS.
//!
//! The program is `main` itself and not a test of the usual kind: who answers for a guest process is
//! this very program, started with an argument.

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
mod shared_sockets;

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
fn main() {
    shared_sockets::main();
}

#[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
fn main() {}
