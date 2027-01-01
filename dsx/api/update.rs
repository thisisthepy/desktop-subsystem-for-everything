//! What every update the host takes shares: lists the project signs with Ed25519, checked
//! before anything in them is read, and the program list that names the newest release of the
//! subsystem itself.
//!
//! - [`program`]: the program list's format, the versions it names and how they compare, and
//!   which list a computer on each release channel follows.
//! - [`program_lists`]: reading those lists and picking the one that counts.
//! - [`download`]: a file a signed list names, taken only when it is the one the list
//!   describes.
//! - [`publish`]: the program list of a release, written and signed by the project.
//! - [`setup`]: how the setup program of a new version ended.
//!
//! A subsystem keeps what is its own guest's: the list of its guest's images and the rules
//! for choosing one, and the store they are kept in. When its setup runs is the subsystem's
//! too. Its name in a message is given by the subsystem. The platform supplies HTTPS
//! ([`download::Fetch`]).

pub mod download;
pub mod program;
pub mod program_lists;
pub mod publish;
pub mod setup;

use std::fmt;

use ed25519_dalek::{Signature, Verifier, VerifyingKey};

/// Why an update was not applied.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdateError {
    /// The release list's signature is missing or does not match a trusted key.
    BadSignature(String),
    /// The release list is not one this build can read.
    BadManifest(String),
    /// The offered image breaks a rule; the text says which and why.
    Refused(String),
    /// A download failed or did not match its hash or size.
    Download(String),
    /// Reading or writing the image store failed.
    Store(String),
}

impl fmt::Display for UpdateError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            UpdateError::BadSignature(why) => {
                write!(f, "the release list is not signed by the project: {why}")
            }
            UpdateError::BadManifest(why) => write!(f, "the release list is not usable: {why}"),
            UpdateError::Refused(why) => write!(f, "the update was not applied: {why}"),
            UpdateError::Download(why) => write!(f, "downloading the update failed: {why}"),
            UpdateError::Store(why) => write!(f, "the image store: {why}"),
        }
    }
}

impl std::error::Error for UpdateError {}

/// Lower-case hexadecimal.
pub fn to_hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Parses lower- or upper-case hexadecimal of exactly `N` bytes.
pub fn from_hex<const N: usize>(text: &str) -> Option<[u8; N]> {
    let text = text.trim();
    if text.len() != N * 2 || !text.is_ascii() {
        return None;
    }
    let mut out = [0u8; N];
    for (i, byte) in out.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&text[i * 2..i * 2 + 2], 16).ok()?;
    }
    Some(out)
}

/// Checks `signature_hex` (64 bytes in hexadecimal) over `bytes` against `keys`. The error
/// says why in words, for the caller to say which list it was.
pub fn check_signature(
    bytes: &[u8],
    signature_hex: &str,
    keys: &[VerifyingKey],
) -> Result<(), String> {
    if keys.is_empty() {
        return Err("no trusted key is configured".into());
    }
    let signature = from_hex::<64>(signature_hex)
        .map(|bytes| Signature::from_bytes(&bytes))
        .ok_or("the signature is not 64 bytes in hexadecimal")?;
    if !keys.iter().any(|key| key.verify(bytes, &signature).is_ok()) {
        return Err("the signature does not match any trusted key".into());
    }
    Ok(())
}

/// Whether `name` is safe as a single path component. A Debian package of a development build
/// has a `~` in its version; at the start of a name a shell reads one as a home folder.
pub fn is_plain_name(name: &str) -> bool {
    !name.is_empty()
        && name != "."
        && name != ".."
        && !name.starts_with('~')
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b".-_~".contains(&b))
}

/// Parses a trusted public key: 32 bytes in hexadecimal.
pub fn parse_key(hex: &str) -> Result<VerifyingKey, UpdateError> {
    let bytes = from_hex::<32>(hex).ok_or_else(|| {
        UpdateError::BadSignature(format!("{hex:?} is not a 32-byte key in hexadecimal"))
    })?;
    VerifyingKey::from_bytes(&bytes)
        .map_err(|e| UpdateError::BadSignature(format!("{hex:?} is not an Ed25519 key: {e}")))
}
