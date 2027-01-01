//! dsx-release: writes the signed program lists of a release.
//!
//! ```text
//! dsx-release public-key
//!     prints the public half of the key, for the build that trusts the lists
//! dsx-release list <version> <setup-url> <setup-file> <list.json>
//!     writes the list of the setup file to <list.json>, and its signature to <list.json>.sig
//! ```
//!
//! The secret key is 32 bytes in hexadecimal in `DSX_RELEASE_SIGNING_KEY`, which the release
//! takes from a repository secret of that name. It is read from the environment, so it is never
//! written to a file. Without it nothing is written.

use std::fs::File;
use std::process::ExitCode;

use dsx_api::update::publish;

const KEY: &str = "DSX_RELEASE_SIGNING_KEY";

const USAGE: &str = "usage: dsx-release public-key | \
                     list <version> <setup-url> <setup-file> <list.json>";

fn run(words: &[&str], key: Option<&str>) -> Result<Option<String>, String> {
    match words {
        ["public-key"] => Ok(Some(publish::public_key(&publish::signing_key(KEY, key)?))),
        ["list", version, url, setup, out] => {
            let key = publish::signing_key(KEY, key)?;
            let mut file = File::open(setup).map_err(|why| format!("{setup}: {why}"))?;
            let signed = publish::program_list(&key, version, url, &mut file)?;
            for (path, text) in [
                ((*out).to_owned(), signed.list),
                (format!("{out}.sig"), signed.signature),
            ] {
                std::fs::write(&path, text).map_err(|why| format!("{path}: {why}"))?;
            }
            Ok(None)
        }
        _ => Err(USAGE.to_owned()),
    }
}

fn main() -> ExitCode {
    let words: Vec<String> = std::env::args().skip(1).collect();
    let words: Vec<&str> = words.iter().map(String::as_str).collect();
    match run(&words, std::env::var(KEY).ok().as_deref()) {
        Ok(answer) => {
            if let Some(answer) = answer {
                println!("{answer}");
            }
            ExitCode::SUCCESS
        }
        Err(why) => {
            eprintln!("dsx-release: {why}");
            ExitCode::FAILURE
        }
    }
}
