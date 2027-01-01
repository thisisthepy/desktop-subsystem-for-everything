//! What a publisher's installer takes out of a system that comes as a live system.
//!
//! Such an image is what a computer starts from its installer's medium. It has a user for whoever tries it,
//! who needs no password for anything. The publisher's own installer copies the image and then removes that
//! user, with the packages that are for the medium alone. DSL makes the system's disk of the same image, so
//! the same packages go here, before the system's first program runs. The packages' own programs do it, so
//! that the system knows it as well: an update of a package that was only hidden would make the user again.
//!
//! Nothing is recorded for it. While the package that has the user is there, it was not done, or was cut off,
//! and it is done at that start. A system that still has the user afterwards does not start.

use std::fs;
use std::io;
use std::path::Path;
use std::process::{Command, Stdio};

/// The package of a live system that makes a user without a password, that user, and the packages that go
/// with it, as the settings of the publisher's installer name them.
struct Live {
    package: &'static str,
    user: &'static str,
    others: &'static [&'static str],
}

const LIVE: [Live; 1] = [
    // Wild OS: `packages.conf` and `removeuser.conf` in its `/etc/calamares/modules`.
    Live {
        package: "wildos-live",
        user: "live",
        others: &["wildos-installer", "calamares", "dracut-live"],
    },
];

/// Makes the system whose root this process has one that is installed, unless it is.
pub fn settle() -> io::Result<()> {
    settle_in(Path::new("/"), |packages| {
        let done = Command::new("/usr/bin/dpkg")
            // What other packages do after a change to any file waits for the user's first `apt`: some look
            // through the whole system.
            .args(["--no-triggers", "--purge"])
            .args(packages)
            .env_clear()
            .env("PATH", "/usr/sbin:/usr/bin:/sbin:/bin")
            .env("DEBIAN_FRONTEND", "noninteractive")
            .env("LC_ALL", "C")
            .stdin(Stdio::null())
            .output()?;
        let said = String::from_utf8_lossy(&done.stderr).trim().to_owned();
        Ok(if done.status.success() {
            String::new()
        } else {
            format!("dpkg ended with {}: {said}", done.status)
        })
    })
}

/// [`settle`] for the system at `root`. `remove` removes these packages, and says what went wrong.
fn settle_in(root: &Path, remove: impl Fn(&[&str]) -> io::Result<String>) -> io::Result<()> {
    for live in &LIVE {
        let list = format!("var/lib/dpkg/info/{}.list", live.package);
        if !root.join(list).exists() {
            continue;
        }
        let packages = [&[live.package], live.others].concat();
        let problem = remove(&packages)?;
        let users = fs::read_to_string(root.join("etc/passwd"))?;
        let is_left = (users.lines()).any(|line| line.split(':').next() == Some(live.user));
        if is_left {
            return Err(io::Error::other(format!(
                "its user {}, who needs no password, was not removed: {problem}",
                live.user
            )));
        }
        if !problem.is_empty() {
            crate::sys::say(&format!("dsl-init: removing the live system: {problem}"));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::path::PathBuf;

    const USERS: &str = "root:x:0:0:root:/root:/bin/sh\nlive:x:1000:1000::/home/live:/bin/bash\n";

    fn system(name: &str, packages: &[&str]) -> PathBuf {
        let root = std::env::temp_dir().join(format!("dsl-live-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        for folder in ["etc", "var/lib/dpkg/info"] {
            fs::create_dir_all(root.join(folder)).unwrap();
        }
        for package in packages {
            fs::write(
                root.join(format!("var/lib/dpkg/info/{package}.list")),
                "/.\n",
            )
            .unwrap();
        }
        fs::write(root.join("etc/passwd"), USERS).unwrap();
        root
    }

    #[test]
    fn x_fr39_the_user_of_a_live_system_goes_before_it_starts_and_once() {
        let root = system("once", &["wildos-live", "bash"]);
        let asked = RefCell::new(Vec::new());
        let remove = |packages: &[&str]| {
            asked.borrow_mut().push(packages.join(" "));
            fs::remove_file(root.join("var/lib/dpkg/info/wildos-live.list"))?;
            fs::write(root.join("etc/passwd"), &USERS[..30])?;
            Ok(String::new())
        };
        settle_in(&root, remove).unwrap();
        settle_in(&root, remove).unwrap();
        let all = "wildos-live wildos-installer calamares dracut-live";
        assert_eq!(*asked.borrow(), [all]);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn x_fr39_a_system_that_keeps_the_user_without_a_password_does_not_start() {
        let root = system("kept", &["wildos-live"]);
        let why = settle_in(&root, |_| Ok("no room".into())).unwrap_err();
        assert!(why.to_string().contains("no room"), "{why}");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn x_fr39_a_system_that_is_no_live_one_keeps_its_users() {
        let root = system("installed", &["bash"]);
        settle_in(&root, |_| panic!("nothing is to be removed")).unwrap();
        fs::remove_dir_all(root).unwrap();
    }
}
