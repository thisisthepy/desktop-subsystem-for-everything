use super::*;

struct Two {
    state: PathBuf,
    home: PathBuf,
}

impl Two {
    fn new(name: &str) -> Two {
        let own = std::env::temp_dir().join(format!("dsl-ssh-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&own);
        let two = Two {
            state: own.join("state"),
            home: own.join("home"),
        };
        std::fs::create_dir_all(&two.state).unwrap();
        std::fs::create_dir_all(&two.home).unwrap();
        two
    }

    fn follow(&self, ids: &[&str]) {
        let ids: Vec<String> = ids.iter().map(|id| (*id).to_owned()).collect();
        follow_in(&self.state, &self.home, Path::new("/opt/100%/dsl"), &ids).unwrap();
    }

    fn users(&self) -> Option<Vec<u8>> {
        std::fs::read(self.home.join(USERS)).ok()
    }

    fn write(&self, text: &[u8]) {
        std::fs::create_dir_all(self.home.join(".ssh")).unwrap();
        std::fs::write(self.home.join(USERS), text).unwrap();
    }

    fn line(&self) -> String {
        include(&self.state.join(FOLDER).join(FILE))
    }
}

impl Drop for Two {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(self.state.parent().unwrap());
    }
}

#[test]
fn l_fr23_the_users_file_has_one_line_more_and_is_as_before_once_dsl_is_gone() {
    for before in [
        &b"Host work\n    User ana\n"[..],
        b"Host work\r\n    User ana\r\n",
        b"\xef\xbb\xbfHost work\n",
        b"no end",
        b"\n",
    ] {
        let two = Two::new("line");
        two.write(before);
        two.follow(&["ubuntu-26.04"]);
        let line = two.line();
        let now = two.users().unwrap();
        assert!(now.len() > before.len() && has(&now, &line));
        // Before the first host, where it is for all of them, and once.
        let first = now.strip_prefix(MARK).unwrap_or(&now);
        assert!(first.starts_with(line.as_bytes()));
        two.follow(&["ubuntu-26.04", "mine"]);
        assert_eq!(two.users().unwrap(), now);
        two.follow(&[]);
        assert_eq!(two.users().unwrap(), before);
        assert!(!two.state.join(FOLDER).exists());
    }
}

#[test]
fn l_fr23_a_file_that_was_not_there_is_gone_again() {
    let two = Two::new("none");
    two.follow(&[]);
    assert_eq!(two.users(), None);
    two.follow(&["mine"]);
    assert_eq!(two.users().unwrap(), format!("{}\n", two.line()).as_bytes());
    two.follow(&[]);
    assert_eq!(two.users(), None);
}

#[cfg(unix)]
#[test]
fn l_fr23_a_link_stays_one_and_leads_to_what_it_did() {
    use std::os::unix::fs::symlink;
    for before in ["", "Host work\n"] {
        let two = Two::new("link");
        let kept = two.home.join("kept");
        std::fs::write(&kept, before).unwrap();
        std::fs::create_dir_all(two.home.join(".ssh")).unwrap();
        let users = two.home.join(USERS);
        symlink(&kept, &users).unwrap();
        two.follow(&["mine"]);
        assert_eq!(std::fs::read_link(&users).unwrap(), kept);
        let now = std::fs::read_to_string(&kept).unwrap();
        assert_eq!(now, format!("{}\n{before}", two.line()));
        two.follow(&[]);
        assert_eq!(std::fs::read_link(&users).unwrap(), kept);
        assert_eq!(std::fs::read_to_string(&kept).unwrap(), before);
    }
}

#[cfg(unix)]
#[test]
fn l_fr23_nothing_is_made_where_a_link_leads_to_no_file() {
    let two = Two::new("astray");
    let nowhere = two.home.join("nowhere");
    std::fs::create_dir_all(two.home.join(".ssh")).unwrap();
    std::os::unix::fs::symlink(&nowhere, two.home.join(USERS)).unwrap();
    let ids = ["mine".to_owned()];
    let done = follow_in(&two.state, &two.home, Path::new("/dsl"), &ids);
    assert!(done.is_err() && !nowhere.exists());
}

#[cfg(unix)]
#[test]
fn l_fr23_who_may_read_the_users_file_stays_as_it_was() {
    use std::os::unix::fs::PermissionsExt;
    let mode = |path: &Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
    let two = Two::new("mode");
    two.write(b"Host work\n");
    let users = two.home.join(USERS);
    std::fs::set_permissions(&users, std::fs::Permissions::from_mode(0o640)).unwrap();
    two.follow(&["mine"]);
    assert_eq!(mode(&users), 0o640);
    two.follow(&[]);
    assert_eq!(mode(&users), 0o640);
    // A folder that DSL makes for the file is the user's alone, as SSH wants it.
    let new = Two::new("mode-new");
    new.follow(&["mine"]);
    assert_eq!(mode(&new.home.join(".ssh")), 0o700);
}

#[test]
fn l_fr23_a_file_that_cannot_be_written_stays_and_is_said() {
    let two = Two::new("read-only");
    two.write(b"Host work\n");
    let users = two.home.join(USERS);
    let set = |read_only: bool| {
        let mut rights = std::fs::metadata(&users).unwrap().permissions();
        #[allow(clippy::permissions_set_readonly_false)]
        rights.set_readonly(read_only);
        std::fs::set_permissions(&users, rights).unwrap();
    };
    set(true);
    // Root writes it all the same.
    if std::fs::File::options().append(true).open(&users).is_err() {
        let ids = ["mine".to_owned()];
        let done = follow_in(&two.state, &two.home, Path::new("/dsl"), &ids);
        assert!(done.unwrap_err().contains("config"));
        assert_eq!(two.users().unwrap(), b"Host work\n");
    }
    set(false);
}

#[test]
fn l_fr23_what_the_user_wrote_since_stays() {
    let two = Two::new("since");
    two.follow(&["mine"]);
    let line = two.line();
    two.write(format!("Host a\n\n  {line}\r\nHost b\n").as_bytes());
    two.follow(&["mine"]);
    two.follow(&[]);
    assert_eq!(two.users().unwrap(), b"Host a\n\nHost b\n");
}

#[test]
fn l_fr23_each_distribution_has_a_name_that_leads_to_it() {
    let two = Two::new("names");
    two.follow(&["ubuntu-26.04", "MyBox", "ubuntu-26.04+gnome"]);
    let text = std::fs::read_to_string(two.state.join(FOLDER).join(FILE)).unwrap();
    for line in [
        "Host ubuntu-26.04.dsl\n",
        "Host MyBox.dsl mybox.dsl\n",
        "Host ubuntu-26.04.gnome.dsl\n",
        " ssh ubuntu-26.04+gnome\n",
    ] {
        assert!(text.contains(line), "{line}{text}");
    }
    let key = Path::new("/k");
    let own = entry("a", Some("ana"), Path::new("/opt/100%/dsl"), None, key);
    assert!(own.contains("\n    User ana\n"), "{own}");
    assert!(
        own.contains("\n    ProxyCommand \"/opt/100%%/dsl\" ssh a\n"),
        "{own}"
    );
    let other = entry("a", None, key, Some(Path::new("/s")), key);
    assert!(!other.contains("User "), "{other}");
    assert!(other.contains(" \"/k\" --state \"/s\" ssh a\n"), "{other}");
    two.follow(&["MyBox"]);
    let text = std::fs::read_to_string(two.state.join(FOLDER).join(FILE)).unwrap();
    assert_eq!(text.matches("\nHost ").count(), 1);
}

#[test]
fn l_fr23_the_key_stays_and_is_in_openssh_s_form() {
    let two = Two::new("key");
    two.follow(&["mine"]);
    let folder = two.state.join(FOLDER);
    let read = |name: &str| std::fs::read_to_string(folder.join(name)).unwrap();
    let (key, public) = (read(KEY), read(PUBLIC));
    two.follow(&["mine", "other"]);
    assert_eq!((read(KEY), read(PUBLIC)), (key.clone(), public.clone()));
    assert!(public.starts_with("ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAI"));
    // "openssh-key-v1", "none" and "none".
    assert!(key
        .lines()
        .nth(1)
        .unwrap()
        .starts_with("b3BlbnNzaC1rZXktdjEAAAAABG5vbmUAAAAEbm9uZQ"));
    assert!(key.lines().all(|line| line.len() <= 70));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(folder.join(KEY))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
    }
}

