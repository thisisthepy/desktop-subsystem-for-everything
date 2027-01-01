//! Which services the user turned on, as opposed to those the distribution's image came with.
//!
//! A unit is turned on by a link to it in the folder of what a target starts
//! (`multi-user.target.wants`), whether `systemctl enable` makes the link or a package that is
//! installed. The image's links are on the publisher's disk, which nobody writes, and all that was
//! made since is on the user's disk. So the disk a link is on says whose it is, and nothing has to
//! be recorded.
//!
//! The image's links to what a computer starts are hidden from the distribution. What they name is
//! off in DSL, `systemctl` says so, and one that the user turns on gets a link as any other does:
//! `systemctl enable` makes none where there is one. A package that is updated turns nothing on
//! that is off.
//!
//! Something else than being turned on for a start can start a few of the image's units too
//! ([`KEPT_DOWN`]): what DSL starts itself, a device, or any program that looks for the service on
//! D-Bus. Each of these ways is closed by itself, and only until the user turns the unit on. The
//! unit is never masked, so `systemctl enable` and `systemctl start` have it as on any computer.
//!
//! systemd's own rules hold for the rest: what a service needs comes with it, a masked one does
//! not start, and one that was turned off has no link.

use std::collections::BTreeSet;
use std::fs;
use std::os::unix::fs::FileTypeExt;
use std::path::{Path, PathBuf};

use crate::units::{Addition, Entry, Scope, HOST_IDLE_JOBS};

/// Where a unit can be turned on, the user's own place first.
const FOLDERS: [&str; 3] = [
    "etc/systemd/system",
    "usr/local/lib/systemd/system",
    "usr/lib/systemd/system",
];

/// The targets a computer reaches as it starts, which DSL does not start: its services would come
/// with them. What is turned on for another target or unit starts with that, by systemd.
const STARTS: [&str; 10] = dsl_integration::units::OF_A_COMPUTER;

/// The targets DSL starts too, before a distribution is up. A service the user turned on for one
/// of them would hold up everything if it did not come up, so it starts with the others.
const EARLY: [&str; 3] = ["sysinit.target", "local-fs.target", "swap.target"];

const KINDS: [&str; 2] = ["wants", "requires"];

/// The units that something would start though the user did not turn them on, and that DSL leaves
/// down until then: the host does what they do, or they wait for what never comes.
const KEPT_DOWN: [(Scope, &[&str]); 2] = [
    (
        Scope::System,
        &[
            // `sysinit.target` starts these, and DSL starts that. Names are the host's to find, and
            // so is the time.
            "systemd-resolved.service",
            "systemd-timesyncd.service",
            // Disks to put together, which the host keeps.
            "multipathd.service",
            "lvm2-monitor.service",
            "iscsid.service",
            "open-iscsi.service",
            // The files a computer shuts down from, which systemd uses only outside a container.
            "finalrd.service",
            // The picture that a computer shows on its screen as it starts.
            "plymouth-start.service",
            "plymouth-read-write.service",
            "plymouth-quit.service",
            "plymouth-quit-wait.service",
            // Consoles nobody types on: `dsl shell` opens its own terminal.
            "console-setup.service",
            "keyboard-setup.service",
            "setvtrgb.service",
            // Whatever comes after the network starts these, and with them who sets up a card.
            "systemd-networkd-wait-online.service",
            "NetworkManager-wait-online.service",
            // Programs look for these on D-Bus, many as they open a file: networks, disks, users,
            // colours and power, all of which are the host's.
            "systemd-networkd.service",
            "NetworkManager.service",
            "NetworkManager-dispatcher.service",
            "ModemManager.service",
            "wpa_supplicant.service",
            "udisks2.service",
            "accounts-daemon.service",
            "colord.service",
            "power-profiles-daemon.service",
            "upower.service",
            "thermald.service",
            // A device starts it too.
            "bluetooth.service",
            // Homes that systemd encrypts, for which every login asks, and who ends programs for their
            // memory, which is the host's.
            "systemd-homed.service",
            "systemd-homed-activate.service",
            "systemd-oomd.service",
            // A server on a port, which the user has to ask for.
            "avahi-daemon.service",
            // A guard of the USB ports, and a switch between two graphics cards.
            "usbguard.service",
            "usbguard-dbus.service",
            "switcheroo-control.service",
            // They wait for a computer's own disks: to take them apart, and to turn the computer off once
            // the one it started from is pulled out.
            "blk-availability.service",
            "emerg-shutdown.service",
            // What a system does only while it runs from its installer's medium.
            "live-hardener.service",
            "live-mode-apparmor.service",
            // The files of a kernel that is not used, and the power of a virtual machine.
            "remove-system-map.service",
            "suppress-power-management-in-vms.service",
            // A door to root's work for each user that logs in.
            "leapctl@.service",
        ],
    ),
    (
        Scope::User,
        &[
            // Indexers, which read every file of the user's once a file manager is opened.
            "tracker-miner-fs-3.service",
            "tracker-extract-3.service",
            "tracker-miner-rss-3.service",
            "localsearch-3.service",
            "localsearch-control-3.service",
            "kde-baloo.service",
            // The servers of a desktop's calendar and contacts.
            "evolution-source-registry.service",
            "evolution-calendar-factory.service",
            "evolution-addressbook-factory.service",
            // It waits for a telephone.
            "zorin-connect.service",
            // They wait for USB and Bluetooth devices and for the power button, all of which are the host's.
            "usbguard-notifier.service",
            "mpris-proxy.service",
            "wildos-shutdown-guard.service",
        ],
    ),
];

/// Programs that systemd runs before it knows its units, to make more of them, and waits for. These make
/// units for what a computer has and DSL has not, or for a target that DSL does not start ([`STARTS`]), so
/// whatever they find changes nothing here. One is a script that runs many programs of its own.
const GENERATORS_LEFT_OUT: [&str; 10] = [
    // Which cloud this computer is rented from, for services of `multi-user.target`.
    "cloud-init-generator",
    // A virtual machine's guard, a repair from the boot menu, and an update that a restart waits for.
    "open-vm-tools-apparmor-generator",
    "friendly-recovery",
    "systemd-system-update-generator",
    // Consoles nobody types on.
    "systemd-getty-generator",
    // Disks and memory of a computer: partitions to mount and to put together, a picture of the memory to
    // go on from, memory that is packed, and room for a copy of a kernel that crashed.
    "systemd-gpt-auto-generator",
    "lvm2-activation-generator",
    "systemd-hibernate-resume-generator",
    "zram-generator",
    "kdump-dependency-generator.sh",
];

/// What a generator reads, without which it makes nothing.
struct Input {
    generator: &'static str,
    /// Tables of which each line is an entry.
    tables: &'static [&'static str],
    /// Files that are enough by being there.
    files: &'static [&'static str],
    /// How the words begin that it knows of those that the kernel or systemd was started with. `rd.` may
    /// come before each.
    words: &'static [&'static str],
}

