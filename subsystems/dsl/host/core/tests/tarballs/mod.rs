//! A distribution that goes to a tarball and comes back, to another folder, and under a limit.

use std::path::{Path, PathBuf};

use dsl_host_core::{kernel, layout};

use crate::{given, program, shell, Shell};

/// Says all that is known of every file, in a fixed order: of the ones that the distribution's programs
/// do not write by themselves, and that are its own. The drives of a Windows computer are at `/mnt`,
/// with every file on them.
const LOOK: &str = r#"
import hashlib, os, stat
skipped = ("/dev", "/proc", "/sys", "/run", "/tmp", "/var/tmp", "/var/log", "/var/cache",
           "/var/lib/systemd", "/var/lib/dbus", "/root/.cache", "/mnt")
for folder, folders, files in os.walk("/"):
    folders[:] = sorted(f for f in folders
                        if not os.path.join(folder, f).startswith(skipped))
    for name in sorted(folders + files):
        path = os.path.join(folder, name)
        about = os.lstat(path)
        said = [ascii(path), oct(about.st_mode), about.st_uid, about.st_gid]
        said += sorted((n, os.getxattr(path, n, follow_symlinks=False))
                       for n in os.listxattr(path, follow_symlinks=False))
        if stat.S_ISLNK(about.st_mode):
            said.append(ascii(os.readlink(path)))
        if stat.S_ISREG(about.st_mode):
            said += [about.st_size, about.st_nlink]
            if about.st_size < 1 << 24:
                with open(path, "rb") as file:
                    said.append(hashlib.sha256(file.read()).hexdigest())
        print(*said)
"#;

/// Runs `dsl` with the test's state, and gives how it went and what it said.
pub fn dsl(shell: &Shell, words: &[&str]) -> std::process::Output {
    let done = program(&shell.programs, "dsl")
        .arg("--state")
        .arg(&shell.state)
        .args(words)
        .stdin(std::process::Stdio::null())
        .output()
        .unwrap();
    Shell::show(&format!("dsl {words:?}"), &done);
    done
}

pub fn must(shell: &Shell, words: &[&str]) {
    assert!(dsl(shell, words).status.success(), "dsl {words:?}");
}

fn look(shell: &Shell) -> Vec<String> {
    let said = shell.must(&["python3", "-c", LOOK]);
    said.lines().map(str::to_owned).collect()
}

fn same(one: &[String], other: &[String]) {
    let only = |these: &[String], those: &[String]| {
        let those: std::collections::BTreeSet<_> = those.iter().collect();
        let only = these.iter().filter(|line| !those.contains(line));
        only.take(40).cloned().collect::<Vec<_>>()
    };
    let (gone, new) = (only(one, other), only(other, one));
    assert!(
        gone.is_empty() && new.is_empty(),
        "before: {gone:#?}\nafter: {new:#?}"
    );
    assert!(one.len() > 1000, "only {} files", one.len());
}

/// What a user has that a tarball has to keep: owners, modes, attributes, links, holes, a file that was
/// deleted and a service that was turned on.
fn write_files(shell: &Shell) {
    shell.script(
        "set -e
mkdir -p /srv/tree
cd /srv/tree
seq 100000 > numbers
ln numbers same
ln -s numbers link
ln -s /nowhere/at/all broken
echo x > \"$(printf 'a name\\twith\\nmuch')\"
mkdir -p \"$(printf 'long%.0s' $(seq 60))\"
echo y > \"$(printf 'long%.0s' $(seq 60))/file\"
printf secret > owned
chown 1234:3000000 owned
chmod 4750 owned
python3 -c 'import os; os.setxattr(\"owned\", \"user.word\", b\"a\\nb=\\0\")'
mkfifo pipe
truncate -s 1G hole
echo end >> hole
rm /etc/issue.net
cat > /etc/systemd/system/came-along.service <<END
[Service]
Type=oneshot
RemainAfterExit=yes
ExecStart=/bin/true
[Install]
WantedBy=multi-user.target
END
systemctl enable came-along.service",
    );
}