#[test]
fn l_fr23_base64_is_as_everywhere() {
    for (bytes, text) in [
        (&b""[..], ""),
        (b"f", "Zg=="),
        (b"fo", "Zm8="),
        (b"foo", "Zm9v"),
        (b"\xff\xfe\xfd\xfc", "//79/A=="),
    ] {
        assert_eq!(base64(bytes), text);
    }
}

#[test]
fn l_fr23_the_server_is_one_line_for_any_shell() {
    let two = Two::new("server");
    assert!(server(&two.state).is_err());
    two.follow(&["mine"]);
    let line = server(&two.state).unwrap();
    let script = line.strip_prefix("exec /bin/sh -c '").unwrap();
    let script = script.strip_suffix('\'').unwrap();
    assert!(!script.contains('\'') && !script.contains("\\\\"));
    let public = std::fs::read_to_string(two.state.join(FOLDER).join(PUBLIC)).unwrap();
    assert!(script.contains(&public));
    // What DSL gives a shell reaches a session too, which the server gives nothing else.
    let names = script.split_once("for name in ").unwrap().1;
    let names: Vec<&str> = names.split_once(';').unwrap().0.split(' ').collect();
    for name in ["BROWSER", "http_proxy", "https_proxy", "no_proxy"] {
        assert!(names.contains(&name), "{name}");
    }
    // Nobody else's words get in.
    std::fs::write(two.state.join(FOLDER).join(PUBLIC), "a'; reboot").unwrap();
    assert!(server(&two.state).is_err());
}
