//! What a distribution's own settings are as it starts: what its `/etc/wsl.conf` says, and the
//! files and units by which the settings hold in it.
//!
//! The file is the guest's. Nothing it says keeps a distribution from starting: what DSL does not
//! have, or cannot take, is named in the log and left out.

use std::fs;
use std::io::{self, Write};
use std::os::unix::fs::{symlink, FileTypeExt, OpenOptionsExt};
use std::path::Path;

use dsl_base_protocol::settings::{self as rules, FILE, MOST};
use dsl_base_protocol::types::Settings;
use dsl_integration::root::{path_of, Root};
use dsl_integration::tree::Tree;

use crate::services::Layers;
use crate::units::{Addition, Entry, Scope};

/// The most lines of the log that one file has.
const LINES: usize = 20;

/// The file by which DSL's programs in a distribution know which one it is.
const ID: &str = "/run/dsl/id";

/// The command that runs once the distribution is up.
const BOOT: &str = "/run/dsl/boot";

const BOOT_PATH: &str = "\
[Unit]
Description=Waits until the distribution is up
[Path]
PathExists=/run/dsl/up
";

/// It stays active once its command ended, so the command runs once.
const BOOT_SERVICE: &str = "\
[Unit]
Description=The command the user has run at each start
[Service]
ExecStart=-/bin/sh /run/dsl/boot
RemainAfterExit=yes
";

/// The names of the distribution's DNS servers, which DSL writes.
const RESOLV: &str = "/run/systemd/resolve/";
const RESOLV_FILES: [&str; 2] = [
    "/run/systemd/resolve/stub-resolv.conf",
    "/run/systemd/resolve/resolv.conf",
];

/// Where a distribution has the rules of the time zones.
const ZONES: &str = "/usr/share/zoneinfo";

/// What the distribution `id` says of its settings itself.
pub fn read(id: &str, layers: Layers) -> Settings {
    let (settings, wrong) = match text(layers) {
        Ok(None) => return Settings::default(),
        Ok(Some(text)) => rules::read(&text),
        Err(why) => (Settings::default(), vec![why]),
    };
    for line in wrong.iter().take(LINES) {
        eprintln!("dsl-init: {FILE} of {id}: {line}");
    }
    if wrong.len() > LINES {
        eprintln!("dsl-init: {FILE} of {id}: {} more", wrong.len() - LINES);
    }
    settings
}

/// The text of the file, the user's before the publisher's.
fn text(layers: Layers) -> Result<Option<String>, String> {
    let mut open = Vec::new();
    for layer in [layers.user, layers.image] {
        open.push(Root::open(layer).map_err(|why| format!("{}: {why}", layer.display()))?);
    }
    let layers: Vec<&Root> = open.iter().collect();
    for layer in &layers {
        let file = match layer.at(FILE, libc::O_PATH | libc::O_NOFOLLOW) {
            Ok(file) => file,
            Err(why) if why.kind() == std::io::ErrorKind::NotFound => continue,
            Err(why) => return Err(format!("it cannot be opened: {why}")),
        };
        let kind = file.metadata().map_err(|why| why.to_string())?.file_type();
        // How the overlay file system keeps that a file was deleted.
        if kind.is_char_device() {
            return Ok(None);
        }
        let read = if kind.is_symlink() {
            // It may lead to a file of the other's.
            layers.iter().find_map(|layer| layer.read(FILE, MOST))
        } else {
            layer.read(FILE, MOST)
        };
        let bytes = read.ok_or_else(|| format!("it is no file of at most {MOST} bytes"))?;
        return Ok(Some(String::from_utf8_lossy(&bytes).into_owned()));
    }
    Ok(None)
}

/// The word that has systemd take the distribution's name, whatever `/etc/hostname` says.
pub fn host_name_word(name: &str) -> String {
    format!("systemd.hostname={name}")
}

/// Writes the name `name` to `/etc/hostname` and `/etc/hosts` of the distribution `id`, whose files
/// are at `root`, and `/etc/resolv.conf`, over whatever is there, unless its settings leave the last
/// two to the user. That is as WSL does it at
/// each start. The host's own names need no line in `/etc/hosts`: the host answers what the
/// distribution asks its DNS server. One that cannot be written is said, and in nobody's way.
pub fn write_files(id: &str, root: &Path, settings: &Settings, name: &str) {
    let done = write_name(id, root, settings, name).and_then(|()| {
        if settings.resolv_conf == Some(false) {
            return Ok(());
        }
        let etc = Root::open(root)?.at("/etc", libc::O_PATH | libc::O_DIRECTORY)?;
        lead_to_resolv(&Path::new(&path_of(&etc)).join("resolv.conf"))
    });
    if let Err(why) = done {
        eprintln!("dsl-init: {id} has other names of hosts than it should: {why}");
    }
}

