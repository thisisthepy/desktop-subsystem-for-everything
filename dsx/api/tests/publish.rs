//! The lists a release writes: they are the ones a computer reads, and none is written without
//! the key that signs them.

use std::collections::HashMap;
use std::io::Write;

use dsx_api::update::download::Fetch;
use dsx_api::update::parse_key;
use dsx_api::update::program::{ProgramError, ReleaseChannel};
use dsx_api::update::program_lists::ProgramLists;
use dsx_api::update::publish::{program_list, public_key, signing_key, SignedList};
use ed25519_dalek::SigningKey;

const NAME: &str = "DSX_RELEASE_SIGNING_KEY";
const LIST: &str = "mem://updates/program-prerelease-linux-x64-deb.json";
const SETUP: &str = "mem://v0.1.1/DSL-v0.1.1-linux-x64.deb";

struct Server(HashMap<String, Vec<u8>>);

impl Fetch for Server {
    fn fetch(&self, url: &str, out: &mut dyn Write) -> Result<u64, String> {
        let body = self.0.get(url).ok_or("404")?;
        out.write_all(body).map_err(|why| why.to_string())?;
        Ok(body.len() as u64)
    }
}

fn read(signed: &SignedList, trusted: &str) -> Result<String, ProgramError> {
    let server = Server(HashMap::from([
        (LIST.to_owned(), signed.list.clone().into_bytes()),
        (format!("{LIST}.sig"), signed.signature.clone().into_bytes()),
    ]));
    let keys = [parse_key(trusted).unwrap()];
    let lists = ProgramLists {
        product: "DSL",
        stable: None,
        prerelease: Some(LIST),
        keys: &keys,
    };
    let (_, list) = lists.newest(ReleaseChannel::Prerelease, &server, &mut |_, _, _| {})?;
    assert_eq!(list.setup.url, SETUP);
    assert_eq!(list.setup.size, 9);
    assert_eq!(list.setup.sha256, sha256_of_the_setup_file());
    Ok(list.version)
}

fn sha256_of_the_setup_file() -> String {
    use sha2::{Digest, Sha256};
    Sha256::digest(b"the setup")
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

#[test]
fn l_fr17_the_list_of_a_release_is_read_by_the_build_that_trusts_its_key() {
    let key = signing_key(NAME, Some(&format!("{}\n", "07".repeat(32)))).unwrap();
    assert_eq!(key.to_bytes(), SigningKey::from_bytes(&[7; 32]).to_bytes());
    let signed = program_list(&key, "0.1.1", SETUP, &mut &b"the setup"[..]).unwrap();
    assert_eq!(read(&signed, &public_key(&key)), Ok("0.1.1".to_owned()));

    let other = signing_key(NAME, Some(&"08".repeat(32))).unwrap();
    let refused = read(&signed, &public_key(&other));
    assert!(
        matches!(refused, Err(ProgramError::BadSignature(_))),
        "{refused:?}"
    );
}

#[test]
fn l_fr17_no_list_is_written_without_the_key() {
    for none in [None, Some(""), Some("  \n")] {
        let why = signing_key(NAME, none).unwrap_err();
        assert!(why.contains(NAME) && why.contains("not set"), "{why}");
    }
    for wrong in ["not-a-key", "0707", &"07".repeat(33)] {
        let why = signing_key(NAME, Some(wrong)).unwrap_err();
        assert!(why.contains(NAME) && !why.contains(wrong), "{why}");
    }
}

#[test]
fn l_fr17_a_list_that_no_computer_could_follow_is_not_written() {
    let key = SigningKey::from_bytes(&[7; 32]);
    let write = |version, url, setup: &[u8]| program_list(&key, version, url, &mut &setup[..]);
    assert!(write("v0.1.1", SETUP, b"setup").is_err());
    assert!(write("0.1.1", "mem://v0.1.1/", b"setup").is_err());
    assert!(write("0.1.1", SETUP, b"").is_err());
}
