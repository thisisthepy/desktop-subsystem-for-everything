//! What the guest's first program and DSL's service on the host tell each other: the generated
//! messages of `base.proto` and the frame codec.
//!
//! `dsl-init` opens the connection and says [`types::Hello`] first. Both come from one release and
//! start together, so a peer built from another definition is a broken installation: the service
//! says so ([`check`]) and does not go on.

pub mod settings;

use dsx_protocol::DecodeError;
use dsx_transport::{Connection, TransportError};
use prost::Message;

pub mod files;

/// The generated messages.
#[allow(clippy::all)]
pub mod types {
    include!(concat!(env!("OUT_DIR"), "/dsl.base.v1.rs"));
}

include!(concat!(env!("OUT_DIR"), "/schema.rs"));

pub use types::envelope::Body;
use types::{Envelope, Hello};

/// The name the guest reaches DSL's service by: `/dev/host-dsl-base`.
pub const LINK: &str = "dsl-base";

/// The name the guest opens a shell's own connection by: `/dev/host-dsl-shell`.
pub const SHELL_LINK: &str = "dsl-shell";

/// The name the guest's compositor reaches the host's window manager by: `/dev/host-dsl-windows`.
pub const WINDOWS_LINK: &str = "dsl-windows";

/// The names the Vulkan driver of an app reaches the host's renderer by, for what a thread draws
/// and for the process as a whole: `/dev/host-graphics` and `/dev/host-graphics-process`. A host has
/// them where it has a renderer. Over these an app reaches its own pictures alone.
pub const GRAPHICS_LINK: &str = "graphics";
pub const GRAPHICS_PROCESS_LINK: &str = "graphics-process";

/// The compositor's way to the renderer: it shows the pictures of every app, in the windows. So the
/// device is root's.
pub const GRAPHICS_WINDOWS_LINK: &str = "graphics-windows";

/// The folder of the host with that driver, as the guest mounts it.
pub const GRAPHICS_FOLDER: &str = "graphics-driver";

/// The driver's file in it.
pub const GRAPHICS_DRIVER: &str = "libvulkan_dsl.so";
/// What stands for the host's GPU among the guest's devices. The kernel has it while the host has a
/// renderer.
pub const GRAPHICS_NODE: &str = "/dev/dri/renderD128";

/// The folder of the host with the X server for distributions that have none of their own, as the guest
/// mounts it, and the server's file in it. A host has it where it shows windows.
pub const X_SERVER_FOLDER: &str = "x-server";
pub const X_SERVER: &str = "Xwayland";

/// The name it reaches the link of its buffers by, which only a Linux host serves.
pub const BUFFERS_LINK: &str = "dsl-buffers";
/// The name it reaches the link of the pictures by that it draws with the processor, for a Linux host
/// where no GPU draws. Each connection carries the memory of one, which the host may write.
pub const PICTURES_LINK: &str = "dsl-pictures";

/// Encodes `body` as one frame.
pub fn encode(body: Body) -> Vec<u8> {
    Envelope { body: Some(body) }.encode_to_vec()
}

/// Decodes one frame. Malformed input is an error, never a panic.
pub fn decode(frame: &[u8]) -> Result<Body, DecodeError> {
    Envelope::decode(frame)
        .map_err(|error| DecodeError(error.to_string()))?
        .body
        .ok_or_else(|| DecodeError("a message without a body".into()))
}

/// Sends `body` as one frame.
pub fn send(connection: &mut dyn Connection, body: Body) -> Result<(), TransportError> {
    connection.send(&encode(body))
}

/// This build's first message.
pub fn local_hello(build: &str) -> Hello {
    Hello {
        schema_hash: SCHEMA_HASH.to_vec(),
        build: build.to_owned(),
    }
}

/// Whether the guest's first program was built from this definition; why not, when it was not.
pub fn check(guest: &Hello) -> Result<(), String> {
    if guest.schema_hash == SCHEMA_HASH {
        return Ok(());
    }
    Err(format!(
        "the guest's first files ({}) are not of this DSL's build; install DSL again",
        guest.build
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_carry_messages_and_garbage_is_an_error() {
        let up = Body::DistributionUp(types::DistributionUp {
            id: "ubuntu-26.04".into(),
        });
        assert_eq!(decode(&encode(up.clone())).unwrap(), up);
        assert!(decode(&[]).is_err());
        assert!(decode(&[0xff; 9]).is_err());
    }

    #[test]
    fn a_first_program_of_another_definition_is_refused() {
        let mut hello = local_hello("dsl-init 1");
        assert_eq!(check(&hello), Ok(()));
        hello.schema_hash[0] ^= 1;
        assert!(check(&hello).unwrap_err().contains("dsl-init 1"));
    }
}
