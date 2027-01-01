//! A disk of somebody else's in a distribution (`dsl mount`), on the kernel that a user's computer runs.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use std::process::Output;

use super::{program, shell, Shell, AS_ROOT};

/// Runs `dsl` with `words`, and gives what it said.
fn dsl(shell: &Shell, words: &[&str]) -> Output {
    let done = program(&shell.programs, "dsl")
        .arg("--state")
        .arg(&shell.state)
        .args(words)
        .output()
        .unwrap();
    Shell::show(&words.join(" "), &done);
    done
}

fn must(shell: &Shell, words: &[&str]) -> String {
    let done = dsl(shell, words);
    assert!(
        done.status.success(),
        "dsl {words:?} ended with {}",
        done.status
    );
    String::from_utf8_lossy(&done.stdout).into_owned()
}

/// Whether root of the distribution runs a command to a good end.
fn as_root(shell: &Shell, command: &[&str]) -> bool {
    shell.run_as(None, &AS_ROOT, command).status.success()
}

/// Whether the ext4 at the beginning of the file at `path` was unmounted, with nothing left in its journal.
fn is_clean(path: &Path) -> bool {
    let mut about = [0; 1024];
    let mut file = File::open(path).unwrap();
    file.seek(SeekFrom::Start(1024)).unwrap();
    file.read_exact(&mut about).unwrap();
    let u16_at = |at: usize| u16::from_le_bytes([about[at], about[at + 1]]);
    assert_eq!(u16_at(0x38), 0xef53, "there is no ext4");
    // Unmounted, and not to be recovered.
    u16_at(0x3a) == 1 && u16_at(0x60) & 4 == 0
}

/// What the host's own tools for the file system say, where it has them.
fn another_linux_reads(path: &Path, file: &str, wanted: &str) {
    let run = |what: &str, words: &[&str]| {
        let done = std::process::Command::new(what)
            .args(words)
            .arg(path)
            .output();
        done.ok().inspect(|done| Shell::show(what, done))
    };
    if let Some(done) = run("e2fsck", &["-f", "-n"]) {
        assert!(done.status.success(), "e2fsck found errors");
    }
    if let Some(done) = run("debugfs", &["-R", &format!("cat {file}")]) {
        assert_eq!(String::from_utf8_lossy(&done.stdout).trim(), wanted);
    }
}

#[test]
#[ignore = "needs DSL's programs and a distribution's image"]
fn l_fr16_a_disk_image_is_written_in_a_distribution_and_whole_afterwards() {
    let shell = shell("disks");
    let folder = shell.state.parent().unwrap().join("somebody's disks");
    let _ = std::fs::remove_dir_all(&folder);
    std::fs::create_dir_all(&folder).unwrap();
    let image = folder.join("a disk.img");
    File::create(&image).unwrap().set_len(64 << 20).unwrap();
    let path = image.to_str().unwrap();

    // The disk alone, on which the distribution's own tool makes a file system.
    let said = must(&shell, &["mount", path, "--bare"]);
    assert!(said.contains("/dev/sda"), "{said}");
    shell.must_as_root(&["mkfs.ext4", "-q", "-b", "1024", "/dev/sda"]);
    shell.must_as_root(&["blockdev", "--flushbufs", "/dev/sda"]);
    must(&shell, &["unmount", path]);
    assert!(!as_root(&shell, &["test", "-e", "/dev/sda"]));

    let said = must(&shell, &["mount", path]);
    assert!(said.contains("/media/a disk"), "{said}");
    let status = must(&shell, &["status", "--json"]);
    assert!(status.contains("/media/a disk"), "{status}");
    shell.script_as_root(
        "set -e; cd '/media/a disk'\n\
         echo from DSL > kept; mkdir -p a/b; ln kept a/b/linked\n\
         dd if=/dev/urandom of=big bs=1M count=20 status=none; sha256sum big > sums\n\
         dd if=/dev/urandom of=synced bs=3000 count=100 conv=fsync status=none; sha256sum synced >> sums",
    );
    // Another mount of it, and one while it is used.
    assert!(!dsl(&shell, &["mount", path]).status.success());
    shell.script_as_root(
        "cd '/media/a disk' && setsid sleep 1000 > /dev/null 2>&1 & echo $! > /run/user-of-disk",
    );
    let busy = dsl(&shell, &["unmount", path]);
    assert!(!busy.status.success());
    assert!(String::from_utf8_lossy(&busy.stderr).contains("still uses"));
    shell.script_as_root("cd '/media/a disk' && sha256sum -c sums; pkill -f 'sleep 1000'; while pgrep -f 'sleep 1000' > /dev/null; do sleep 0.1; done");
    must(&shell, &["unmount"]);
    assert!(is_clean(&image));
    another_linux_reads(&image, "/a/b/linked", "from DSL");

    // The end of the distribution unmounts it too, and the next start does not have it.
    must(
        &shell,
        &["mount", path, "--name", "again", "--options", "noatime"],
    );
    shell.script_as_root("cd /media/again && sha256sum -c sums && echo more >> kept");
    must(&shell, &["stop"]);
    assert!(is_clean(&image));
    another_linux_reads(&image, "/a/b/linked", "from DSL\nmore");
    assert!(!as_root(&shell, &["mountpoint", "/media/again"]));
    std::fs::remove_dir_all(folder).unwrap();
}

