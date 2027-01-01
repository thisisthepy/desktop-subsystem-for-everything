//! A service of the system whose program came with NVIDIA's own runtime.
//!
//! Nothing told its loader to take this subsystem's, and it cannot be told any more once the runtime is
//! there. But that is the first time anyone can know it, so the distribution's systemd hears of it here and
//! has the service begin with this subsystem's from then on (`services/`). The runtime's question itself is
//! answered by the host's driver as ever.

/// Where systemd listens. A container does not have it.
#[cfg(target_os = "linux")]
const SOCKET: &str = "/run/dsl/cuda-service.sock";

const AGAIN: &str =
    "this service came with a CUDA runtime of its own, which does not work here. It is \
    started again now, and has the host's from then on";
const NEXT: &str =
    "this service came with a CUDA runtime of its own, which does not work here. Start it \
    again: it has the host's from its next start on";

/// Has the service that this process is of begin with the host's runtime, and gives what the person is
/// told. `None` when this process is of none.
pub fn heard() -> Option<&'static str> {
    #[cfg(target_os = "linux")]
    {
        use std::io::Read;
        let mut socket = std::os::unix::net::UnixStream::connect(SOCKET).ok()?;
        let mut answer = [0];
        // systemd starts who answers, and that ends the connection in any case.
        socket.read_exact(&mut answer).ok()?;
        said(answer[0])
    }
    #[cfg(not(target_os = "linux"))]
    None
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn said(answer: u8) -> Option<&'static str> {
    match answer {
        1 => Some(AGAIN),
        2 => Some(NEXT),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lfr8_a_service_with_a_runtime_of_its_own_says_what_becomes_of_it() {
        assert_eq!(said(0), None);
        assert!(said(1).unwrap().contains("started again now"));
        assert!(said(2).unwrap().contains("Start it again"));
        // As who answers has them.
        let answers = include_str!("../services/src/main.linux.rs");
        for line in ["NO_SERVICE: u8 = 0;", "AGAIN: u8 = 1;", "NEXT: u8 = 2;"] {
            assert!(answers.contains(line), "{line}");
        }
    }
}