#[test]
#[ignore = "needs DSL's kernel and a distribution's image"]
fn l_fr14_an_exported_distribution_is_the_same_under_another_name() {
    let mut shell = shell("tarball");
    shell.say_faults();
    write_files(&shell);
    let before = look(&shell);
    let file = shell.state.join("own.tar.gz");
    let file = file.to_str().unwrap().to_owned();
    // It runs, and nobody here says that it may end: it goes on.
    shell.script("touch /run/still-there");
    let refused = dsl(&shell, &["export", &shell.id, &file, "--gzip"]);
    assert!(!refused.status.success() && !Path::new(&file).exists());
    assert!(String::from_utf8_lossy(&refused.stderr).contains("--stop"));
    shell.script("[ -e /run/still-there ]");
    // It ends for this, with DSL. Then DSL runs for the export alone.
    must(&shell, &["export", &shell.id, &file, "--gzip", "--stop"]);
    std::fs::remove_file(&file).unwrap();
    must(&shell, &["export", &shell.id, &file, "--gzip"]);
    must(&shell, &["import", "copied", &file]);
    let taken = dsl(&shell, &["import", "copied", &file]);
    assert!(!taken.status.success());
    must(&shell, &["remove", &shell.id]);
    std::fs::remove_file(&file).unwrap();

    // A shell opens in the distribution that is there. Its computer's name is its own, which every
    // start writes to these two, as WSL does.
    shell.id = "copied".to_owned();
    let others = |mut files: Vec<String>| {
        files.retain(|file| {
            !["'/etc/hostname' ", "'/etc/hosts' "]
                .iter()
                .any(|it| file.starts_with(it))
        });
        files
    };
    same(&others(before), &others(look(&shell)));
    assert_eq!(
        shell.must(&["cat", "/etc/hostname"]),
        shell.must(&["hostname"])
    );
    let names = shell.must(&["cat", "/etc/hosts"]);
    let own = shell.must(&["hostname"]);
    assert!(
        names.contains(&format!("127.0.1.1\t{}", own.trim())),
        "{names}"
    );
    shell.script(
        "set -e
cd /srv/tree
[ \"$(stat --format=%i numbers)\" = \"$(stat --format=%i same)\" ]
[ -p pipe ]
[ ! -e /etc/issue.net ]",
    );
    shell.wait_for_unit("came-along.service", "active");
    // Once it is the user's, turning it off holds.
    shell.must(&["systemctl", "disable", "came-along.service"]);
    shell.power_off();
    let state = shell.states(&["came-along.service"]);
    assert_eq!(state, ["inactive"]);
}

/// What the user has already needs no network: the publisher's image, by itself, and any tarball of a
/// distribution's files, which another tool made.
#[test]
#[ignore = "needs DSL's kernel and a distribution's image"]
fn l_fr14_a_distribution_is_made_of_a_file_that_the_user_has() {
    let mut shell = shell("own-file");
    let image = given("DSL_TEST_IMAGE");
    must(&shell, &["remove", &shell.id]);
    must(&shell, &["install", "--from-file", image.to_str().unwrap()]);
    let has_it = || {
        let listed = dsl(&shell, &["list"]).stdout;
        let listed = String::from_utf8_lossy(&listed).into_owned();
        listed.contains(&format!("* {}", shell.id))
    };
    assert!(has_it());
    must(&shell, &["remove", &shell.id]);
    assert!(!has_it());

    let made = program(&shell.programs, "dsl")
        .arg("--state")
        .arg(&shell.state)
        .args(["import", "mine", "-"])
        .stdin(std::fs::File::open(&image).unwrap())
        .status()
        .unwrap();
    assert!(made.success());
    shell.id = "mine".to_owned();
    assert_eq!(shell.must(&["cat", "/proc/1/comm"]).trim(), "systemd");
}

/// Another drive where the runner has one, and another folder elsewhere.
fn elsewhere(shell: &Shell) -> PathBuf {
    let name = format!("dsl-moved-{}", std::process::id());
    if cfg!(windows) {
        Path::new(r"C:\").join(name)
    } else {
        shell.state.with_extension(name)
    }
}

#[test]
#[ignore = "needs DSL's kernel and a distribution's image"]
fn l_fr15_a_distribution_is_the_same_in_another_folder_and_keeps_to_its_limit() {
    let shell = shell("moved");
    shell.say_faults();
    write_files(&shell);
    let before = look(&shell);
    let to = elsewhere(&shell);
    let to_text = to.to_str().unwrap();
    // It runs, and ends for this.
    must(&shell, &["move", &shell.id, to_text]);
    assert!(!layout::own_place(&shell.state, &shell.id).exists());
    assert!(to.join(layout::FILES).join(kernel::NAMES_FILE).is_file());
    same(&before, &look(&shell));

    // Its files now, and 200 MB more.
    let used = |shell: &Shell| -> Vec<u64> {
        let said = shell.must(&["df", "--block-size=1", "--output=size,used,avail", "/"]);
        let last = said.lines().last().unwrap().split_whitespace();
        last.map(|number| number.parse().unwrap()).collect()
    };
    shell.power_off();
    must(&shell, &["limit", &shell.id, "400MB"]);
    let begin = used(&shell);
    assert_eq!(begin[0], 400 << 20);
    shell.script(
        "set -e
cd /srv
! dd if=/dev/zero of=much bs=1M count=500 2> why
grep 'No space left' why
rm much
dd if=/dev/zero of=some bs=1M count=100 conv=fsync",
    );
    let with = used(&shell);
    assert!(
        with[1].abs_diff(begin[1] + (100 << 20)) < 16 << 20,
        "{begin:?} and {with:?}"
    );
    // The host's own count at the next start says the same.
    shell.power_off();
    let again = used(&shell);
    assert!(
        again[1].abs_diff(with[1]) < 16 << 20,
        "{with:?} and {again:?}"
    );
    shell.power_off();
    must(&shell, &["limit", &shell.id, "none"]);
    assert!(used(&shell)[0] > 400 << 20);
    shell.power_off();
    must(&shell, &["remove", &shell.id]);
    assert!(!to.exists());
}