/// Generators that systemd passes over in a start while the distribution has nothing for them. What each reads
/// is looked at anew at every start, and from the time that the distribution is up they are there for
/// `systemctl daemon-reload` as on any computer ([`generators_again`]).
const GENERATORS_WITH_INPUT: [Input; 6] = [
    Input {
        generator: "systemd-cryptsetup-generator",
        tables: &["etc/crypttab"],
        files: &[],
        words: &["luks"],
    },
    Input {
        generator: "systemd-integritysetup-generator",
        tables: &["etc/integritytab"],
        files: &[],
        words: &[],
    },
    Input {
        generator: "systemd-veritysetup-generator",
        tables: &["etc/veritytab"],
        files: &[],
        words: &["systemd.verity", "veritytab", "roothash", "usrhash"],
    },
    Input {
        generator: "systemd-rc-local-generator",
        tables: &[],
        files: &["etc/rc.local", "etc/rc.d/rc.local"],
        words: &[],
    },
    Input {
        generator: "systemd-debug-generator",
        tables: &[],
        files: &[],
        words: &[
            "systemd.mask",
            "systemd.wants",
            "systemd.debug_shell",
            "systemd.default_debug_tty",
            "systemd.break",
            // A unit may be in what this hands to systemd.
            "systemd.set_credential",
            "systemd.import_credentials",
        ],
    },
    Input {
        generator: "systemd-run-generator",
        tables: &[],
        files: &[],
        words: &["systemd.run"],
    },
];

/// Records of the computer's starts, which `last` and `who -b` show. systemd starts this before anything else and
/// waits for it, though nothing else needs it. The time it writes is that of the start, whenever it runs.
const RECORD: &str = "systemd-update-utmp.service";

/// Lets users other than root log in, by deleting a file ([`let_users_in`]), and keeps them out again as the
/// distribution ends.
const USER_SESSIONS: &str = "systemd-user-sessions.service";

/// Gives the file systems that are there from the start the options of `/etc/fstab`.
const REMOUNT: &str = "systemd-remount-fs.service";

/// Has the journal go on to the disk, once that is there.
const FLUSH: &str = "systemd-journal-flush.service";

/// Tells the kernel of the formats of programs that a distribution has interpreters for ([`crate::formats`]).
pub const FORMATS: &str = "systemd-binfmt.service";

/// File systems of the kernel's that systemd starts a program each to mount.
pub const OF_THE_KERNEL: [KernelFiles; 5] = [
    KernelFiles::new("dev-mqueue.mount", "dev/mqueue", "mqueue"),
    KernelFiles::new("sys-kernel-tracing.mount", "sys/kernel/tracing", "tracefs"),
    KernelFiles::new("sys-kernel-config.mount", "sys/kernel/config", "configfs"),
    KernelFiles::new(
        "sys-fs-fuse-connections.mount",
        "sys/fs/fuse/connections",
        "fusectl",
    ),
    KernelFiles::new(FORMATS_MOUNT, "proc/sys/fs/binfmt_misc", "binfmt_misc"),
];

/// Waits for somebody to look for the kernel's formats, and has them mounted then. It would fail where they are
/// mounted already.
pub const FORMATS_MOUNT: &str = "proc-sys-fs-binfmt_misc.automount";

/// A file system of the kernel's, with the options that `unit` has too.
#[derive(Clone, Copy)]
pub struct KernelFiles {
    pub unit: &'static str,
    pub place: &'static str,
    pub kind: &'static str,
}

impl KernelFiles {
    const fn new(unit: &'static str, place: &'static str, kind: &'static str) -> KernelFiles {
        KernelFiles { unit, place, kind }
    }
}

/// What gives the devices in `/dev` their owners and modes ([`crate::devices`]).
const OF_DEVICES: [&str; 2] = [
    "systemd-tmpfiles-setup-dev-early.service",
    "systemd-tmpfiles-setup-dev.service",
];

/// The unit that a display manager is turned on as, in place of a link in a target's folder:
/// `graphical.target` names it.
const DISPLAY_MANAGER: &str = "display-manager.service";

/// The user's changes to a distribution, and the publisher's files.
#[derive(Clone, Copy)]
pub struct Layers<'a> {
    pub user: &'a Path,
    pub image: &'a Path,
}

impl Layers<'_> {
    /// Whether a link of the user's turns on `unit`, for whatever it is to start with.
    fn asked_for(&self, scope: Scope, unit: &str) -> bool {
        let mut places = vec![self.user.join("etc").join(folder_of(scope))];
        if scope == Scope::User {
            let homes = fs::read_dir(self.user.join("home")).into_iter().flatten();
            let homes = homes.flatten().map(|home| home.path());
            let homes = homes.chain([self.user.join("root")]);
            places.extend(homes.map(|home| home.join(".config/systemd/user")));
        }
        let asks = |place: &PathBuf| {
            let mut wanted = wanted_folders(place).into_iter();
            wanted.any(|wanted| place.join(wanted).join(unit).is_symlink())
        };
        places.iter().any(asks)
    }

    /// Whether the distribution has `unit` as its publisher made it, started by `sysinit.target`. One that the
    /// user changed, in part or as a whole, is left as it is.
    pub fn has_plain(&self, unit: &str) -> bool {
        self.is_unchanged(unit, EARLY[0])
            && self.has(&format!(
                "usr/lib/systemd/system/sysinit.target.wants/{unit}"
            ))
    }

    /// Whether the user left `unit` as it is, and has not turned it on for `target` themselves.
    fn is_unchanged(&self, unit: &str, target: &str) -> bool {
        let own = [
            "etc/systemd/system",
            "etc/systemd/system.control",
            "usr/local/lib/systemd/system",
        ];
        let changed = own.iter().any(|folder| {
            let mut wanted = KINDS
                .iter()
                .map(|kind| format!("{folder}/{target}.{kind}/{unit}"));
            self.has(&format!("{folder}/{unit}"))
                || self.has(&format!("{folder}/{unit}.d"))
                || wanted.any(|link| self.has(&link))
        });
        !changed
    }

    /// Whether a line of the table `path` is an entry, or may be one.
    fn has_entry(&self, path: &str) -> bool {
        self.text(path).is_none_or(|text| {
            let mut lines = text.lines().map(str::trim);
            lines.any(|line| !line.is_empty() && !line.starts_with('#'))
        })
    }

    /// The names of what is in `folder`, of either layer.
    fn names(&self, folder: &str) -> Vec<String> {
        let layers = [self.user, self.image].into_iter();
        let files = layers.flat_map(|layer| fs::read_dir(layer.join(folder)).into_iter().flatten());
        let names = files.flatten().map(|file| file.file_name());
        names
            .map(|name| name.to_string_lossy().into_owned())
            .collect()
    }

    /// Whether somebody else than DSL may say where the journal is kept, which DSL has in memory. DSL's own file
    /// comes before `/etc/systemd/journald.conf`.
    fn places_the_journal(&self) -> bool {
        let says = |base: &&str| {
            let folder = format!("{base}/systemd/journald.conf.d");
            self.names(&folder).iter().any(|name| {
                let text = self.text(&format!("{folder}/{name}"));
                name == "dsl.conf" || text.is_none_or(|text| text.contains("Storage"))
            })
        };
        let is_told = |folder: &&str| {
            let names = self.names(folder);
            names.iter().any(|name| name.starts_with("journal."))
        };
        ["etc", "usr/local/lib", "usr/lib"].iter().any(says)
            || crate::devices::CREDENTIALS.iter().any(is_told)
    }

    /// The text of the file `path`, empty without one. `None` when it is not plain to see what a program finds
    /// there.
    fn text(&self, path: &str) -> Option<String> {
        if !self.has(path) {
            return Some(String::new());
        }
        let user = self.user.join(path);
        let layer = match fs::symlink_metadata(&user) {
            Ok(_) => user,
            Err(_) => self.image.join(path),
        };
        let is_file = fs::symlink_metadata(&layer).ok()?.is_file();
        is_file
            .then(|| fs::read(&layer).ok())
            .flatten()
            .map(|text| {
                // What is not text is no comment either.
                String::from_utf8_lossy(&text).into_owned()
            })
    }

    /// Whether the user has systemd give its generators variables, some of which name other files to read.
    fn sets_variables(&self) -> bool {
        let in_folder = |folder: &str| {
            let files = fs::read_dir(self.user.join(folder)).into_iter().flatten();
            files.flatten().map(|file| file.path())
        };
        let makes = |base: &&str| {
            let folder = format!("{base}/systemd/system-environment-generators");
            in_folder(&folder).next().is_some()
        };
        let mut files = vec![self.user.join("etc/systemd/system.conf")];
        for base in ["etc", "usr/local/lib"] {
            files.extend(in_folder(&format!("{base}/systemd/system.conf.d")));
        }
        ["etc", "usr/local/lib"].iter().any(makes)
            || files.iter().any(|file| {
                let text = fs::read(file).unwrap_or_default();
                String::from_utf8_lossy(&text).contains("SYSTEMD_")
            })
    }

    /// Whether the distribution has a file at `path`.
    fn has(&self, path: &str) -> bool {
        match fs::symlink_metadata(self.user.join(path)) {
            // How the overlay file system keeps that a file was deleted.
            Ok(about) => !about.file_type().is_char_device(),
            Err(_) => fs::symlink_metadata(self.image.join(path)).is_ok(),
        }
    }
}

