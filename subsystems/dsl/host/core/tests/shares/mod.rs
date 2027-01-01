//! What a distribution says of the files in a folder of the host, while programs of the host save them.

use std::path::Path;

use crate::{shell, USER};

/// Saves `from` as `to` as an editor of the host does: a new file with the same name takes the place of
/// the one that was there.
fn save(from: &Path, to: &Path) {
    let new = to.with_extension("being-saved");
    // Its bytes alone: whether the old one may be written is of no matter to an editor.
    std::fs::write(&new, std::fs::read(from).unwrap()).unwrap();
    std::fs::rename(&new, to).unwrap();
}

#[test]
#[ignore = "needs DSL's kernel and a distribution's image"]
fn x_fr21_a_file_that_the_host_saves_keeps_its_mode_and_gives_nobody_more_rights() {
    let shell = shell("shares");
    shell.has_a_user();
    let (folder, place) = shell.share("saved");
    let place = format!("'{place}'");
    let mode = |name: &str| {
        let line = format!("stat --format='%a %U' {place}/{name}");
        let said = shell.feed_as(&["-u", "root", "--cd", "~"], &["sh"], &line);
        assert!(said.status.success(), "{name}");
        String::from_utf8(said.stdout).unwrap().trim().to_owned()
    };
    let owner = mode("").split_once(' ').unwrap().1.to_owned();
    assert_ne!(owner, "daemon");

    // A program that was made one runs on after its text was saved on the host.
    shell.script_as_root(&format!(
        "set -e\ncd {place}\n\
         printf '#!/bin/sh\\necho before\\n' > tool\n\
         chmod 644 tool\nif ./tool; then exit 1; fi\nchmod +x tool\n[ \"$(./tool)\" = before ]"
    ));
    std::fs::write(folder.join("text"), "#!/bin/sh\necho after\n").unwrap();
    save(&folder.join("text"), &folder.join("tool"));
    shell.script(&format!("[ \"$({place}/tool)\" = after ]"));
    assert_eq!(mode("tool"), format!("755 {owner}"));

    // One that only its owner may read stays so when the host deletes it and makes it again. It is the
    // user's then whose folder it is, whoever had it before.
    shell.script_as_root(&format!(
        "set -e\ncd {place}\necho secret > kept\nchown daemon kept\nchmod 600 kept"
    ));
    assert_eq!(mode("kept"), "600 daemon");
    std::fs::remove_file(folder.join("kept")).unwrap();
    std::fs::write(folder.join("kept"), "again\n").unwrap();
    assert_eq!(mode("kept"), format!("600 {owner}"));

    // A program that root wants to run as root runs as whoever starts it, before the host puts another
    // one in its place and after that.
    shell.script_as_root(&format!(
        "set -e\ncd {place}\ncp /usr/bin/id mine\ncp /usr/bin/id other\n\
         chown root mine\nchmod 4755 mine || true"
    ));
    let runs_as = || shell.script(&format!("[ \"$({place}/mine -un)\" = {USER} ]"));
    runs_as();
    save(&folder.join("other"), &folder.join("mine"));
    runs_as();
    assert_eq!(mode("mine"), format!("755 {owner}"));
}