/// Has the files of the distribution `id` that say its name say `name`, also while it runs. `/etc/hostname`
/// is written where there is one: DSL's own is there in every distribution that nobody took it from.
pub fn write_name(id: &str, root: &Path, settings: &Settings, name: &str) -> io::Result<()> {
    // The path is that of the open folder, so it stays open.
    let etc = Root::open(root)?.at("/etc", libc::O_PATH | libc::O_DIRECTORY)?;
    let etc = path_of(&etc);
    let own = Path::new(&etc).join("hostname");
    if fs::symlink_metadata(&own).is_ok() {
        replace_file(&own, &format!("{name}\n"))?;
    }
    if settings.hosts_file != Some(false) {
        replace_file(&Path::new(&etc).join("hosts"), &hosts(id, name))?;
    }
    Ok(())
}

fn hosts(id: &str, name: &str) -> String {
    format!(
        "# DSL makes this file at each start. To keep one of your own, run on the host\n\
         # `dsl option {id} hosts-file off`, or have in {FILE}:\n\
         # [network]\n# generateHosts = false\n\
         127.0.0.1\tlocalhost\n127.0.1.1\t{name}\n\
         ::1\tip6-localhost ip6-loopback localhost\nff02::1\tip6-allnodes\n\
         ff02::2\tip6-allrouters\n"
    )
}

/// The name under which a file is made before it takes the place of another.
fn beside(path: &Path) -> std::path::PathBuf {
    path.with_extension("dsl-new")
}

/// Has the file at `path` hold `text`. A link there is replaced, not followed. One that is so
/// already is not written, which would cost the user's disk a copy at each start.
fn replace_file(path: &Path, text: &str) -> io::Result<()> {
    let is_file = fs::symlink_metadata(path).is_ok_and(|about| about.is_file());
    if is_file && fs::read(path).is_ok_and(|there| there == text.as_bytes()) {
        return Ok(());
    }
    let new = beside(path);
    remove(&new)?;
    fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o644)
        .open(&new)?
        .write_all(text.as_bytes())?;
    fs::rename(new, path)
}

/// Has the distribution `id`, whose files are at `root`, be in the host's time zone, of which `names` has every name, the
/// best one first. Its own rules say what the time is there: without those it stays as it is. That is as WSL does it, but
/// for `/etc/timezone`, which is written only where the distribution has one: Debian and Ubuntu remove it by now. As with
/// the names of hosts, one that cannot be is said, and in nobody's way.
pub fn follow_time_zone(id: &str, root: &Path, names: &[String]) {
    let done = Root::open(root).and_then(|tree| lead_to_zone(&tree, names));
    if let Err(why) = done {
        eprintln!("dsl-init: {id} is not in the host's time zone: {why}");
    }
}

/// Nothing of the rules is read here, only whether they are there: a system that comes in pieces has all names, and its
/// files later.
fn lead_to_zone(tree: &Root, names: &[String]) -> io::Result<()> {
    let is_there = |path: &str| tree.at(path, libc::O_PATH).is_ok();
    // The path is that of the open folder, so it stays open.
    let etc = tree.at("/etc", libc::O_PATH | libc::O_DIRECTORY)?;
    let etc = path_of(&etc);
    let link = Path::new(&etc).join("localtime");
    let known: Vec<&String> = (names.iter())
        .filter(|name| is_there(&format!("{ZONES}/{name}")))
        .collect();
    let name = match (known.first(), names.first()) {
        (Some(name), _) => *name,
        (None, None) => return Ok(()),
        // It has no rules at all. Once somebody installs them, the link leads there.
        (None, Some(name)) if !is_there(ZONES) && fs::symlink_metadata(&link).is_err() => name,
        (None, Some(name)) => {
            let why = format!("it has no rules for {name}. The package tzdata has them");
            return Err(io::Error::new(io::ErrorKind::NotFound, why));
        }
    };
    let leads = fs::read_link(&link).unwrap_or_default();
    let leads = leads.to_string_lossy();
    let leads = leads.trim_start_matches("../").trim_start_matches('/');
    let to = |name: &str| format!("{}/{name}", &ZONES[1..]);
    // Another name of the same time zone does as well.
    let name = match known.iter().find(|name| to(name) == leads) {
        Some(name) => name,
        None => {
            let new = beside(&link);
            remove(&new)?;
            symlink(format!("../{}", to(name)), &new)?;
            fs::rename(new, &link)?;
            name
        }
    };
    let text = Path::new(&etc).join("timezone");
    if fs::symlink_metadata(&text).is_ok() {
        replace_file(&text, &format!("{name}\n"))?;
    }
    Ok(())
}