/// The names of the units that the user turned on.
pub fn turned_on(layers: Layers) -> BTreeSet<String> {
    let mut units = BTreeSet::new();
    for folder in FOLDERS {
        for (target, kind) in pairs(&STARTS) {
            let wanted = format!("{folder}/{target}.{kind}");
            let own = links(&layers.user.join(&wanted))
                .into_iter()
                .filter(|name| {
                    // A package of the image's that was updated writes its own files anew.
                    folder == FOLDERS[0] || !layers.image.join(&wanted).join(name).is_symlink()
                });
            units.extend(own);
        }
    }
    units.extend(early(layers.user).into_iter().map(|(_, name)| name));
    units.extend(by_scripts(layers));
    let display = fs::read_link(layers.user.join(FOLDERS[0]).join(DISPLAY_MANAGER));
    if display.is_ok_and(|unit| unit != Path::new("/dev/null")) {
        units.insert(DISPLAY_MANAGER.to_owned());
    }
    // Who keeps a user's services without a session is systemd's keeper of logins, which starts
    // those users' as it starts itself.
    let lingering = fs::read_dir(layers.user.join("var/lib/systemd/linger"));
    if lingering.is_ok_and(|mut users| {
        users.any(|user| user.is_ok_and(|user| user.file_type().is_ok_and(|kind| kind.is_file())))
    }) {
        units.insert("systemd-logind.service".to_owned());
    }
    units.retain(|name| is_unit(name) && !is_jobs_timer(name));
    units
}

/// Whether `path`, from the distribution's root, is a link or a file by which something is turned on, and
/// `user`, the user's files, has it. Its publisher's own are none of the user's doing.
pub fn is_turned_on(user: &Path, path: &Path) -> bool {
    turns_on(path)
        && fs::symlink_metadata(user.join(path))
            .is_ok_and(|about| about.is_symlink() || about.is_file())
}

/// Whether a link or a file at `path` is of those that [`turned_on`] and [`Layers::asked_for`] look at.
pub fn turns_on(path: &Path) -> bool {
    let names: Option<Vec<&str>> = path.iter().map(|name| name.to_str()).collect();
    let is_wanted = |name: &str| {
        let kind = name.rsplit_once('.').map(|(_, kind)| kind);
        kind.is_some_and(|kind| KINDS.contains(&kind))
    };
    match names.as_deref() {
        Some(["etc", "systemd", "system", DISPLAY_MANAGER]) => true,
        Some(["var", "lib", "systemd", "linger", _]) => true,
        Some(["etc", level, script]) => {
            let number = level
                .strip_prefix("rc")
                .and_then(|it| it.strip_suffix(".d"));
            matches!(number, Some("2" | "3" | "4" | "5")) && script.starts_with('S')
        }
        Some([folder @ .., wanted, _]) if is_wanted(wanted) => {
            let folder = folder.join("/");
            let is_home = |home: &str| {
                home == "root"
                    || home
                        .strip_prefix("home/")
                        .is_some_and(|name| !name.contains('/'))
            };
            FOLDERS.contains(&folder.as_str())
                || folder == "etc/systemd/user"
                || folder
                    .strip_suffix("/.config/systemd/user")
                    .is_some_and(is_home)
        }
        _ => false,
    }
}

/// Keeps down what the image has turned on, and [`KEPT_DOWN`], until the user turns it on.
pub fn kept_down(layers: Layers) -> Vec<Entry> {
    let image = layers.image;
    let folder = FOLDERS[0];
    let mut hidden: BTreeSet<String> = BTreeSet::new();
    for (target, kind) in pairs(&STARTS) {
        let wanted = format!("{folder}/{target}.{kind}");
        // The timer of a job that waits for the host stays in sight: DSL starts no timer by it, and
        // it is what the user turns off.
        let names = links(&image.join(&wanted)).into_iter();
        let names = names.filter(|name| !is_jobs_timer(name));
        hidden.extend(names.map(|name| format!("{wanted}/{name}")));
    }
    let display = format!("{folder}/{DISPLAY_MANAGER}");
    if image.join(&display).is_symlink() {
        hidden.insert(display);
    }
    // `systemctl enable` makes the link by which D-Bus finds a service, too.
    for name in links(&image.join(folder)) {
        let unit = fs::read_link(image.join(folder).join(&name)).unwrap_or_default();
        let unit = unit.file_name().and_then(|unit| unit.to_str());
        if name.starts_with("dbus-") && unit.is_some_and(|unit| KEPT_DOWN[0].1.contains(&unit)) {
            hidden.insert(format!("{folder}/{name}"));
        }
    }
    let mut entries = Vec::new();
    for (scope, units) in KEPT_DOWN {
        let units_folder = folder_of(scope);
        for base in ["etc", "usr/lib"] {
            let place = format!("{base}/{units_folder}");
            for wanted in wanted_folders(&image.join(&place)) {
                for name in links(&image.join(&place).join(&wanted)) {
                    if !units.contains(&name.as_str()) {
                        continue;
                    }
                    let path = format!("{place}/{wanted}/{name}");
                    // Its package was updated, so the link is on the user's disk, but not theirs.
                    // This one is read before it, and after one that the user makes.
                    if base != "etc" && layers.user.join(&path).is_symlink() {
                        let path = format!("/run/{units_folder}/{wanted}/{name}");
                        entries.push(Entry::Mask { path });
                    } else {
                        hidden.insert(path);
                    }
                }
            }
        }
        entries.extend(not_called(layers, scope, units));
    }
    entries.extend(generators_left_out(layers));
    let hidden = hidden.into_iter().map(|path| Entry::Hidden {
        path: format!("/{path}"),
    });
    entries.extend(hidden);
    entries
}

