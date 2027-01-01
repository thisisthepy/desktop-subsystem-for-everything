//! Downloads a publisher's image, and what DSL updates itself from, with the shared core's reading
//! of the web, in DSL's name and over https alone.

use std::io::{IsTerminal, Write};
use std::path::Path;
use std::sync::Arc;

use dsx_api::web::{Policy, Remote, Web};
use dsx_files::bytes::Bytes;
use serde_json::json;

use crate::distros::Pin;

/// Reads an address, or a file, which only a build of DSL for a test names.
pub fn web() -> Web {
    Web::new(format!("DSL/{}", crate::versions::DSL)).with_policy(Policy {
        https_only: true,
        ..Policy::DOWNLOAD
    })
}

/// What `url` holds, `size` bytes, to be read in parts.
pub fn remote(url: &str, size: u64) -> Arc<dyn Bytes> {
    Arc::new(Remote::new(web(), url, size))
}

/// Who hears how far something is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Hears {
    /// The person at the terminal.
    Person,
    /// A program, a line of JSON for each percent.
    Program,
    Nobody,
}

/// Tells how far something is.
pub struct Progress {
    hears: Hears,
    told: Option<u64>,
}

impl Progress {
    /// For the person at the terminal, when there is one.
    pub fn new() -> Self {
        let hears = match std::io::stderr().is_terminal() {
            true => Hears::Person,
            false => Hears::Nobody,
        };
        Self { hears, told: None }
    }

    /// For the program that reads this one's output, such as the settings app.
    pub fn as_json() -> Self {
        Self {
            hears: Hears::Program,
            told: None,
        }
    }

    pub fn at(&mut self, have: u64, all: u64) {
        let percent = have.saturating_mul(100) / all.max(1);
        if self.hears == Hears::Nobody || self.told == Some(percent) {
            return;
        }
        self.told = Some(percent);
        // Nobody may read it any more.
        let _ = match self.hears {
            Hears::Program => writeln!(std::io::stdout(), "{}", json!({ "percent": percent })),
            _ => write!(std::io::stderr(), "\rdsl: {percent}%"),
        };
    }
}

impl Default for Progress {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for Progress {
    fn drop(&mut self) {
        if self.told.is_some() && self.hears == Hears::Person {
            eprintln!();
        }
    }
}

/// Downloads the image of `pin` to `to`, going on with what is there already. Whoever calls this
/// checks the image's sum.
pub fn fetch(pin: &Pin, to: &Path, mut progress: Progress) -> Result<(), String> {
    web().resume(&pin.url, to, pin.download, &mut |have| {
        progress.at(have, pin.download);
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::distros::{pin, Processor};
    use dsx_api::update::download::Fetch;

    #[test]
    fn l_fr17_what_dsl_downloads_comes_over_https_alone() {
        let mut out = Vec::new();
        let why = web().fetch("http://dsl.invalid/list", &mut out);
        assert!(why.unwrap_err().contains("not an https address"));
        let path = std::env::temp_dir().join(format!("dsl-plain-{}", std::process::id()));
        let mut pin = pin("ubuntu-24.04", Processor::X86_64).unwrap();
        pin.url = "http://dsl.invalid/image".into();
        assert!(fetch(&pin, &path, Progress::new())
            .unwrap_err()
            .contains("https"));
        assert!(!path.exists());
    }

    #[test]
    fn a_whole_download_is_not_fetched_again() {
        let path = std::env::temp_dir().join(format!("dsl-fetch-{}", std::process::id()));
        std::fs::write(&path, b"image").unwrap();
        let mut pin = pin("ubuntu-24.04", Processor::X86_64).unwrap();
        (pin.download, pin.url) = (5, "https://dsl.invalid/image".into());
        assert_eq!(fetch(&pin, &path, Progress::new()), Ok(()));
        std::fs::remove_file(&path).unwrap();
    }
}
