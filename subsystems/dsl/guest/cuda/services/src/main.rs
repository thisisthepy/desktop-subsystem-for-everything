//! Which services of a distribution bring a CUDA runtime of their own, and take the host's instead.
//!
//! Ollama and others are services of the system that come with NVIDIA's runtime, which only works with
//! NVIDIA's own driver library. A program's loader has to be told to take this subsystem's before it begins,
//! and a service has no shell that would tell it. Telling all of them would have each load one more library, so
//! only those are told that need it. This program finds them, and runs only then:
//!
//! - as a generator of systemd's, `dsl-cuda-services <folder> <folder> <folder>`, which systemd runs as
//!   it starts and whenever it reads its units anew, as it does after one was installed. It looks at the
//!   services that the user has, and writes the variable for those whose program comes with a runtime
//!   ([`look`]) and for those that were heard of;
//! - as `dsl-cuda-services heard`, when a program asks for the proof that only NVIDIA's runtime wants
//!   (`src/service.rs` of the driver's library), on a connection to a socket of systemd's. If it is of
//!   a service, that is written down, and systemd starts the service again if its author allows for that.
//!
//! Who calls is what the kernel says of the connection, and never what the caller says.

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
mod look;

#[cfg(target_os = "linux")]
#[path = "main.linux.rs"]
mod system;

fn main() -> std::process::ExitCode {
    #[cfg(target_os = "linux")]
    {
        system::main()
    }
    #[cfg(not(target_os = "linux"))]
    {
        std::process::ExitCode::FAILURE
    }
}