/// Has systemd pass over [`GENERATORS_LEFT_OUT`].
fn generators_left_out(layers: Layers<'_>) -> impl Iterator<Item = Entry> + '_ {
    generators(layers, GENERATORS_LEFT_OUT.into_iter())
}

/// Has systemd pass over those of [`GENERATORS_WITH_INPUT`] that would make nothing in this start. `words` are
/// those that the kernel and systemd were started with.
pub fn generators_without_input(layers: Layers, words: &str) -> Vec<Entry> {
    if layers.sets_variables() {
        return Vec::new();
    }
    let is_said = |known: &&str| {
        words.split_whitespace().any(|word| {
            // It may be quoted, and has two ways to be written.
            let word = word.trim_matches(['"', '\'']).replace('-', "_");
            word.strip_prefix("rd.")
                .unwrap_or(&word)
                .starts_with(*known)
        })
    };
    let idle = GENERATORS_WITH_INPUT.iter().filter(|input| {
        !(input.tables.iter().any(|table| layers.has_entry(table))
            || input.files.iter().any(|file| layers.has(file))
            || input.words.iter().any(is_said))
    });
    generators(layers, idle.map(|input| input.generator)).collect()
}

/// Gives the distribution at `root`, which is up, the generators back that [`generators_without_input`] passed
/// over: systemd runs them again when it is told to read its units anew, and by then the user may have
/// written what they read.
pub fn generators_again(root: &Path) {
    for input in &GENERATORS_WITH_INPUT {
        let mask = format!("run/systemd/system-generators/{}", input.generator);
        let mask = root.join(mask);
        if fs::read_link(&mask).is_ok_and(|target| target == Path::new("/dev/null")) {
            if let Err(why) = fs::remove_file(&mask) {
                eprintln!("dsl-init: {} stays: {why}", mask.display());
            }
        }
    }
}

/// Has systemd pass over the generators `names`, as far as the distribution has them. One that the user put
/// in their own folder is theirs, and runs.
fn generators<'a>(
    layers: Layers<'a>,
    names: impl Iterator<Item = &'static str> + 'a,
) -> impl Iterator<Item = Entry> + 'a {
    let folder = |base: &str, name: &str| format!("{base}/systemd/system-generators/{name}");
    let names = names.filter(move |name| {
        layers.has(&folder("usr/lib", name))
            && !["etc", "usr/local/lib"]
                .iter()
                .any(|base| fs::symlink_metadata(layers.user.join(folder(base, name))).is_ok())
    });
    names.map(move |name| Entry::Mask {
        path: format!("/{}", folder("run", name)),
    })
}

/// What starts once the distribution is up, with what the user turned on, for nothing in the start needs it.
pub fn later(layers: Layers) -> Vec<&'static str> {
    let mut later = Vec::new();
    if layers.has_plain(RECORD) {
        later.push(RECORD);
    }
    if layers.has(&format!("usr/lib/systemd/system/{USER_SESSIONS}")) {
        later.push(USER_SESSIONS);
    }
    later
}

/// Lets the users of the distribution at `root`, which is up, log in: until [`USER_SESSIONS`] has run there is a file
/// that keeps them out. One whose user changed that unit does it by itself.
pub fn let_users_in(root: &Path) {
    let is_there = |path: String| fs::symlink_metadata(root.join(path)).is_ok();
    let own = ["etc/systemd/system", "usr/local/lib/systemd/system"];
    if own.iter().any(|folder| {
        let unit = format!("{folder}/{USER_SESSIONS}");
        is_there(format!("{unit}.d")) || is_there(unit)
    }) {
        return;
    }
    match fs::remove_file(root.join("run/nologin")) {
        Err(why) if why.kind() != std::io::ErrorKind::NotFound => {
            eprintln!("dsl-init: only root may log in for now: {why}");
        }
        _ => {}
    }
}

/// Has systemd pass over the units of a start that would do nothing in this one, after a look at what each reads.
pub fn without_work(layers: Layers) -> Vec<Entry> {
    let mut entries = Vec::new();
    // DSL's own table is in place of the publisher's, and has no entry.
    let has_table = fs::symlink_metadata(layers.user.join("etc/fstab")).is_ok();
    if layers.is_unchanged(REMOUNT, EARLY[1])
        && !(has_table && layers.has_entry("etc/fstab"))
        && !layers.sets_variables()
    {
        entries.push(Entry::Mask {
            path: format!("/run/systemd/system/{}.wants/{REMOUNT}", EARLY[1]),
        });
    }
    if layers.has_plain(FLUSH) && !layers.places_the_journal() {
        entries.extend(passed_over(&[FLUSH]));
        // What it leaves behind, by which the journal goes to the disk at once when the user chooses that.
        entries.push(Entry::File {
            path: "/run/systemd/journal/flushed".to_owned(),
            text: String::new(),
        });
    }
    entries
}

/// Those of [`OF_DEVICES`] that the distribution has.
pub fn of_devices(layers: Layers) -> Vec<&'static str> {
    let plain = OF_DEVICES.into_iter().filter(|unit| layers.has_plain(unit));
    plain.collect()
}

/// Has `sysinit.target` start none of `units`, which are there for whoever else asks for them.
pub fn passed_over(units: &[&str]) -> Vec<Entry> {
    let masks = units.iter().map(|unit| Entry::Mask {
        path: format!("/run/systemd/system/sysinit.target.wants/{unit}"),
    });
    masks.collect()
}

/// Has each of `units` come before what the user turned on, as it does on a computer: the record of a start is
/// in front of those of the logins that follow.
pub fn before(units: &[&str], turned_on: &BTreeSet<String>) -> Vec<Addition> {
    if turned_on.is_empty() {
        return Vec::new();
    }
    let names: String = turned_on
        .iter()
        .map(|name| format!("Before={name}\n"))
        .collect();
    let files = units.iter().map(|unit| Addition::File {
        path: format!("/run/systemd/system/{unit}.d/dsl.conf"),
        bytes: format!("[Unit]\n{names}").into_bytes(),
        mode: 0o644,
    });
    files.collect()
}

/// Leaves the settings of the kernel to the distribution that has it, for a desktop on the same kernel whose
/// publisher's files are at `image`: the kernel has one value of each for all, and some cannot be taken back
/// while it runs. Those that the image brings are not read, also after an update of their packages. What the
/// user writes to `/etc/sysctl.d` is, as on any computer.
pub fn kernel_settings(image: &Path) -> Vec<Entry> {
    let mut entries = Vec::new();
    for folder in ["usr/lib/sysctl.d", "usr/local/lib/sysctl.d", "etc/sysctl.d"] {
        let files = fs::read_dir(image.join(folder)).into_iter().flatten();
        let names = files.flatten().map(|file| file.file_name().into_string());
        let mut names: Vec<_> = names
            .flatten()
            .filter(|name| name.ends_with(".conf"))
            .collect();
        names.sort();
        entries.extend(names.into_iter().map(|name| match folder {
            "etc/sysctl.d" => Entry::Hidden {
                path: format!("/{folder}/{name}"),
            },
            // It is read in place of one of the same name in the packages' folders.
            _ => Entry::Mask {
                path: format!("/run/sysctl.d/{name}"),
            },
        }));
    }
    entries
}

/// Leaves out the links that an image made for WSL has its systemd make: they lead the sockets of the apps'
/// windows and sound to where WSL has them, over those that DSL has there. All else that these files say
/// holds. A file that the user writes to `/etc/tmpfiles.d` or in their home is read before both.
pub fn links_of_a_vm(image: &Path) -> Vec<Entry> {
    const PLACE: &str = "/mnt/wslg";
    /// More than any such file has.
    const MOST: u64 = 1 << 20;
    let mut entries = Vec::new();
    for (from, to) in [
        ("usr/lib/tmpfiles.d", "/run/tmpfiles.d"),
        (
            "usr/share/user-tmpfiles.d",
            "/usr/local/share/user-tmpfiles.d",
        ),
    ] {
        let files = fs::read_dir(image.join(from)).into_iter().flatten();
        let mut files: Vec<_> = files.flatten().collect();
        files.sort_by_key(fs::DirEntry::file_name);
        for file in files {
            let is_small = file.metadata().is_ok_and(|about| about.len() <= MOST);
            let Some(text) = is_small
                .then(|| fs::read_to_string(file.path()).ok())
                .flatten()
                .filter(|text| text.contains(PLACE))
            else {
                continue;
            };
            let Ok(name) = file.file_name().into_string() else {
                continue;
            };
            let rest = text.lines().filter(|line| !line.contains(PLACE));
            let text: String = rest.map(|line| format!("{line}\n")).collect();
            let path = format!("{to}/{name}");
            // systemd reads the folder of the first before the packages', and of the second as well.
            entries.push(match to.starts_with("/run/") {
                true => Entry::File { path, text },
                false => Entry::Overlaid {
                    path,
                    text: text.into(),
                    mode: 0o644,
                },
            });
        }
    }
    entries
}

