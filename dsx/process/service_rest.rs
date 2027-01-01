//! What the service that started a guest's kernel gives back of its own once the guest rests.
//!
//! It is there for as long as the user is signed in and does next to nothing while the guest rests, yet
//! what it needed as the guest started stays in the computer's memory. The kernel's process does the same
//! for itself ([`crate::guests::Guests::rest`]).

use dsx_memory::peer::put_own_away;
use std::io::ErrorKind;

/// Gives the host back what this process's heap keeps and has no block in, and has it put away what else
/// this process alone has, until it is touched again. It takes some milliseconds.
///
/// For a guest that says when it is done with what it did. One that only says that nobody looks at it any
/// more is often wanted again at once, as by a script's next command.
///
/// Returns how many bytes were put away: none on a host that has no such call.
pub fn rest() -> std::io::Result<u64> {
    dsx_base::heap::give_back();
    match put_own_away(&|| true) {
        Ok((bytes, _)) => Ok(bytes),
        Err(why) if why.kind() == ErrorKind::Unsupported => Ok(0),
        Err(why) => Err(why),
    }
}
