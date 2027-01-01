//! Links in a folder of the host, by the tools that developers have make them there.

use crate::{shell, Shell, USER};

/// The Node.js whose archive is unpacked in the folder. It has links itself (`bin/npm`).
const NODE: &str = "v22.12.0";

/// Runs `script` in the folder as the default user, and stops at the first thing in it that fails.
fn there(shell: &Shell, place: &str, script: &str) {
    shell.script(&format!("set -eu\ncd '{place}'\n{script}"));
}

#[test]
#[ignore = "needs DSL's kernel, a distribution's image and the network"]
fn x_fr21_the_tools_of_developers_make_their_links_in_a_folder_of_the_host() {
    let shell = shell("links");
    shell.has_a_user();
    let (folder, place) = shell.share("project");
    std::fs::write(folder.join("theirs.txt"), "the host's").unwrap();

    // Every form of a link: beside it, up and down, to a folder, to what is not there, out of the folder
    // and to a place that only the distribution has.
    there(
        &shell,
        &place,
        r#"mkdir -p a/b
ln -s theirs.txt beside; [ "$(cat beside)" = "the host's" ]
ln -s ../../theirs.txt a/b/up; [ "$(cat a/b/up)" = "the host's" ]
ln -s a/b folder; [ "$(cat folder/up)" = "the host's" ]
ln -s nothing broken; [ -L broken ]; if [ -e broken ]; then exit 1; fi
ln -s /etc/hostname own; cmp own /etc/hostname
ln -s ../.. out; [ "$(realpath out)" = "$(realpath ../..)" ]
[ "$(readlink folder own | xargs)" = "a/b /etc/hostname" ]
[ "$(find . -type l | wc -l)" = 6 ]
[ "$(stat --format=%s broken)" = 7 ]
touch --no-dereference --date=@1000000000 broken
[ "$(stat --format=%Y broken)" = 1000000000 ]
mv --no-target-directory beside folder; [ "$(readlink folder)" = theirs.txt ]
rm folder broken own out a/b/up; [ "$(ls a/b | wc -l)" = 0 ]
[ "$(cat theirs.txt)" = "the host's" ]"#,
    );
    // A file has several names, and what is said of it is said of them all, also once the kernel read it
    // from the disk again.
    there(
        &shell,
        &place,
        r#"echo one > first; ln first second; ln second a/third
[ "$(stat --format=%h first)" = 3 ]
[ "$(stat --format=%i first)" = "$(stat --format=%i a/third)" ]
chmod 640 second; echo two >> a/third"#,
    );
    shell.script_as_root("sync; echo 2 > /proc/sys/vm/drop_caches");
    there(
        &shell,
        &place,
        r#"[ "$(stat --format=%a first a/third | xargs)" = "640 640" ]
[ "$(cat first | xargs)" = "one two" ]
rm first; [ "$(stat --format=%h second)" = 2 ]
if ln theirs.txt /tmp/other 2> why; then exit 1; fi; grep -i cross-device why"#,
    );
    assert_eq!(
        std::fs::read_to_string(folder.join("second")).unwrap(),
        "one\ntwo\n"
    );
    // Names that Windows has not.
    there(
        &shell,
        &place,
        r#"mkdir names; cd names; for name in aux.c a:b 'what?' 'dot.'; do echo "$name" > "$name"; done
[ "$(ls | wc -l)" = 4 ]; [ "$(cat a:b)" = a:b ]; [ "$(cat aux.c)" = aux.c ]; cd ..; rm -r names"#,
    );
    there(
        &shell,
        &place,
        r#"git init --quiet repository; cd repository
[ "$(git config core.symlinks || echo true)" = true ]
git config user.name ana; git config user.email ana@example.invalid
echo text > file; ln -s file link; ln -s missing broken
git add .; git commit --quiet --message links
git ls-files --stage | grep -c ^120000 | grep -x 2
cd ..; git clone --quiet repository clone; cd clone
[ "$(readlink link broken | xargs)" = "file missing" ]; [ -z "$(git status --porcelain)" ]"#,
    );
    there(
        &shell,
        &place,
        r#"python3 -m venv --without-pip venv; . venv/bin/activate
[ "$(python -c 'import sys; print(sys.prefix != sys.base_prefix)')" = True ]"#,
    );
    let processor = if cfg!(target_arch = "aarch64") {
        "arm64"
    } else {
        "x64"
    };
    there(
        &shell,
        &place,
        &format!(
            r#"name=node-{NODE}-linux-{processor}
curl --fail --silent --show-error --retry 3 --output /tmp/node.tar.xz "https://nodejs.org/dist/{NODE}/$name.tar.xz"
tar --extract --file /tmp/node.tar.xz
[ "$(readlink "$name/bin/npm")" = ../lib/node_modules/npm/bin/npm-cli.js ]
export PATH="$PWD/$name/bin:$PATH" npm_config_update_notifier=false CI=1
mkdir with-npm with-pnpm
cd with-npm; echo '{{}}' > package.json; npm install --no-audit --no-fund semver@7.6.3
[ -L node_modules/.bin/semver ]; [ "$(node_modules/.bin/semver 1.2.3)" = 1.2.3 ]; cd ..
cd with-pnpm; echo '{{}}' > package.json; npx --yes pnpm@9.15.0 add semver@7.6.3
[ -L node_modules/semver ]; [ "$(node_modules/.bin/semver 1.2.3)" = 1.2.3 ]"#
        ),
    );
    let owner = shell.must(&["stat", "--format=%U", &format!("{place}/venv/bin/python3")]);
    assert_eq!(owner.trim(), USER);

    // The host takes all of it away as any other folder.
    for entry in std::fs::read_dir(&folder).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() && !path.is_symlink() {
            std::fs::remove_dir_all(&path).unwrap();
        } else {
            std::fs::remove_file(&path).unwrap();
        }
    }
}