/// Has D-Bus answer that there is none of the services in `units` that it would start by the
/// unit's own name, unless the user turned the unit on. One that runs is found as ever. D-Bus
/// reads this folder before the one packages write to, and takes the first file of a name.
fn not_called(layers: Layers, scope: Scope, units: &[&str]) -> Vec<Entry> {
    let folder = match scope {
        Scope::System => "share/dbus-1/system-services",
        Scope::User => "share/dbus-1/services",
    };
    let mut files = BTreeSet::new();
    let mut entries = Vec::new();
    for layer in [layers.user, layers.image] {
        let place = layer.join("usr").join(folder);
        for file in fs::read_dir(&place).into_iter().flatten().flatten() {
            let Ok(file) = file.file_name().into_string() else {
                continue;
            };
            // What the user's disk has of a name is what is there.
            if !files.insert(file.clone()) {
                continue;
            }
            let text = fs::read_to_string(place.join(&file)).unwrap_or_default();
            let value = |key: &str| {
                let mut lines = text.lines();
                lines.find_map(|line| line.trim().strip_prefix(key)?.strip_prefix('='))
            };
            let (Some(name), Some(unit)) = (value("Name"), value("SystemdService")) else {
                continue;
            };
            if units.contains(&unit) && !layers.asked_for(scope, unit) {
                let text = format!(
                    "# DSL keeps {unit} down until you turn it on with systemctl.\n\
                     [D-BUS Service]\n\
                     Name={name}\n\
                     Exec=/bin/false\n\
                     User=root\n\
                     SystemdService=dsl-kept-down.service\n"
                );
                entries.push(Entry::Overlaid {
                    path: format!("/usr/local/{folder}/{file}"),
                    text: text.into(),
                    mode: 0o644,
                });
            }
        }
    }
    entries
}

/// Has systemd leave out, of what it starts before the distribution is up, the services that the
/// user turned on. This folder comes before the user's, and an empty file in it stands for none.
pub fn moved(user: &Path) -> Vec<Entry> {
    let moved = early(user).into_iter().filter(|(_, name)| is_unit(name));
    moved
        .map(|(wanted, name)| Entry::Mask {
            path: format!("/run/systemd/system.control/{wanted}/{name}"),
        })
        .collect()
}

/// The services the user turned on for the targets of [`EARLY`], each with the folder of its link.
/// Other units stay there: a file system is mounted before anybody looks for its files.
fn early(user: &Path) -> Vec<(String, String)> {
    let wanted = pairs(&EARLY).map(|(target, kind)| format!("{target}.{kind}"));
    wanted
        .flat_map(|wanted| {
            let names = links(&user.join(FOLDERS[0]).join(&wanted)).into_iter();
            let names = names.filter(|name| name.ends_with(".service"));
            names.map(move |name| (wanted.clone(), name))
        })
        .collect()
}

/// The services that packages turned on the old way, by scripts in the folders of the run levels.
/// systemd makes a unit of a script only where there is none of its name.
fn by_scripts(layers: Layers) -> Vec<String> {
    let scripts = (2..=5).flat_map(|level| links(&layers.user.join(format!("etc/rc{level}.d"))));
    let names = scripts.filter_map(|script| {
        let name = script.strip_prefix('S')?;
        let name = name.trim_start_matches(|digit: char| digit.is_ascii_digit());
        let name = name.strip_suffix(".sh").unwrap_or(name);
        (!name.is_empty()).then(|| format!("{name}.service"))
    });
    names
        .filter(|name| {
            let mut places = FOLDERS.iter().map(|folder| format!("{folder}/{name}"));
            !places.any(|place| layers.has(&place))
        })
        .collect()
}

fn pairs<'a>(targets: &'a [&'a str]) -> impl Iterator<Item = (&'a str, &'a str)> {
    let pairs = targets
        .iter()
        .map(|target| KINDS.map(|kind| (*target, kind)));
    pairs.flatten()
}

/// Where the units of `scope` are, in each place that has units.
fn folder_of(scope: Scope) -> &'static str {
    match scope {
        Scope::System => "systemd/system",
        Scope::User => "systemd/user",
    }
}

/// The names of the folders in `place` that say what a unit starts.
fn wanted_folders(place: &Path) -> Vec<String> {
    let entries = fs::read_dir(place).into_iter().flatten().flatten();
    let names = entries.filter_map(|entry| entry.file_name().into_string().ok());
    let ends = |name: &String| {
        let kind = name.rsplit_once('.').map(|(_, kind)| kind);
        kind.is_some_and(|kind| KINDS.contains(&kind))
    };
    names.filter(ends).collect()
}

/// Whether `name` is the timer of a job that runs while the host is idle ([`HOST_IDLE_JOBS`]).
fn is_jobs_timer(name: &str) -> bool {
    let job = name.strip_suffix(".timer");
    job.is_some_and(|name| HOST_IDLE_JOBS.iter().any(|job| job.name == name))
}

/// The names of the links in `folder`.
fn links(folder: &Path) -> Vec<String> {
    let entries = fs::read_dir(folder).into_iter().flatten().flatten();
    entries
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_symlink()))
        .filter_map(|entry| entry.file_name().into_string().ok())
        .collect()
}

