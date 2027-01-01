//! The way to a destination, for a program of the guest process that speaks to a proxy.
//!
//! The host's settings say for each destination whether a connection goes through a proxy, and
//! they are asked and the connection is made in another run of the process's program
//! ([`crate::answers`]), because the host knows a connection by
//! the program that makes it: what filters or routes by the program sees the guest's program.
//! The kernel's process takes the socket over then ([`dsx_kernel::links::Links::through`]) and
//! carries what goes over it, so nothing waits here once the way is found.

#[cfg_attr(windows, path = "proxy.mingw.rs")]
#[cfg_attr(target_os = "linux", path = "proxy.linux.rs")]
#[cfg_attr(target_os = "macos", path = "proxy.macos.rs")]
mod host;

pub(crate) use host::Hand;

use std::io::{Read, Result, Write};

/// Finds the way for the request that comes over `pipe`, tells it there, and has the socket go to the
/// kernel's process by `hand`.
pub(crate) fn find(pipe: &mut (impl Read + Write), hand: Hand) -> Result<()> {
    let mut length = [0; 4];
    pipe.read_exact(&mut length)?;
    let length = u32::from_le_bytes(length) as usize;
    if length > dsx_proxy::LONGEST {
        return Err(std::io::ErrorKind::InvalidData.into());
    }
    let mut head = vec![0; length];
    pipe.read_exact(&mut head)?;
    let reached = dsx_proxy::reach_guarded(
        &head,
        dsx_proxy::host::ways,
        &*host::signer(),
        &host::refuses,
    );
    let socket = match &reached.stream {
        Some(stream) => hand.over(stream)?,
        None => 0,
    };
    let told = u32::try_from(reached.told.len()).map_err(std::io::Error::other)?;
    let said = pipe.write_all(
        &[
            &socket.to_le_bytes()[..],
            &told.to_le_bytes(),
            &reached.told,
        ]
        .concat(),
    );
    // The kernel's process has a socket of its own once it lets go of the pipe, or wants this one
    // to be its alone and says a byte. This one's is let go of then, and the pipe after it.
    let heard = said.and_then(|()| pipe.read(&mut [0]));
    if let (Some(stream), Ok(0) | Err(_)) = (&reached.stream, heard) {
        host::let_go_unasked(stream);
    }
    Ok(())
}
