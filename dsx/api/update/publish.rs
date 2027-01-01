//! The project's side of the program lists: the list of one setup file, written and signed as the
//! release publishes it. What it writes is what [`super::program`] reads, so the format has one
//! definition.
//!
//! The key that signs is a seed of 32 bytes in hexadecimal. It is the project owner's: it is
//! given to this code as a value, never made or kept by it, and without it no list is written.

use ed25519_dalek::{Signer, SigningKey};
use sha2::{Digest, Sha256};

use super::program::{self, ProgramManifest, SetupFile, Version};
use super::{from_hex, to_hex};

/// The key that signs, from the value `name` holds it as. An absent or empty value is said as
/// what it is: there is no list without the key.
pub fn signing_key(name: &str, value: Option<&str>) -> Result<SigningKey, String> {
    let value = value.map(str::trim).filter(|value| !value.is_empty());
    let Some(value) = value else {
        return Err(format!(
            "{name} is not set: no list of releases is written without the key that signs it"
        ));
    };
    // The value is a secret, so it is not repeated.
    from_hex::<32>(value)
        .map(|seed| SigningKey::from_bytes(&seed))
        .ok_or_else(|| format!("{name} does not hold a key of 32 bytes in hexadecimal"))
}

/// The public half of `key`, as a build is given it to trust.
pub fn public_key(key: &SigningKey) -> String {
    to_hex(key.verifying_key().as_bytes())
}

/// A list and its signature, to be served side by side.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SignedList {
    /// The list, byte for byte as it was signed.
    pub list: String,
    /// The signature in hexadecimal, served at the list's address plus `.sig`.
    pub signature: String,
}

/// The list that offers `version`, installed by the setup file of the bytes `setup`, which is
/// served at `url`; signed with `key`, and read back as a computer reads it.
pub fn program_list(
    key: &SigningKey,
    version: &str,
    url: &str,
    setup: &mut dyn std::io::Read,
) -> Result<SignedList, String> {
    Version::parse(version)?;
    let file = SetupFile {
        url: url.to_owned(),
        size: 0,
        sha256: String::new(),
    };
    if file.file_name().is_none() {
        return Err(format!("{url} ends in no file's name"));
    }
    let mut hash = Sha256::new();
    let mut size = 0u64;
    let mut buffer = vec![0u8; 1 << 16];
    loop {
        let read = match setup.read(&mut buffer) {
            Ok(0) => break,
            Ok(read) => read,
            Err(why) if why.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(why) => return Err(format!("reading the setup file: {why}")),
        };
        hash.update(&buffer[..read]);
        size += read as u64;
    }
    if size == 0 {
        return Err("the setup file is empty".to_owned());
    }
    let list = ProgramManifest {
        format: program::FORMAT,
        version: version.to_owned(),
        setup: SetupFile {
            size,
            sha256: to_hex(&hash.finalize()),
            ..file
        },
    };
    let mut list = serde_json::to_string_pretty(&list).map_err(|why| why.to_string())?;
    list.push('\n');
    let signature = to_hex(&key.sign(list.as_bytes()).to_bytes());
    program::verify("DSX", list.as_bytes(), &signature, &[key.verifying_key()])
        .map_err(|why| why.text("DSX"))?;
    Ok(SignedList { list, signature })
}