#[cfg(windows)]
#[link(name = "ntdll")]
extern "system" {
    fn NtSetEaFile(
        file: *mut std::ffi::c_void,
        status: *mut [usize; 2],
        attributes: *const u32,
        length: u32,
    ) -> i32;
}

/// Writes beside `path` that its mode is `mode`, as WSL does with its option `metadata`.
#[cfg(windows)]
fn as_wsl(path: &std::path::Path, mode: u32) {
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::AsRawHandle;
    /// The right to write a file's extended attributes, and to wait for that.
    const WRITE_EA: u32 = 0x10 | 0x10_0000;
    let mut file = std::fs::OpenOptions::new();
    let file = file.access_mode(WRITE_EA).open(path).unwrap();
    // No other one follows, no flags, the lengths of the name and the value, then both.
    let name = b"$LXMOD";
    let mut bytes = vec![0, 0, 0, 0, 0, name.len() as u8, 4, 0];
    bytes.extend(name);
    bytes.push(0);
    bytes.extend(mode.to_le_bytes());
    let length = bytes.len() as u32;
    bytes.resize(bytes.len().next_multiple_of(4), 0);
    let words: Vec<u32> = (bytes.chunks_exact(4))
        .map(|word| u32::from_ne_bytes(word.try_into().unwrap()))
        .collect();
    // SAFETY: an open file, and as many bytes as are said, which begin at a multiple of 4.
    let done = unsafe { NtSetEaFile(file.as_raw_handle(), &mut [0; 2], words.as_ptr(), length) };
    assert!(done >= 0, "{done:#x}");
}

/// A mode that WSL wrote is the file's until the distribution says another, which stays then.
#[cfg(windows)]
#[test]
#[ignore = "needs DSL's kernel and a distribution's image"]
fn x_fr21_a_mode_that_wsl_wrote_is_the_files_until_the_guest_says_another() {
    let shell = shell("wsl-modes");
    shell.has_a_user();
    let (folder, place) = shell.share("from-wsl");
    for name in ["plain", "secret", "changed", "owned"] {
        std::fs::write(folder.join(name), name).unwrap();
    }
    for name in ["secret", "changed", "owned"] {
        as_wsl(&folder.join(name), 0o100_600);
    }
    let said = |names: &str| {
        let line = format!("cd '{place}' && stat --format='%a %U' {names}");
        let done = shell.feed_as(&["-u", "root", "--cd", "~"], &["sh"], &line);
        assert!(done.status.success(), "{names}");
        String::from_utf8(done.stdout).unwrap()
    };
    assert_eq!(said("plain secret"), format!("755 {USER}\n600 {USER}\n"));
    // To give it to somebody leaves the mode that it had.
    shell.script_as_root(&format!(
        "cd '{place}'; chmod 640 changed; chown daemon owned"
    ));
    assert_eq!(said("changed owned"), format!("640 {USER}\n600 daemon\n"));
    // What WSL writes later is not heard for a file that the distribution has a record of.
    for name in ["secret", "changed"] {
        as_wsl(&folder.join(name), 0o100_444);
    }
    assert_eq!(said("secret changed"), format!("444 {USER}\n640 {USER}\n"));
}