/// Has `path` be a link to the file with the DNS servers that DSL makes, as the publisher's is.
fn lead_to_resolv(path: &Path) -> io::Result<()> {
    if fs::read_link(path).is_ok_and(|to| {
        let to = to.to_string_lossy();
        let to = to.trim_start_matches("../").trim_start_matches('/');
        RESOLV_FILES.iter().any(|file| file[1..] == *to)
    }) {
        return Ok(());
    }
    let new = beside(path);
    remove(&new)?;
    symlink(format!("..{}", RESOLV_FILES[0]), &new)?;
    fs::rename(new, path)
}

fn remove(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(why) if why.kind() != io::ErrorKind::NotFound => Err(why),
        _ => Ok(()),
    }
}

/// What DSL adds to the distribution `id` for its settings. A file of the user's own at one of
/// these places in `/etc` is seen before it.
pub fn additions(id: &str, settings: &Settings, name: &str) -> Vec<Addition> {
    let file = |path: &str, text: String| Addition::File {
        path: path.to_owned(),
        bytes: text.into_bytes(),
        mode: 0o644,
    };
    let mut additions = vec![
        file(ID, format!("{id}\n")),
        file("/etc/hostname", format!("{name}\n")),
    ];
    let command = settings.boot_command.as_deref().unwrap_or_default();
    if !command.is_empty() {
        additions.push(file(BOOT, format!("{command}\n")));
        additions.extend(
            [("path", BOOT_PATH, true), ("service", BOOT_SERVICE, false)].map(
                |(kind, text, started)| Addition::Unit {
                    scope: Scope::System,
                    name: format!("dsl-boot.{kind}"),
                    text: text.to_owned(),
                    started,
                },
            ),
        );
    }
    additions
}