/// Whether systemd takes `name` for a unit's: it is written into a unit's text. One that lacks the
/// instance it is of cannot start.
fn is_unit(name: &str) -> bool {
    let is_allowed = |c: char| c.is_ascii_alphanumeric() || ":-_.\\@".contains(c);
    name.len() < 256
        && name.chars().all(is_allowed)
        && !name.contains("@.")
        && name
            .rsplit_once('.')
            .is_some_and(|(name, kind)| !name.is_empty() && !kind.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;
    use std::path::PathBuf;

    #[test]
    fn l_fr14_only_links_that_turn_something_on_are_made_the_users_again() {
        for path in [
            "etc/systemd/system/multi-user.target.wants/db.service",
            "etc/systemd/system/a.service.requires/b.service",
            "etc/systemd/user/default.target.wants/x.service",
            "home/lisa/.config/systemd/user/default.target.wants/x.service",
            "root/.config/systemd/user/default.target.wants/x.service",
            "etc/systemd/system/display-manager.service",
            "etc/rc2.d/S01old",
            "var/lib/systemd/linger/lisa",
        ] {
            assert!(turns_on(Path::new(path)), "{path}");
        }
        for path in [
            "/etc/systemd/system/multi-user.target.wants/db.service",
            "etc/systemd/system/../../shadow.wants/x",
            "etc/passwd",
            "etc/systemd/system/db.service",
            "etc/rc2.d/K01old",
            "home/a/b/.config/systemd/user/default.target.wants/x.service",
        ] {
            assert!(!turns_on(Path::new(path)), "{path}");
        }
    }

    /// The two disks of a distribution, by the links on each.
    struct Disks(PathBuf);

    impl Disks {
        fn new(name: &str, image: &[&str], user: &[&str]) -> Disks {
            let base = std::env::temp_dir().join(format!("dsl-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&base);
            for (disk, paths) in [("image", image), ("user", user)] {
                fs::create_dir_all(base.join(disk)).unwrap();
                for path in paths {
                    let place = base.join(disk).join(path);
                    fs::create_dir_all(place.parent().unwrap()).unwrap();
                    // Where it leads is not in the namespace that looks.
                    symlink("/usr/lib/systemd/system/nowhere", place).unwrap();
                }
            }
            Disks(base)
        }

        fn with<T>(&self, look: impl FnOnce(Layers) -> T) -> T {
            look(Layers {
                user: &self.0.join("user"),
                image: &self.0.join("image"),
            })
        }

        fn turned_on(&self) -> Vec<String> {
            self.with(turned_on).into_iter().collect()
        }

        /// What is hidden, and then what else is put there.
        fn kept_down(&self) -> (Vec<String>, Vec<Entry>) {
            let (mut hidden, mut others) = (Vec::new(), Vec::new());
            for entry in self.with(kept_down) {
                match entry {
                    Entry::Hidden { path } => hidden.push(path),
                    other => others.push(other),
                }
            }
            (hidden, others)
        }

        /// Makes `place` a link to `/usr/lib/systemd/system/{unit}`.
        fn link(&self, place: &str, unit: &str) {
            let place = self.0.join(place);
            fs::create_dir_all(place.parent().unwrap()).unwrap();
            symlink(format!("/usr/lib/systemd/system/{unit}"), place).unwrap();
        }

        /// Writes the file by which D-Bus starts `unit` for the name `name`.
        fn called(&self, place: &str, name: &str, unit: &str) {
            let folder = self.0.join(place);
            fs::create_dir_all(&folder).unwrap();
            let text =
                format!("[D-BUS Service]\nName={name}\nExec=/bin/false\nSystemdService={unit}\n");
            fs::write(folder.join(format!("{name}.service")), text).unwrap();
        }
    }

    impl Drop for Disks {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn l_fr3_only_what_was_turned_on_after_the_image_was_made_starts() {
        let disks = Disks::new(
            "turned-on",
            &[
                "etc/systemd/system/multi-user.target.wants/rsyslog.service",
                "etc/systemd/system/multi-user.target.wants/cron.service",
                "etc/systemd/system/timers.target.wants/man-db.timer",
                "usr/lib/systemd/system/multi-user.target.wants/getty.target",
            ],
            &[
                "etc/systemd/system/multi-user.target.wants/postgresql.service",
                // One of the image's, which the user turned on.
                "etc/systemd/system/multi-user.target.wants/cron.service",
                "etc/systemd/system/sockets.target.wants/ssh.socket",
                "etc/systemd/system/timers.target.wants/certbot.timer",
                // A job that waits for the host, which was off and is on again.
                "etc/systemd/system/timers.target.wants/man-db.timer",
                "etc/systemd/system/graphical.target.requires/tunnel@home.service",
                // Its package was updated, and one with a link of its own was installed.
                "usr/lib/systemd/system/multi-user.target.wants/getty.target",
                "usr/lib/systemd/system/multi-user.target.wants/added.service",
                // Not for a start of the computer.
                "etc/systemd/system/suspend.target.wants/before-sleep.service",
                "etc/systemd/system/multi-user.target.wants/not a unit.service",
                "etc/systemd/system/multi-user.target.wants/no-instance@.service",
            ],
        );
        assert_eq!(
            disks.turned_on(),
            [
                "added.service",
                "certbot.timer",
                "cron.service",
                "postgresql.service",
                "ssh.socket",
                "tunnel@home.service",
            ]
        );
    }

    #[test]
    fn l_fr3_what_the_image_turned_on_is_hidden_and_what_it_needs_early_is_not() {
        let disks = Disks::new(
            "kept-down",
            &[
                "etc/systemd/system/multi-user.target.wants/cron.service",
                "etc/systemd/system/sockets.target.wants/ssh.socket",
                "etc/systemd/system/sysinit.target.wants/apparmor.service",
                "etc/systemd/system/sysinit.target.wants/systemd-resolved.service",
                "etc/systemd/system/timers.target.wants/man-db.timer",
                "etc/systemd/system/network-online.target.wants/NetworkManager-wait-online.service",
                "etc/systemd/system/bluetooth.target.wants/bluetooth.service",
                "etc/systemd/user/default.target.wants/tracker-miner-fs-3.service",
                "etc/systemd/user/sockets.target.wants/gpg-agent.socket",
                "usr/lib/systemd/system/sysinit.target.wants/systemd-sysctl.service",
            ],
            &[],
        );
        disks.link(
            "image/etc/systemd/system/dbus-org.freedesktop.Avahi.service",
            "avahi-daemon.service",
        );
        disks.link("image/etc/systemd/system/syslog.service", "rsyslog.service");
        let (hidden, others) = disks.kept_down();
        assert_eq!(
            hidden,
            [
                "/etc/systemd/system/bluetooth.target.wants/bluetooth.service",
                "/etc/systemd/system/dbus-org.freedesktop.Avahi.service",
                "/etc/systemd/system/multi-user.target.wants/cron.service",
                "/etc/systemd/system/network-online.target.wants/NetworkManager-wait-online.service",
                "/etc/systemd/system/sockets.target.wants/ssh.socket",
                "/etc/systemd/system/sysinit.target.wants/systemd-resolved.service",
                "/etc/systemd/user/default.target.wants/tracker-miner-fs-3.service",
            ]
        );
        assert_eq!(others, []);
        assert!(disks.turned_on().is_empty());
    }

    #[test]
    fn l_fr3_systemd_waits_for_no_program_that_looks_for_what_dsl_has_not() {
        let has = |name: &str| format!("usr/lib/systemd/system-generators/{name}");
        let image = [
            "cloud-init-generator",
            "systemd-getty-generator",
            "netplan",
            "snapd-generator",
        ]
        .map(has);
        let image: Vec<&str> = image.iter().map(String::as_str).collect();
        // One of a package's that the user installed, and one that the user has their own of.
        let user = [
            has("zram-generator"),
            "etc/systemd/system-generators/systemd-getty-generator".to_owned(),
        ];
        let user: Vec<&str> = user.iter().map(String::as_str).collect();
        let disks = Disks::new("generators", &image, &user);
        let mask = |name: &str| Entry::Mask {
            path: format!("/run/systemd/system-generators/{name}"),
        };
        assert_eq!(
            disks.kept_down().1,
            [mask("cloud-init-generator"), mask("zram-generator")]
        );
    }

    /// Two generators of the publisher's that read a file, and one that reads words alone.
    const WITH_INPUT: [&str; 3] = [
        "usr/lib/systemd/system-generators/systemd-cryptsetup-generator",
        "usr/lib/systemd/system-generators/systemd-rc-local-generator",
        "usr/lib/systemd/system-generators/systemd-run-generator",
    ];

    /// The generators that are passed over when the kernel and systemd were started with `words`.
    fn without_input(disks: &Disks, words: &str) -> Vec<String> {
        let entries = disks.with(|layers| generators_without_input(layers, words));
        let names = entries.into_iter().map(|entry| match entry {
            Entry::Mask { path } => {
                let name = path.strip_prefix("/run/systemd/system-generators/systemd-");
                name.unwrap().trim_end_matches("-generator").to_owned()
            }
            other => panic!("{other:?}"),
        });
        names.collect()
    }

    #[test]
    fn l_fr3_a_generator_runs_again_at_the_start_after_the_user_wrote_what_it_reads() {
        let disks = Disks::new("input", &WITH_INPUT, &[]);
        let write = |layer: &str, path: &str, text: &str| {
            let place = disks.0.join(layer).join(path);
            fs::create_dir_all(place.parent().unwrap()).unwrap();
            fs::write(place, text).unwrap();
        };
        // The publisher's table says what its columns are, and nothing else.
        write(
            "image",
            "etc/crypttab",
            "# <target name>\t<source device>\n\n",
        );
        assert_eq!(without_input(&disks, ""), ["cryptsetup", "rc-local", "run"]);

        write(
            "user",
            "etc/crypttab",
            "# mine\nsecret /home/me/disk none\n",
        );
        assert_eq!(without_input(&disks, ""), ["rc-local", "run"]);
        write("user", "etc/rc.local", "#!/bin/sh\n");
        assert_eq!(without_input(&disks, ""), ["run"]);

        fs::remove_file(disks.0.join("user/etc/crypttab")).unwrap();
        fs::remove_file(disks.0.join("user/etc/rc.local")).unwrap();
        assert_eq!(without_input(&disks, ""), ["cryptsetup", "rc-local", "run"]);
        // Where a link leads is not looked at.
        symlink("/srv/crypttab", disks.0.join("user/etc/crypttab")).unwrap();
        assert_eq!(without_input(&disks, ""), ["rc-local", "run"]);
    }

    #[test]
    fn l_fr3_a_generator_runs_for_a_word_or_a_variable_that_it_reads() {
        let disks = Disks::new("words", &WITH_INPUT, &[]);
        for words in ["luks=no", "quiet rd.luks.name=a=b", "\"luks.key=a b\""] {
            assert_eq!(without_input(&disks, words), ["rc-local", "run"], "{words}");
        }
        for words in ["systemd.run=/bin/true", "systemd.run-success-action=none"] {
            assert_eq!(without_input(&disks, words), ["cryptsetup", "rc-local"]);
        }
        // DSL starts systemd with none of them.
        let own = crate::units::systemd_arguments(true).join(" ");
        assert_eq!(
            without_input(&disks, &own),
            ["cryptsetup", "rc-local", "run"]
        );
        let settings = disks.0.join("user/etc/systemd/system.conf.d");
        fs::create_dir_all(&settings).unwrap();
        let named = "[Manager]\nManagerEnvironment=SYSTEMD_CRYPTTAB=/srv/crypttab\n";
        fs::write(settings.join("mine.conf"), named).unwrap();
        assert!(without_input(&disks, "").is_empty());
    }

    #[test]
    fn l_fr3_a_distribution_that_is_up_has_its_generators_for_a_reload() {
        let disks = Disks::new("again", &[], &[]);
        let folder = disks.0.join("run/systemd/system-generators");
        fs::create_dir_all(&folder).unwrap();
        let masks = ["systemd-cryptsetup-generator", "systemd-getty-generator"];
        for name in masks {
            symlink("/dev/null", folder.join(name)).unwrap();
        }
        generators_again(&disks.0);
        // The other makes nothing in DSL, whatever the user writes.
        assert_eq!(
            masks.map(|name| folder.join(name).is_symlink()),
            [false, true]
        );
    }

    #[test]
    fn l_fr3_what_a_start_does_not_need_comes_once_the_distribution_is_up() {
        let wanted = format!("usr/lib/systemd/system/sysinit.target.wants/{RECORD}");
        let sessions = format!("usr/lib/systemd/system/{USER_SESSIONS}");
        let disks = Disks::new("record", &[&wanted, &sessions], &[]);
        assert_eq!(disks.with(later), [RECORD, USER_SESSIONS]);
        // It is not the user's doing.
        assert!(disks.turned_on().is_empty());
        assert!(before(&[RECORD], &BTreeSet::new()).is_empty());
        let turned_on = BTreeSet::from(["ssh.service".to_owned()]);
        let [Addition::File { path, bytes, .. }] = &before(&[RECORD], &turned_on)[..] else {
            panic!("another number of files");
        };
        assert_eq!(*path, format!("/run/systemd/system/{RECORD}.d/dsl.conf"));
        assert_eq!(bytes, b"[Unit]\nBefore=ssh.service\n");
        // A newer systemd writes no record.
        let disks = Disks::new("no-record", &[&sessions], &[]);
        assert_eq!(disks.with(later), [USER_SESSIONS]);
    }

    #[test]
    fn l_fr3_users_log_in_once_the_distribution_is_up_unless_its_user_has_another_rule() {
        let disks = Disks::new("nologin", &[], &[]);
        let file = disks.0.join("run/nologin");
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(&file, "System is booting up.").unwrap();
        let_users_in(&disks.0);
        assert!(!file.exists());
        // None is there where the publisher makes none.
        let_users_in(&disks.0);
        fs::write(&file, "").unwrap();
        disks.link(&format!("etc/systemd/system/{USER_SESSIONS}"), "nowhere");
        let_users_in(&disks.0);
        assert!(file.exists());
    }

    #[test]
    fn l_fr3_a_unit_without_work_is_passed_over_until_the_user_gives_it_some() {
        let flush = format!("usr/lib/systemd/system/sysinit.target.wants/{FLUSH}");
        let disks = Disks::new("work", &[&flush], &[]);
        let write = |layer: &str, path: &str, text: &str| {
            let place = disks.0.join(layer).join(path);
            fs::create_dir_all(place.parent().unwrap()).unwrap();
            fs::write(place, text).unwrap();
        };
        let passed = || {
            let entries = disks.with(without_work);
            let masks = entries.into_iter().filter_map(|entry| match entry {
                Entry::Mask { path } => path.rsplit('/').next().map(str::to_owned),
                _ => None,
            });
            masks.collect::<Vec<_>>()
        };
        // The publisher's table is of another computer's disks, and is not shown.
        write("image", "etc/fstab", "LABEL=root / ext4 defaults 0 1\n");
        let forwards = "[Journal]\nForwardToSyslog=yes\n";
        write(
            "image",
            "usr/lib/systemd/journald.conf.d/syslog.conf",
            forwards,
        );
        assert_eq!(passed(), [REMOUNT, FLUSH]);
        write("user", "etc/fstab", "# none yet\n");
        assert_eq!(passed(), [REMOUNT, FLUSH]);

        write("user", "etc/fstab", "none /tmp tmpfs size=1G 0 0\n");
        assert_eq!(passed(), [FLUSH]);
        let kept = "[Journal]\nStorage=persistent\n";
        write("user", "etc/systemd/journald.conf.d/mine.conf", kept);
        assert!(passed().is_empty());
        fs::remove_file(disks.0.join("user/etc/systemd/journald.conf.d/mine.conf")).unwrap();
        assert_eq!(passed(), [FLUSH]);
        write("user", "etc/credstore/journal.storage", "persistent");
        assert!(passed().is_empty());
    }

    #[test]
    fn l_fr3_a_unit_of_a_start_that_the_user_changed_starts_as_they_have_it() {
        let units =
            OF_DEVICES.map(|unit| format!("usr/lib/systemd/system/sysinit.target.wants/{unit}"));
        let units: Vec<&str> = units.iter().map(String::as_str).collect();
        assert_eq!(
            Disks::new("plain", &units, &[]).with(of_devices),
            OF_DEVICES
        );
        for own in [
            "etc/systemd/system/systemd-tmpfiles-setup-dev.service",
            "etc/systemd/system/systemd-tmpfiles-setup-dev.service.d/mine.conf",
            "usr/local/lib/systemd/system/systemd-tmpfiles-setup-dev.service",
        ] {
            let disks = Disks::new("changed", &units, &[own]);
            assert_eq!(disks.with(of_devices), OF_DEVICES[..1], "{own}");
        }
    }

    #[test]
    fn x_fr39_a_desktops_image_changes_no_setting_of_the_kernel_it_shares() {
        let disks = Disks::new(
            "kernel",
            &[
                "usr/lib/sysctl.d/990-security-misc.conf",
                "etc/sysctl.d/30-brave.conf",
                "etc/sysctl.d/README.sysctl",
            ],
            &["etc/sysctl.d/90-mine.conf"],
        );
        assert_eq!(
            kernel_settings(&disks.0.join("image")),
            [
                Entry::Mask {
                    path: "/run/sysctl.d/990-security-misc.conf".into()
                },
                Entry::Hidden {
                    path: "/etc/sysctl.d/30-brave.conf".into()
                },
            ]
        );
    }

    #[test]
    fn l_fr26_the_sockets_of_an_image_made_for_wsl_are_dsls() {
        let disks = Disks::new("windows", &[], &[]);
        let write = |path: &str, text: &str| {
            let path = disks.0.join("image").join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        };
        write(
            "usr/lib/tmpfiles.d/wsl-setup.conf",
            "L /tmp/.X11-unix - - - - /mnt/wslg/.X11-unix\nd /run/own\n",
        );
        write("usr/lib/tmpfiles.d/x11.conf", "D! /tmp/.X11-unix 1777\n");
        write(
            "usr/share/user-tmpfiles.d/wsl-setup.conf",
            "L+ /run/user/%U/wayland-0 - - - - /mnt/wslg/runtime-dir/wayland-0\n",
        );
        assert_eq!(
            links_of_a_vm(&disks.0.join("image")),
            [
                Entry::File {
                    path: "/run/tmpfiles.d/wsl-setup.conf".into(),
                    text: "d /run/own\n".into(),
                },
                Entry::Overlaid {
                    path: "/usr/local/share/user-tmpfiles.d/wsl-setup.conf".into(),
                    text: Vec::new(),
                    mode: 0o644,
                },
            ]
        );
    }

    #[test]
    fn x_fr39_what_waits_for_a_computers_own_disks_stays_down() {
        let early = "etc/systemd/system/sysinit.target.wants";
        let wild = [
            "blk-availability",
            "emerg-shutdown",
            "live-hardener",
            "live-mode-apparmor",
            "remove-system-map",
            "suppress-power-management-in-vms",
        ]
        .map(|unit| format!("{early}/{unit}.service"));
        let disks = Disks::new("wild", &wild.each_ref().map(String::as_str), &[]);
        let hidden = wild.map(|path| format!("/{path}"));
        assert_eq!(disks.kept_down(), (hidden.to_vec(), vec![]));
    }

    #[test]
    fn l_fr3_d_bus_starts_only_the_services_that_the_user_turned_on() {
        const SYSTEM: &str = "usr/share/dbus-1/system-services";
        const USER: &str = "usr/share/dbus-1/services";
        let disks = Disks::new("called", &[], &[]);
        let calls = [
            (SYSTEM, "org.freedesktop.UDisks2", "udisks2.service"),
            (SYSTEM, "org.freedesktop.PolicyKit1", "polkit.service"),
            (USER, "org.example.Files", "tracker-miner-fs-3.service"),
        ];
        for (folder, name, unit) in calls {
            disks.called(&format!("image/{folder}"), name, unit);
        }
        // A package was updated.
        let disk = "org.freedesktop.UDisks2";
        disks.called(&format!("user/{SYSTEM}"), disk, "udisks2.service");
        let stopped = || {
            let paths = disks.kept_down().1.into_iter().map(|entry| match entry {
                Entry::Overlaid { path, text, .. } => {
                    let text = String::from_utf8(text).unwrap();
                    assert!(text.contains("\nSystemdService=dsl-kept-down.service\n"));
                    path
                }
                other => panic!("{other:?}"),
            });
            paths.collect::<Vec<_>>()
        };
        let disk = "/usr/local/share/dbus-1/system-services/org.freedesktop.UDisks2.service";
        let files = "/usr/local/share/dbus-1/services/org.example.Files.service";
        assert_eq!(stopped(), [disk, files]);
        disks.link(
            "user/etc/systemd/system/graphical.target.wants/udisks2.service",
            "udisks2.service",
        );
        assert_eq!(stopped(), [files]);
        disks.link(
            "user/home/me/.config/systemd/user/default.target.wants/tracker-miner-fs-3.service",
            "tracker-miner-fs-3.service",
        );
        assert!(stopped().is_empty());
    }

    #[test]
    fn l_fr3_an_updated_package_does_not_turn_on_what_dsl_keeps_down() {
        let link = "usr/lib/systemd/user/default.target.wants/localsearch-3.service";
        let disks = Disks::new("updated", &[link], &[link]);
        let mask = Entry::Mask {
            path: "/run/systemd/user/default.target.wants/localsearch-3.service".into(),
        };
        assert_eq!(disks.kept_down(), (vec![], vec![mask]));
    }

    #[test]
    fn l_fr3_a_display_manager_starts_when_the_user_turned_it_on() {
        let place = "etc/systemd/system/display-manager.service";
        let disks = Disks::new("display", &[place], &[]);
        assert_eq!(disks.kept_down().0, [format!("/{place}")]);
        assert!(disks.turned_on().is_empty());
        disks.link(&format!("user/{place}"), "gdm.service");
        assert_eq!(disks.turned_on(), ["display-manager.service"]);
    }

    #[test]
    fn l_fr3_a_service_that_would_hold_up_the_start_comes_after_it() {
        let disks = Disks::new(
            "early",
            &["etc/systemd/system/sysinit.target.wants/apparmor.service"],
            &[
                "etc/systemd/system/sysinit.target.wants/haveged.service",
                "etc/systemd/system/local-fs.target.wants/srv.mount",
            ],
        );
        assert_eq!(disks.turned_on(), ["haveged.service"]);
        assert_eq!(
            moved(&disks.0.join("user")),
            [Entry::Mask {
                path: "/run/systemd/system.control/sysinit.target.wants/haveged.service".into()
            }]
        );
    }

    #[test]
    fn l_fr3_a_service_with_a_script_alone_starts_and_one_with_a_unit_goes_by_that() {
        let disks = Disks::new(
            "scripts",
            &["usr/lib/systemd/system/cron.service"],
            &[
                "etc/rc2.d/S01old-server",
                "etc/rc3.d/S01old-server",
                "etc/rc2.d/S20other.sh",
                "etc/rc2.d/K01turned-off",
                "etc/rc2.d/S01cron",
            ],
        );
        assert_eq!(disks.turned_on(), ["old-server.service", "other.service"]);
    }

    #[test]
    fn l_fr3_a_user_whose_services_run_without_a_session_has_them() {
        let disks = Disks::new("linger", &[], &[]);
        let folder = disks.0.join("user/var/lib/systemd/linger");
        fs::create_dir_all(&folder).unwrap();
        assert!(disks.turned_on().is_empty());
        fs::write(folder.join("me"), "").unwrap();
        assert_eq!(disks.turned_on(), ["systemd-logind.service"]);
    }
}
