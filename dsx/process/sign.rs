//! The user's sign-in for a proxy that asks for it, for the guest's programs.
//!
//! A proxy may ask who the user is by the user's own sign-in (Negotiate or NTLM), which the
//! host's programs give it without asking the user. The program that makes the connection
//! for a guest process ([`crate::answers`]) runs in a container, which the host does not let near the
//! user's sign-in. So a process with the user's rights ([`Signing`], started beside the container)
//! makes the tokens, and that program asks it for them over a pipe that only it and the programs of that one container may
//! open ([`signer`]). Nothing else crosses: the token for one connection to one proxy, which says
//! nothing that the proxy may not hear.

use crate::beside::{self, Beside, Whose};
use crate::contain::Container;
use std::io::Result;
use std::sync::Arc;

/// What the pipe is called.
const SERVICE: &str = "sign";

/// What the host's calls for a token need, with what they load the first time.
const STACK: usize = 256 << 10;

/// Makes the user's tokens for the programs of a container, for as long as it is kept.
pub struct Signing {
    _beside: Beside,
}

impl Signing {
    /// Begins for the programs of `container`, as whom they run as.
    pub fn start(container: &Container) -> Result<Self> {
        let serve: beside::Serve = Arc::new(|pipe| {
            let _ = dsx_proxy::sign::serve(pipe, &dsx_proxy::sign::User);
        });
        Ok(Self {
            _beside: Beside::start(container, SERVICE, Whose::Guests, STACK, serve)?,
        })
    }
}

/// The signer for this process's programs: the user's own when this process has the user's
/// rights, and the one beside its container otherwise.
pub fn signer() -> Box<dyn dsx_proxy::sign::Signer> {
    match beside::container() {
        Some(container) => Box::new(dsx_proxy::sign::Remote(move || {
            beside::open(SERVICE, &container)
        })),
        None => Box::new(dsx_proxy::sign::User),
    }
}
