//! What a container finds as `nvidia-smi`.
//!
//! The one that NVIDIA has for Linux speaks only with NVIDIA's own library, and the host's is a program of
//! Windows, which a container cannot start. So this has the host start its own and writes what that says
//! (`host/cuda/src/manager.rs` says what a container may ask of it). Nothing of the answer is made here.
use std::process::ExitCode;

#[cfg(target_os = "linux")]
fn main() -> ExitCode {
    use std::io::{stderr, stdout, Write};
    use std::os::unix::ffi::OsStrExt;
    let arguments: Vec<_> = std::env::args_os().skip(1).collect();
    let arguments: Vec<&[u8]> = arguments.iter().map(|one| one.as_bytes()).collect();
    let ended = dsl_cuda_link::manager(&arguments, |errors, text| {
        if errors {
            stderr().write_all(text)
        } else {
            let mut output = stdout();
            output.write_all(text).and_then(|()| output.flush())
        }
    });
    match ended {
        Ok(code) => ExitCode::from(u8::try_from(code).unwrap_or(1)),
        // Whoever read it has enough.
        Err(why) if why.kind() == std::io::ErrorKind::BrokenPipe => ExitCode::FAILURE,
        Err(why) => {
            eprintln!("DSL: the host's nvidia-smi cannot be asked: {why}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(not(target_os = "linux"))]
fn main() -> ExitCode {
    eprintln!("this program is for a container of DSL's");
    ExitCode::FAILURE
}