#[test]
#[ignore = "needs DSL's programs and a distribution's image"]
fn l_fr16_partitions_of_a_disk_are_mounted_by_their_number() {
    let shell = shell("partitions");
    let folder = shell.state.parent().unwrap().join("partitioned");
    let _ = std::fs::remove_dir_all(&folder);
    std::fs::create_dir_all(&folder).unwrap();
    let image = folder.join("parts.img");
    File::create(&image).unwrap().set_len(700 << 20).unwrap();
    let path = image.to_str().unwrap();
    must(&shell, &["mount", path, "--bare"]);
    // They are the kernel's, and nothing of them has begun before a disk needs it.
    let known = shell.must_as_root(&["cat", "/proc/filesystems"]);
    for kind in ["ext4", "xfs", "btrfs", "vfat"] {
        let is_known = known.lines().filter(|line| line.trim() == kind).count();
        assert_eq!(is_known, 1, "{kind} in {known}");
    }
    for kind in ["xfs", "btrfs"] {
        assert!(!as_root(
            &shell,
            &["test", "-e", &format!("/sys/fs/{kind}")]
        ));
    }
    // The partitions come to the distribution's `/dev` as its own tool makes them.
    shell.script_as_root(
        "set -e; printf 'label: gpt\\n,40M\\n,320M\\n,\\n' | sfdisk -q /dev/sda\n\
         until test -b /dev/sda3; do sleep 0.1; done\n\
         mkfs.ext4 -q /dev/sda1",
    );
    let said = dsl(&shell, &["mount", path]);
    let why = String::from_utf8_lossy(&said.stderr).into_owned();
    assert!(!said.status.success() && why.contains("1, 2, 3"), "{why}");
    let said = must(&shell, &["mount", path, "--partition", "1"]);
    assert!(said.contains("/media/partsp1"), "{said}");
    shell.must_as_root(&["touch", "/media/partsp1/there"]);
    for (number, kind) in [("2", "xfs"), ("3", "btrfs")] {
        let tool = format!("mkfs.{kind}");
        if !as_root(&shell, &["which", &tool]) {
            eprintln!("skipped: the distribution has no {tool}");
            continue;
        }
        shell.must_as_root(&[&tool, "-f", &format!("/dev/sda{number}")]);
        must(&shell, &["mount", path, "--partition", number]);
        let place = format!("/media/partsp{number}");
        let found = shell.must_as_root(&["stat", "-f", "-c", "%T", &place]);
        assert_eq!(found.trim(), kind);
        let known = shell.must_as_root(&["cat", "/proc/filesystems"]);
        let is_known = known.lines().filter(|line| line.trim() == kind).count();
        assert_eq!(is_known, 1, "{kind} in {known}");
        shell.must_as_root(&["touch", &format!("{place}/there")]);
    }
    let none = dsl(&shell, &["mount", path, "--partition", "9"]);
    assert!(!none.status.success());
    must(&shell, &["unmount", path]);
    assert!(dsl(&shell, &["unmount"]).status.success());
    std::fs::remove_dir_all(folder).unwrap();
}
