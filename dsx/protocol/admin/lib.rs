//! What a user's program and the small service that does what needs an administrator's rights tell each
//! other: the generated messages of `admin.proto`, and the greeting both begin with. Either end refuses a
//! peer that was generated from another definition.

use dsx_protocol::DecodeError;
use prost::Message;

/// The generated messages.
#[allow(clippy::all)]
pub mod types {
    include!(concat!(env!("OUT_DIR"), "/dsx.admin.v1.rs"));
}

include!(concat!(env!("OUT_DIR"), "/schema.rs"));

use types::{envelope::Body, Envelope, Hello};

/// The protocol version of this build.
pub const PROTOCOL_VERSION: u32 = types::ProtocolVersion::Current as u32;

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

/// What the program `build` says first.
pub fn hello(build: &str) -> Hello {
    Hello {
        protocol_version: PROTOCOL_VERSION,
        schema_hash: SCHEMA_HASH.to_vec(),
        build: build.to_owned(),
    }
}

/// Why whoever said `peer` is not understood here, or nothing.
pub fn mismatch(peer: &Hello) -> Option<String> {
    let same = peer.protocol_version == PROTOCOL_VERSION && peer.schema_hash == SCHEMA_HASH;
    (!same).then(|| {
        format!(
            "{} speaks version {} of another definition than this service, which speaks version \
             {PROTOCOL_VERSION}; both have to come from one release",
            peer.build, peer.protocol_version
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn x_fr28_a_program_of_another_definition_is_refused() {
        assert_eq!(mismatch(&hello("dsl")), None);
        let mut older = hello("dsl");
        older.schema_hash[0] ^= 1;
        assert!(mismatch(&older).unwrap().contains("dsl"));
        let mut newer = hello("dsl");
        newer.protocol_version += 1;
        assert!(mismatch(&newer).is_some());
        assert!(decode(&[0xff; 3]).is_err() && decode(&[]).is_err());
    }
}