/// Takes out of `entries` what the settings leave to the user.
pub fn leave_out(entries: &mut Vec<Entry>, settings: &Settings) {
    if settings.resolv_conf == Some(false) {
        entries
            .retain(|entry| !matches!(entry, Entry::File { path, .. } if path.starts_with(RESOLV)));
    }
    if settings.cuda_runtime == Some(false) {
        entries.retain(|entry| match entry {
            Entry::File { path, .. }
            | Entry::Link { path, .. }
            | Entry::Overlaid { path, .. }
            | Entry::OverlaidLink { path, .. } => !crate::cuda::is_instead(path),
            Entry::Mask { .. } | Entry::Hidden { .. } => true,
        });
        for entry in entries {
            if let Entry::File { path, text } = entry {
                crate::cuda::without_instead(path, text);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::units;
    use dsl_base_protocol::settings::host_name_of;
    use std::path::PathBuf;

    fn layers(name: &str) -> [PathBuf; 3] {
        let place = std::env::temp_dir().join(format!("dsl-own-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&place);
        let both = ["user", "image"].map(|layer| place.join(layer));
        for layer in &both {
            fs::create_dir_all(layer.join("etc")).unwrap();
        }
        let [user, image] = both;
        [place, user, image]
    }

    #[test]
    fn l_fr19_a_file_with_wrong_values_gives_the_others_and_is_never_in_the_way() {
        let [place, user, image] = layers("wrong");
        let read = || {
            read(
                "a",
                Layers {
                    user: &user,
                    image: &image,
                },
            )
        };
        assert_eq!(read(), Settings::default());
        fs::write(image.join("etc/wsl.conf"), "[user]\ndefault=image\n").unwrap();
        assert_eq!(read().default_user.as_deref(), Some("image"));
        let text = "[user]\ndefault=ana\n[network]\nhostname=a b\n[wsl2]\nmemory=4GB\n";
        fs::write(user.join("etc/wsl.conf"), text).unwrap();
        let settings = read();
        assert_eq!(settings.default_user.as_deref(), Some("ana"));
        assert_eq!(settings.host_name, None);
        fs::write(user.join("etc/wsl.conf"), vec![b'#'; MOST + 1]).unwrap();
        assert_eq!(read(), Settings::default());
        // Something else in its place, which nobody waits for.
        fs::remove_file(user.join("etc/wsl.conf")).unwrap();
        fs::create_dir(user.join("etc/wsl.conf")).unwrap();
        assert_eq!(read(), Settings::default());
        fs::remove_dir_all(place).unwrap();
    }

    fn entries(settings: &Settings) -> Vec<Entry> {
        let name = host_name_of("a-1.2", settings, None);
        let mut entries = units::entries(&[], &additions("a-1.2", settings, &name));
        leave_out(&mut entries, settings);
        entries
    }

    fn has(entries: &[Entry], wanted: &str) -> bool {
        entries.iter().any(|entry| match entry {
            Entry::File { path, .. } | Entry::Overlaid { path, .. } => path == wanted,
            _ => false,
        })
    }

    #[test]
    fn l_fr19_the_files_the_user_keeps_themselves_are_not_made() {
        let made = entries(&Settings::default());
        assert!(RESOLV_FILES.iter().all(|path| has(&made, path)));
        let off = Settings {
            hosts_file: Some(false),
            resolv_conf: Some(false),
            ..Settings::default()
        };
        let made = entries(&off);
        assert!(!RESOLV_FILES.iter().any(|path| has(&made, path)));
        assert!(!has(&made, BOOT));

        // What the user wrote in `/etc` stays, and nothing is made there.
        let [place, root, _] = layers("etc");
        let etc = root.join("etc");
        write_files("a", &root, &off, "pc");
        assert_eq!(fs::read_dir(&etc).unwrap().count(), 0);
        fs::write(etc.join("hosts"), "mine").unwrap();
        fs::write(etc.join("resolv.conf"), "mine").unwrap();
        write_files("a", &root, &off, "pc");
        for name in ["hosts", "resolv.conf"] {
            assert_eq!(fs::read_to_string(etc.join(name)).unwrap(), "mine");
        }
        fs::remove_dir_all(place).unwrap();
    }

    #[test]
    fn l_fr19_the_files_that_dsl_makes_take_the_place_of_the_users_at_each_start() {
        let [place, root, _] = layers("made");
        let etc = root.join("etc");
        let outside = place.join("outside");
        fs::write(&outside, "outside").unwrap();
        // A link leads this program nowhere.
        symlink(&outside, etc.join("hosts")).unwrap();
        fs::write(etc.join("resolv.conf"), "mine").unwrap();
        write_files("a-1.2", &root, &Settings::default(), "a-1-2");
        let hosts = || fs::read_to_string(etc.join("hosts")).unwrap();
        assert!(hosts().contains("127.0.1.1\ta-1-2\n"), "{}", hosts());
        assert_eq!(fs::read_to_string(&outside).unwrap(), "outside");
        let link = || fs::read_link(etc.join("resolv.conf")).unwrap();
        assert_eq!(link(), Path::new("../run/systemd/resolve/stub-resolv.conf"));

        // The publisher's own link does, and a file that is right is not written again.
        fs::remove_file(etc.join("resolv.conf")).unwrap();
        symlink("/run/systemd/resolve/resolv.conf", etc.join("resolv.conf")).unwrap();
        let number = |name: &str| {
            use std::os::unix::fs::MetadataExt;
            fs::symlink_metadata(etc.join(name)).unwrap().ino()
        };
        let before = number("hosts");
        write_files("a-1.2", &root, &Settings::default(), "a-1-2");
        assert_eq!(link(), Path::new("/run/systemd/resolve/resolv.conf"));
        assert_eq!(number("hosts"), before);
        fs::write(etc.join("hosts"), "mine").unwrap();
        write_files("a-1.2", &root, &Settings::default(), "a-1-2");
        assert!(hosts().starts_with("# DSL"));
        fs::remove_dir_all(place).unwrap();
    }

    fn zone(names: &[&str]) -> Vec<String> {
        names.iter().map(|name| (*name).to_owned()).collect()
    }

    #[test]
    fn l_fr1_a_distribution_is_in_the_hosts_time_zone() {
        let [place, root, _] = layers("zone");
        let etc = root.join("etc");
        let zones = root.join("usr/share/zoneinfo");
        for name in ["Asia/Seoul", "Asia/Calcutta", "Europe/Berlin"] {
            fs::create_dir_all(zones.join(name).parent().unwrap()).unwrap();
            fs::write(zones.join(name), "rules").unwrap();
        }
        let is = || fs::read_link(etc.join("localtime")).unwrap();
        symlink("/usr/share/zoneinfo/Etc/UTC", etc.join("localtime")).unwrap();
        follow_time_zone("a", &root, &zone(&["Asia/Seoul"]));
        assert_eq!(is(), Path::new("../usr/share/zoneinfo/Asia/Seoul"));
        // It has no such file, and gets none that others would have to keep right.
        assert!(!etc.join("timezone").exists());
        // An older one knows the time zone by the name from before.
        fs::write(etc.join("timezone"), "Etc/UTC\n").unwrap();
        follow_time_zone("a", &root, &zone(&["Asia/Kolkata", "Asia/Calcutta"]));
        assert_eq!(is(), Path::new("../usr/share/zoneinfo/Asia/Calcutta"));
        let text = || fs::read_to_string(etc.join("timezone")).unwrap();
        assert_eq!(text(), "Asia/Calcutta\n");
        // One that is right by its other name, or written another way, stays.
        fs::write(zones.join("Asia/Kolkata"), "rules").unwrap();
        fs::remove_file(etc.join("localtime")).unwrap();
        symlink("/usr/share/zoneinfo/Asia/Calcutta", etc.join("localtime")).unwrap();
        follow_time_zone("a", &root, &zone(&["Asia/Kolkata", "Asia/Calcutta"]));
        assert_eq!(is(), Path::new("/usr/share/zoneinfo/Asia/Calcutta"));
        // One that it does not know leaves what it has, and so does a host without a name for its own.
        for names in [zone(&["Asia/Nowhere"]), Vec::new()] {
            follow_time_zone("a", &root, &names);
            assert_eq!(is(), Path::new("/usr/share/zoneinfo/Asia/Calcutta"));
            assert_eq!(text(), "Asia/Calcutta\n");
        }
        fs::remove_dir_all(place).unwrap();
    }

    #[test]
    fn l_fr1_a_distribution_without_rules_of_time_zones_is_right_once_it_has_some() {
        let [place, root, _] = layers("no-zones");
        let link = root.join("etc/localtime");
        // A file that somebody put there by hand is all that it has, and stays.
        fs::write(&link, "rules").unwrap();
        follow_time_zone("a", &root, &zone(&["Asia/Seoul"]));
        assert_eq!(fs::read_to_string(&link).unwrap(), "rules");
        fs::remove_file(&link).unwrap();
        follow_time_zone("a", &root, &zone(&["Asia/Seoul"]));
        let leads = fs::read_link(&link).unwrap();
        assert_eq!(leads, Path::new("../usr/share/zoneinfo/Asia/Seoul"));
        fs::remove_dir_all(place).unwrap();
    }

    #[test]
    fn l_fr19_the_files_of_names_say_the_computers_name_also_after_it_changed() {
        let [place, root, _] = layers("named");
        let etc = root.join("etc");
        let text = |name: &str| fs::read_to_string(etc.join(name)).unwrap();
        // One of the user's from before is written over at a start, as WSL does it.
        fs::write(etc.join("hostname"), "before\n").unwrap();
        for name in ["ANA-PC", "other"] {
            write_name("a", &root, &Settings::default(), name).unwrap();
            assert_eq!(text("hostname"), format!("{name}\n"));
            assert!(text("hosts").contains(&format!("127.0.1.1\t{name}\n")));
        }
        fs::remove_dir_all(place).unwrap();
    }

    #[test]
    fn l_fr19_the_host_name_and_the_command_are_the_distributions() {
        let settings = Settings {
            host_name: Some("work".into()),
            boot_command: Some("echo $HOME > /tmp/it".into()),
            ..Settings::default()
        };
        assert_eq!(host_name_word("work"), "systemd.hostname=work");
        let made = entries(&settings);
        let name = made.iter().find_map(|entry| match entry {
            Entry::Overlaid { path, text, .. } if path == "/etc/hostname" => Some(text.as_slice()),
            _ => None,
        });
        assert_eq!(name, Some(b"work\n".as_slice()));
        let command = made.iter().find_map(|entry| match entry {
            Entry::File { path, text } if path == BOOT => Some(text.as_str()),
            _ => None,
        });
        assert_eq!(command, Some("echo $HOME > /tmp/it\n"));
        assert!(has(&made, "/run/systemd/system/dsl-boot.service"));
    }
}
