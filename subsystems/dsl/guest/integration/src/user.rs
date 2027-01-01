//! The user of a distribution: who the host's user is there. A shell, the apps and the files that
//! the host opens, and the folders it shares are all this user's: the distribution's default user,
//! whom the host names.

use crate::tree::Tree;

/// The most `/etc/passwd` is read of.
pub const MOST: usize = 4 * 1024 * 1024;

/// Who the user is when the one the host names is not there.
pub const ROOT: &str = "root";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct User {
    pub name: String,
    pub uid: u32,
    pub gid: u32,
    /// `/` for one who has none.
    pub home: String,
    pub shell: String,
}

/// The user `name` of the distribution whose `/etc/passwd` is `passwd`.
pub fn named(passwd: &str, name: &str) -> Option<User> {
    passwd.lines().find_map(|line| {
        let parts: Vec<&str> = line.split(':').collect();
        let [found, _, uid, gid, _, home, shell] = parts[..] else {
            return None;
        };
        if found != name {
            return None;
        }
        let real = home.starts_with('/') && !home.split('/').any(|part| part == "..");
        let home = home.trim_end_matches('/');
        Some(User {
            name: found.to_owned(),
            uid: uid.parse().ok()?,
            gid: gid.parse().ok()?,
            home: if real && !home.is_empty() { home } else { "/" }.to_owned(),
            shell: if shell.is_empty() { "/bin/sh" } else { shell }.to_owned(),
        })
    })
}

/// The default user `name`, or root when the distribution has no such user: one who is gone locks
/// nobody out of it.
pub fn or_root(passwd: &str, name: &str) -> User {
    let found = named(passwd, name).or_else(|| named(passwd, ROOT));
    found.unwrap_or_else(|| User {
        name: ROOT.into(),
        uid: 0,
        gid: 0,
        home: "/root".into(),
        shell: "/bin/sh".into(),
    })
}

/// As [`or_root`], of the distribution whose files are in `tree`.
pub fn find(tree: &dyn Tree, name: &str) -> User {
    or_root(&tree.text("/etc/passwd", MOST).unwrap_or_default(), name)
}

/// The language the distribution is set to (`ko_KR`), or an empty text.
pub fn language(tree: &dyn Tree) -> String {
    ["/etc/locale.conf", "/etc/default/locale"]
        .iter()
        .filter_map(|path| tree.text(path, MOST))
        .find_map(|text| {
            let set = text.lines().find_map(|line| line.strip_prefix("LANG="))?;
            let set = set.trim_matches(['"', '\'']);
            Some(set.split('.').next().unwrap_or(set).to_owned())
        })
        .unwrap_or_default()
}

/// The user's folder that programs know as `folder` (`Documents`, `Videos`), below the home. A
/// distribution in another language names it so, and says how in the user's `user-dirs.dirs`.
pub fn standard_folder(tree: &dyn Tree, user: &User, folder: &str) -> String {
    let key = match folder {
        "Downloads" => "XDG_DOWNLOAD_DIR".to_owned(),
        other => format!("XDG_{}_DIR", other.to_ascii_uppercase()),
    };
    let path = format!("{}/.config/user-dirs.dirs", user.home);
    let named = tree.text(&path, MOST).and_then(|text| {
        let value = text
            .lines()
            .filter_map(|line| line.trim().strip_prefix(&key)?.strip_prefix('='))
            .next_back()?
            .trim_matches('"')
            .to_owned();
        let below = value.strip_prefix("$HOME/")?.trim_matches('/').to_owned();
        let plain = !below.is_empty() && !below.split('/').any(|part| part == "..");
        plain.then_some(below)
    });
    named.unwrap_or_else(|| folder.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tree::fake::Files;

    const PASSWD: &str = "root:x:0:0:root:/root:/bin/bash\n\
                          nobody:x:65534:65534::/nonexistent:/usr/sbin/nologin\n\
                          second:x:1001:1001::/home/second:/bin/bash\n\
                          ana:x:1000:100:Ana,,,:/home/ana/:/bin/bash\n";

    #[test]
    fn l_fr11_the_hosts_user_is_the_default_user_or_root_when_they_are_gone() {
        let files = Files::default().with("/etc/passwd", PASSWD);
        let ana = find(&files, "ana");
        assert_eq!((ana.uid, ana.gid), (1000, 100));
        assert_eq!((ana.name.as_str(), ana.home.as_str()), ("ana", "/home/ana"));
        // Being there makes nobody the default user.
        for gone in ["root", "", "bo"] {
            assert_eq!(find(&files, gone).name, "root");
        }
        assert_eq!(find(&Files::default(), "ana").home, "/root");
        let odd = "a:x:1:1::../x:\nb:x:2:2::/home/../..:/bin/zsh\n";
        assert_eq!(named(odd, "a").unwrap().home, "/");
        assert_eq!(named(odd, "a").unwrap().shell, "/bin/sh");
        assert_eq!(named(odd, "b").unwrap().home, "/");
    }

    #[test]
    fn x_fr21_a_standard_folder_has_the_name_the_distribution_gave_it() {
        let files = Files::default().with("/etc/passwd", PASSWD).with(
            "/home/ana/.config/user-dirs.dirs",
            "# made by xdg-user-dirs-update\nXDG_DOCUMENTS_DIR=\"$HOME/문서\"\n\
             XDG_DOWNLOAD_DIR=\"$HOME/다운로드\"\nXDG_MUSIC_DIR=\"$HOME/\"\n\
             XDG_VIDEOS_DIR=\"$HOME/../other\"\n",
        );
        let ana = find(&files, "ana");
        for (folder, name) in [
            ("Documents", "문서"),
            ("Downloads", "다운로드"),
            // One that is the home itself, or leaves it, is not taken.
            ("Music", "Music"),
            ("Videos", "Videos"),
            ("Desktop", "Desktop"),
        ] {
            assert_eq!(standard_folder(&files, &ana, folder), name);
        }
    }

    #[test]
    fn lfr5_the_distributions_language_is_read() {
        let files = Files::default().with("/etc/default/locale", "LANG=\"ko_KR.UTF-8\"\n");
        assert_eq!(language(&files), "ko_KR");
        assert_eq!(language(&Files::default()), "");
    }
}
