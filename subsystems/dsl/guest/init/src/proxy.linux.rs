//! Has a distribution go by the host's proxy ([`dsl_integration::proxy`]) while the host has one.

use std::fs;
use std::io;
use std::path::Path;

use dsl_integration::proxy::{files, units, CAME, SUDOERS, SUDOERS_TEXT};

use crate::units::{Addition, Scope};

/// What a distribution that starts gets for it. `is_there` says whether the host has a proxy now, and `has_sudo`
/// whether the distribution reads such files of `sudo`'s.
pub fn additions(is_there: bool, has_sudo: bool) -> impl Iterator<Item = Addition> {
    let files = files().into_iter().filter(move |_| is_there);
    let files = files.map(|(path, text)| Addition::File {
        path: path.to_owned(),
        bytes: text.into_bytes(),
        mode: 0o644,
    });
    let sudo = has_sudo.then(|| Addition::File {
        path: SUDOERS.to_owned(),
        bytes: SUDOERS_TEXT.as_bytes().to_vec(),
        mode: 0o440,
    });
    let units = units().map(|(name, text, started)| Addition::Unit {
        scope: Scope::System,
        name: name.to_owned(),
        text,
        started,
    });
    files.chain(sudo).chain(units)
}

/// The host got a proxy, or has none any more: the distribution `id`, which runs and whose files are at `root`, goes
/// by that from now on.
pub fn follow(id: &str, root: &Path, is_there: bool) {
    if let Err(why) = change(root, is_there) {
        eprintln!("dsl-init: {id} is not told of the host's proxy: {why}");
    }
}

fn change(root: &Path, is_there: bool) -> io::Result<()> {
    let at = |path: &str| root.join(path.trim_start_matches('/'));
    for (path, text) in files() {
        let path = at(path);
        if is_there {
            fs::create_dir_all(path.parent().expect("a file is in a folder"))?;
            // Whoever reads it has all of it or none.
            let new = path.with_extension("dsl-new");
            fs::write(&new, text)?;
            fs::rename(new, path)?;
        } else {
            match fs::remove_file(path) {
                Err(why) if why.kind() != io::ErrorKind::NotFound => return Err(why),
                _ => {}
            }
        }
    }
    if is_there {
        fs::write(at(CAME), "")?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use dsl_integration::proxy::PLACE;

    #[test]
    fn l_fr27_a_distribution_that_runs_goes_by_the_hosts_proxy_as_it_comes_and_goes() {
        let root = std::env::temp_dir().join(format!("dsl-proxy-{}", std::process::id()));
        fs::create_dir_all(root.join("run/dsl")).unwrap();
        let there = |path: &str| root.join(path.trim_start_matches('/')).exists();
        let all = || files().map(|(path, _)| there(path));
        // It never had one.
        follow("a", &root, false);
        assert_eq!((all(), there(CAME)), ([false; 3], false));
        follow("a", &root, true);
        assert_eq!((all(), there(CAME)), ([true; 3], true));
        fs::remove_file(root.join(&CAME[1..])).unwrap();
        follow("a", &root, false);
        assert_eq!(
            (all(), there(PLACE), there(CAME)),
            ([false; 3], false, false)
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn l_fr27_without_a_proxy_a_distribution_starts_with_no_variables() {
        let files = |is_there, has_sudo| {
            additions(is_there, has_sudo)
                .filter(|one| matches!(one, Addition::File { .. }))
                .count()
        };
        assert_eq!(files(false, false), 0);
        assert_eq!(files(false, true), 1);
        assert_eq!(files(true, true), 4);
    }
}
