//! The names that the programs of a guest process ask for, answered by another run of that process's
//! program ([`crate::answers`]).
//!
//! The host's resolver is asked there and not in the kernel's process, because the host knows a
//! question by the program that asks it: what filters or routes names by the program sees the
//! guest's program. The host and the guest each keep what they were told for as long as it
//! holds, so nothing is kept here.
//!
//! A question is a stream of bytes from the kernel's process and back ([`pair`]). A DNS message
//! goes over it as it does over TCP, behind its length in two bytes.

#[cfg_attr(windows, path = "names.mingw.rs")]
#[cfg_attr(target_os = "linux", path = "names.linux.rs")]
#[cfg_attr(target_os = "macos", path = "names.macos.rs")]
mod host;

#[cfg(windows)]
pub(crate) use host::open;
pub(crate) use host::pair;
#[cfg(windows)]
pub(crate) use host::value;
#[cfg(target_os = "macos")]
pub(crate) use host::{one_way, Ends};

use dsx_names::{response_of, HostResolver};
use host::Resolver;
use std::io::{Read, Result, Write};

/// What stands for a datagram that is not answered, as a server leaves one: an answer of no
/// length. A pipe that ends without it says that who was to answer is gone.
const NO_ANSWER: [u8; 2] = [0; 2];

/// Answers what comes over `pipe` until the kernel's side is done with it.
pub(crate) fn serve(pipe: &mut (impl Read + Write), datagrams: bool) {
    // It ends with the pipe, which the kernel's side closes.
    while answer_one(pipe, datagrams).is_ok() {}
}

fn answer_one(pipe: &mut (impl Read + Write), datagrams: bool) -> Result<()> {
    let mut length = [0; 2];
    pipe.read_exact(&mut length)?;
    // The program asks no more, and no length is no question.
    let mut query = vec![0; u16::from_be_bytes(length).into()];
    pipe.read_exact(&mut query)?;
    let answer = dsx_names::answer(&query, !datagrams, |question| {
        response_of(question, Resolver.resolve(question, &query))
    });
    // What is no question has no answer.
    let Some(answer) = answer else {
        if datagrams {
            pipe.write_all(&NO_ANSWER)?;
        }
        return Err(std::io::ErrorKind::InvalidData.into());
    };
    let length = u16::try_from(answer.len()).map_err(std::io::Error::other)?;
    pipe.write_all(&[&length.to_be_bytes(), &answer[..]].concat())
}
