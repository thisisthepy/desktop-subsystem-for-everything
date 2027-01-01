//! Opens a link for a program of a distribution: with the distribution's own browser
//! ([`crate::browser`]), or with the host's.

use std::ffi::{OsStr, OsString};
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::Command;

use dsx_base::web_link;

use crate::browser::{own, XDG_OPEN};
use crate::door::{ask, Asked};
use crate::exec::Target;
use crate::root::Root;

/// What this program does by the name `name`: opens the one thing it is given. It becomes the
/// distribution's browser where there is one.
pub fn main(name: &str, words: &[OsString]) -> Result<(), String> {
    let [word] = words else {
        return Err(format!("usage: {name} <link>"));
    };
    let word = word.to_str().ok_or("the link is no text")?;
    let web = web_link::checked(word);
    if name == XDG_OPEN && web.is_err() {
        return Err(format!(
            "{word:?} is no web link; the package xdg-utils opens files and other links"
        ));
    }
    let word = web.as_ref().map_or(word, |link| *link);
    let target = Target::parse(word).ok_or_else(|| format!("{word:?} is no path and no link"))?;
    let set = |name: &str| {
        std::env::var(name)
            .ok()
            .filter(|value| value.starts_with('/'))
    };
    let home = set("HOME").unwrap_or_else(|| "/root".into());
    let config = set("XDG_CONFIG_HOME").unwrap_or_else(|| format!("{home}/.config"));
    let tree = Root::open(Path::new("/")).map_err(|why| why.to_string())?;
    if let Some(line) = own(&tree, &home, &config, &target) {
        // Debian's own chooser goes by this variable, which would lead back here.
        let why = Command::new(&line[0])
            .args(&line[1..])
            .env_remove("BROWSER")
            .exec();
        return Err(format!("{} does not start: {why}", line[0]));
    }
    ask(&Asked::Open(web?.to_owned())).map(drop)
}

/// The name this program was started by, when that is one of a browser's.
pub fn name(started_as: Option<&OsStr>) -> Option<&'static str> {
    let name = Path::new(started_as?).file_name()?;
    [crate::browser::NAME, XDG_OPEN]
        .into_iter()
        .find(|one| name == *one)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn l_fr24_the_program_goes_by_the_name_it_is_started_by() {
        let name = |path: &str| name(Some(OsStr::new(path)));
        assert_eq!(name("/run/dsl/browser"), Some("browser"));
        assert_eq!(name("xdg-open"), Some("xdg-open"));
        assert_eq!(name(crate::units::PROGRAM), None);
    }

    #[test]
    fn l_fr24_xdg_open_opens_no_file_on_the_host() {
        for word in ["file:///etc/passwd", "/etc/passwd", "ms-settings:", "a.txt"] {
            assert!(main(XDG_OPEN, &[word.into()]).is_err(), "{word}");
        }
    }
}
