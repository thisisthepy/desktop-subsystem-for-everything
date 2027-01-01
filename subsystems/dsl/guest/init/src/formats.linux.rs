//! The formats of programs that a distribution has interpreters for, which the kernel starts them by
//! (`binfmt.d`).
//!
//! systemd starts three programs one after the other for them: one that mounts the place where the kernel is
//! asked, one that reads the distribution's lines and one of DSL's own. A start waits for all three, and what
//! they do is a few writes. So the guest's first program does it as it enters the distribution.

use std::fs;
use std::io;
use std::path::Path;

use crate::devices;

/// Where the lines are, below each folder that has such.
const FOLDER: &str = "binfmt.d";

/// Tells the kernel of the formats of the distribution whose root is this process's own, as systemd's program
/// does: all that it was told before is taken back first, and programs of Windows are known again after that. Says whether there were any, or why this is left to systemd.
pub fn tell() -> Result<bool, String> {
    let mut lines = Vec::new();
    for file in devices::files(Path::new("/"), FOLDER)?.into_values() {
        let text = fs::read_to_string(&file).map_err(|why| format!("{}: {why}", file.display()))?;
        for line in text.lines() {
            lines.extend(rule(line)?.map(|name| (name, line.trim().to_owned())));
        }
    }
    if lines.is_empty() {
        return Ok(false);
    }
    let failed = |name: &str, why: io::Error| format!("the format {name}: {why}");
    let place = Path::new(dsl_run::FORMATS);
    fs::write(place.join("status"), "-1").map_err(|why| failed("list", why))?;
    for (name, line) in lines {
        // The last line of a name counts.
        match fs::write(place.join(&name), "-1") {
            Err(why) if why.kind() != io::ErrorKind::NotFound => return Err(failed(&name, why)),
            _ => {}
        }
        fs::write(place.join("register"), line).map_err(|why| failed(&name, why))?;
    }
    dsl_run::register(dsl_run::PROGRAM).map_err(|why| failed("of Windows", why))?;
    Ok(true)
}

/// The name in a line, if it is one of a format.
fn rule(line: &str) -> Result<Option<String>, String> {
    let line = line.trim();
    let mut letters = line.chars();
    let Some(between) = letters.next().filter(|first| !matches!(first, '#' | ';')) else {
        return Ok(None);
    };
    let name = letters.as_str().split(between).next().unwrap_or("");
    if name.contains('/') || ["", ".", "..", "register", "status"].contains(&name) {
        return Err(format!("the line \"{line}\" names no format"));
    }
    Ok(Some(name.to_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn l_fr3_a_line_of_a_format_begins_with_what_is_between_its_words() {
        let pythons = ":python3.12:M::\\xcb\\x0d\\x0d\\x0a::/usr/bin/python3.12:";
        assert_eq!(rule(pythons), Ok(Some("python3.12".into())));
        assert_eq!(rule(" ,mine,E,,x,,/bin/cat, "), Ok(Some("mine".into())));
        for line in ["", "  ", "# :a:E::x::/bin/cat:", ";"] {
            assert_eq!(rule(line), Ok(None), "{line}");
        }
        for line in [
            "::E::x::/bin/cat:",
            ":status:E::x::/bin/cat:",
            ":a/b:E:",
            ":",
        ] {
            assert!(rule(line).is_err(), "{line}");
        }
    }
}
