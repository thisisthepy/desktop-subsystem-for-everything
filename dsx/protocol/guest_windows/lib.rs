//! What a guest whose system has windows of its own and the window manager on the host tell each
//! other: the generated messages of `guest_windows.proto`, the frame codec, the handshake, and what
//! the host takes of a guest at all ([`checked`]).
//!
//! The guest's side (a compositor, or an agent) opens the connection and says [`types::Hello`]
//! first; the host answers. Either end refuses a peer generated from another definition, so an old
//! one in a running guest never misreads a newer host.

pub mod checked;

use std::fmt;
use std::time::Duration;

use dsx_protocol::DecodeError;
use dsx_transport::{Connection, FrameSender, TransportError};
use prost::Message;

/// The generated messages.
#[allow(clippy::all)]
pub mod types {
    include!(concat!(env!("OUT_DIR"), "/dsx.windows.v1.rs"));
}

include!(concat!(env!("OUT_DIR"), "/schema.rs"));

use types::{
    buffer_message, envelope::Body, BufferMessage, Envelope, Hello, HelloAccepted, HelloRejected,
    RejectReason,
};

/// The protocol version of this build.
pub const PROTOCOL_VERSION: u32 = types::ProtocolVersion::Current as u32;

/// The most bytes one read of a clip asks for: far below a frame's limit, so input waits for no
/// large clip.
pub const CLIP_PIECE: u32 = 256 * 1024;

/// The longest message of the buffer link, which carries numbers and no pixels.
pub const LONGEST_BUFFER_MESSAGE: usize = 4096;

/// A message of the buffer link after its length, as the link carries it.
pub fn frame_buffer_message(body: buffer_message::Body) -> Vec<u8> {
    let message = BufferMessage { body: Some(body) }.encode_to_vec();
    let mut framed = Vec::with_capacity(4 + message.len());
    framed.extend_from_slice(&(message.len() as u32).to_le_bytes());
    framed.extend_from_slice(&message);
    framed
}

/// Decodes one message of the buffer link, without its length.
pub fn decode_buffer_message(message: &[u8]) -> Result<buffer_message::Body, DecodeError> {
    BufferMessage::decode(message)
        .map_err(|error| DecodeError(error.to_string()))?
        .body
        .ok_or_else(|| DecodeError("a buffer message without a body".into()))
}

/// Encodes `body` as one frame.
pub fn encode(body: Body) -> Vec<u8> {
    Envelope { body: Some(body) }.encode_to_vec()
}

/// Decodes one frame. Malformed input is an error, never a panic.
pub fn decode(frame: &[u8]) -> Result<Body, DecodeError> {
    Envelope::decode(frame)
        .map_err(|error| DecodeError(error.to_string()))?
        .body
        .ok_or_else(|| DecodeError("a window message without a body".into()))
}

/// Sends `body` as one frame.
pub fn send(connection: &mut dyn Connection, body: Body) -> Result<(), TransportError> {
    connection.send(&encode(body))
}

/// Sends `body` as one frame on a connection's sending half.
pub fn send_on(sender: &mut dyn FrameSender, body: Body) -> Result<(), TransportError> {
    sender.send(&encode(body))
}

/// This build's [`Hello`], from the side of `guest`, or from the host with none.
pub fn local_hello(build: &str, guest: &str) -> Hello {
    Hello {
        protocol_version: PROTOCOL_VERSION,
        schema_hash: SCHEMA_HASH.to_vec(),
        build: build.to_owned(),
        guest: guest.to_owned(),
    }
}

/// Why a handshake did not complete.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HandshakeError {
    Transport(TransportError),
    /// The peer sent something that is not a usable handshake message.
    Malformed(String),
    /// The two sides do not match: the refusal the host sent, or the one the guest got.
    Rejected {
        reason: RejectReason,
        detail: String,
    },
}

impl fmt::Display for HandshakeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            HandshakeError::Transport(error) => write!(f, "window connection: {error}"),
            HandshakeError::Malformed(why) => write!(f, "invalid window handshake: {why}"),
            HandshakeError::Rejected { detail, .. } => {
                write!(f, "the window connection was refused: {detail}")
            }
        }
    }
}

impl std::error::Error for HandshakeError {}

impl From<TransportError> for HandshakeError {
    fn from(error: TransportError) -> Self {
        HandshakeError::Transport(error)
    }
}

/// Compares a guest's hello with the host's, and gives the refusal when they differ.
pub fn check(peer: &Hello, local: &Hello) -> Result<(), (RejectReason, String)> {
    if peer.protocol_version != local.protocol_version {
        return Err((
            RejectReason::ProtocolVersionMismatch,
            format!(
                "the guest's side ({}) speaks version {}, and the window manager ({}) speaks \
                 version {}; restart the guest so both come from one release",
                peer.build, peer.protocol_version, local.build, local.protocol_version
            ),
        ));
    }
    if peer.schema_hash != local.schema_hash {
        let short =
            |hash: &[u8]| -> String { hash.iter().take(6).map(|b| format!("{b:02x}")).collect() };
        return Err((
            RejectReason::SchemaHashMismatch,
            format!(
                "the guest's side ({}) was built from a different protocol definition (hash {}, \
                 expected {}); restart the guest so both come from one release",
                peer.build,
                short(&peer.schema_hash),
                short(&local.schema_hash)
            ),
        ));
    }
    Ok(())
}

/// The host's side: waits at most `timeout` for the guest's hello, checks it and answers.
pub fn host_accept(
    connection: &mut dyn Connection,
    local: &Hello,
    timeout: Duration,
) -> Result<Hello, HandshakeError> {
    let frame = connection.recv(Some(timeout))?;
    let refusal = match decode(&frame) {
        Ok(Body::Hello(peer)) => match check(&peer, local) {
            Ok(()) => {
                send(
                    connection,
                    Body::HelloAccepted(HelloAccepted {
                        host: Some(local.clone()),
                    }),
                )?;
                return Ok(peer);
            }
            Err(refusal) => refusal,
        },
        Ok(_) => (
            RejectReason::MalformedHello,
            "the first message on the connection was not a Hello".to_owned(),
        ),
        Err(error) => (RejectReason::MalformedHello, error.to_string()),
    };
    let (reason, detail) = refusal;
    // The refusal is a courtesy to the guest; the connection closes either way.
    let _ = send(
        connection,
        Body::HelloRejected(HelloRejected {
            reason: reason as i32,
            detail: detail.clone(),
        }),
    );
    connection.close();
    Err(HandshakeError::Rejected { reason, detail })
}

/// The guest's side: sends `local` and waits at most `timeout` for the answer, which it
/// checks too.
pub fn guest_connect(
    connection: &mut dyn Connection,
    local: &Hello,
    timeout: Duration,
) -> Result<Hello, HandshakeError> {
    send(connection, Body::Hello(local.clone()))?;
    match decode(&connection.recv(Some(timeout))?) {
        Ok(Body::HelloAccepted(accepted)) => {
            let host = accepted
                .host
                .ok_or_else(|| HandshakeError::Malformed("an answer without a Hello".into()))?;
            check(local, &host)
                .map_err(|(reason, detail)| HandshakeError::Rejected { reason, detail })?;
            Ok(host)
        }
        Ok(Body::HelloRejected(rejected)) => Err(HandshakeError::Rejected {
            reason: rejected.reason(),
            detail: rejected.detail,
        }),
        Ok(_) => Err(HandshakeError::Malformed(
            "the host answered with something other than an acceptance or a refusal".into(),
        )),
        Err(error) => Err(HandshakeError::Malformed(error.to_string())),
    }
}
