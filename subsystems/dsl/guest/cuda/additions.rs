//! What a distribution gets so that its programs find CUDA and NVML, where the host has them.
//!
//! On a Windows host DSL's own libraries (`src/`, `nvml/`) talk to the host's driver through
//! `/dev/host-cuda`, from a folder of the host that DSL shows only where the driver is, and
//! `nvidia-smi` is the host's own program. On a Linux host the driver's own library talks to the nodes of the host's driver, from the folders
//! of the host it is in. Without either nothing is added, and a program finds no library, as on a
//! computer without a GPU of NVIDIA's.
//!
//! The files stay where they are: a distribution has links to them, in memory. This file is part
//! of `dsl-init`, which mounts the host's folders once for every distribution.
//!
//! A distribution's own packages may bring NVIDIA's libraries, which speak only with a driver of
//! Linux and are at the very names a program loads. They stay as they are, and a program finds
//! these before them: the loader's list is told of [`FIRST`], a folder no package writes to, ahead
//! of every other folder. `ldconfig` makes the list, and whoever installs a library runs it.

#[path = "containers.rs"]
mod containers;

use crate::driver;
use crate::shown::{mounted, open_to_all};
use crate::units::{Addition, Scope};
use std::path::{Path, PathBuf};

/// Where the part's files are for `dsl-init`, and for a distribution.
const HERE: &str = "/dsl/cuda";
const THERE: &str = "/run/dsl/parts/cuda";
/// Who answers DSL's own libraries.
const SERVICE: &str = "/dev/host-cuda";
/// The nodes of the host's driver, by the one every program opens.
const NODES: &str = "/dev/nvidiactl";

/// The name of the folder a distribution has its processor's libraries in.
const TRIPLET: &str = if cfg!(target_arch = "aarch64") {
    "aarch64-linux-gnu"
} else {
    "x86_64-linux-gnu"
};

/// The folder of the links that a program finds before any library of a package, and the file that
/// tells `ldconfig` of it. It reads these files in the order of their names, and of two libraries
/// with one name the loader takes the one of the folder that was named first.
const FIRST: &str = "/run/dsl/cuda";
const ORDER: &str = "/etc/ld.so.conf.d/00-dsl-cuda.conf";
/// The loader's list, as `ldconfig` makes it.
const LIST: &str = "etc/ld.so.cache";
/// What has a program take this subsystem's runtime, in the distribution's memory: every program opens it.
const INSTEAD_FOLDER: &str = "/usr/lib/dsl-cuda";
/// What a program's loader asks (`audit/`).
const AUDIT: &str = "/usr/lib/dsl-cuda/audit.so";
/// What a container has as well, for programs that are started in it later, and the file that names it to
/// their loader there. The distribution itself has nothing that reads the file.
const AGAIN: &str = "/usr/lib/dsl-cuda/again.so";
const PRELOADED: &str = "/usr/lib/dsl-cuda/container.preload";
/// The variable, for whoever starts a program as another user (`sudo`, `su`, `ssh`), and clears the variables
/// before.
const VARIABLES: &str = "/usr/lib/dsl-cuda/variables";
/// What Debian's and Ubuntu's `pam-auth-update` puts into the sessions of all of these.
const PROFILE: &str = "/usr/share/pam-configs/dsl-cuda";
/// The sessions of `sudo`, which has no terminal's.
const SESSIONS: &str = "etc/pam.d/common-session-noninteractive";
/// Those by which a person starts programs, as their sessions are named.
const STARTERS: &str = "sudo:sudo-i:su:su-l:sshd:login";
const LOGIN_UNIT: &str = "dsl-cuda-sessions.service";
/// What finds the services of the system that bring a runtime of their own (`services/`): systemd runs it
/// with its other generators, and by this unit when one of them is heard of.
const GENERATOR: &str = "/usr/lib/systemd/system-generators/dsl-cuda";
const SERVICES_UNIT: &str = "dsl-cuda-service";
/// The same for `sudo` alone, on another system.
const SUDOERS: &str = "/etc/sudoers.d/dsl-cuda";
/// Tells the user's own systemd of it, and so whatever that starts.
const ENVIRONMENT: &str = "/usr/lib/environment.d/60-dsl-cuda.conf";
/// The variable that names it to a loader.
const VARIABLE: &str = "LD_AUDIT";

/// What makes the list anew at a start that finds one without [`FIRST`].
const LIST_UNIT: &str = "dsl-cuda-libraries.service";

/// The links of every distribution.
pub fn additions() -> Vec<Addition> {
    let line = std::fs::read_to_string("/proc/cmdline").unwrap_or_default();
    let mut links = Vec::new();
    let mut additions = Vec::new();
    if Path::new(SERVICE).exists() {
        open_to_all(SERVICE);
        if mounted(HERE, driver::OWN_FOLDER) {
            links.extend(own(TRIPLET));
            let place = Path::new(HERE).join(driver::OWN_FOLDER);
            let read = |name| std::fs::read(place.join(name));
            let both = (read(driver::AUDIT), read(driver::FOR_CONTAINERS[0]));
            let has = if let (Ok(audit), Ok(again)) = both {
                additions.extend(instead(audit, again));
                additions.extend(for_services());
                true
            } else {
                false
            };
            additions.push(described(containers::own(driver::gpus(&line), has)));
            if crate::parts::host_has_programs() {
                additions.extend(manager());
            }
        }
    } else if Path::new(NODES).exists() {
        if let Some((version, count)) = driver::told(&line) {
            let names = (0..count).map(|at| format!("{}{at}", driver::FOLDER));
            let folders: Vec<PathBuf> = names
                .filter(|name| mounted(HERE, name))
                .map(|name| Path::new(HERE).join(name))
                .collect();
            let files = theirs(&version, &folders, TRIPLET);
            additions.push(described(containers::theirs(&containers::nodes(), &files)));
            links.extend(files);
        }
    }
    additions.extend(placed(links, TRIPLET));
    additions
}

/// The description of the GPU for containers.
fn described(text: String) -> Addition {
    Addition::File {
        path: containers::DESCRIPTION.to_owned(),
        bytes: text.into_bytes(),
        mode: 0o644,
    }
}

/// Changes `text`, of the file at `path`, for a distribution whose programs have their own runtime.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub fn without_instead(path: &str, text: &mut String) {
    if path == containers::DESCRIPTION && text.contains(AUDIT) {
        let line = std::fs::read_to_string("/proc/cmdline").unwrap_or_default();
        *text = containers::own(driver::gpus(&line), false);
    }
}

/// The links where programs look, and once more where they look first.
fn placed(links: Vec<(String, String)>, triplet: &str) -> Vec<Addition> {
    let folder = format!("/usr/lib/{triplet}/");
    let mut additions = Vec::new();
    for (path, target) in links {
        let first = if let Some(name) = path.strip_prefix(&folder) {
            Some(format!("{FIRST}/{name}"))
        } else {
            // A program, which a package would have in the same folder.
            path.strip_prefix("/usr/bin/")
                .map(|name| format!("/usr/local/bin/{name}"))
        };
        additions.extend(first.into_iter().chain([path]).map(|path| Addition::Link {
            path,
            target: target.clone(),
        }));
    }
    if firsts(&additions).next().is_some() {
        additions.push(Addition::File {
            path: ORDER.to_owned(),
            bytes: format!("{FIRST}\n").into_bytes(),
            mode: 0o644,
        });
    }
    additions
}

/// The names of the libraries in [`FIRST`].
fn firsts(additions: &[Addition]) -> impl Iterator<Item = &str> {
    additions.iter().filter_map(|addition| match addition {
        Addition::Link { path, .. } => path.strip_prefix(FIRST)?.strip_prefix('/'),
        _ => None,
    })
}

/// What gives a program that comes with a CUDA runtime of its own this subsystem's: the libraries, and
/// what has its loader take them. That is told to the shells and the services of a user, and of the
/// system's to those alone that bring one ([`for_services`]).
fn instead(audit: Vec<u8>, again: Vec<u8>) -> Vec<Addition> {
    let links = driver::INSTEAD.iter().map(|name| Addition::Link {
        path: format!("{FIRST}/{name}"),
        target: format!("{THERE}/{}/{name}", driver::OWN_FOLDER),
    });
    let file = |path: &str, bytes| Addition::File {
        path: path.to_owned(),
        bytes,
        mode: 0o644,
    };
    // One that the user has already goes on, before this.
    let text = format!("{VARIABLE}=${{{VARIABLE}:+${VARIABLE}:}}{AUDIT}\n");
    links
        .chain([
            file(AUDIT, audit),
            file(AGAIN, again),
            file(PRELOADED, format!("{AGAIN}\n").into_bytes()),
            file(ENVIRONMENT, text.into_bytes()),
            file(VARIABLES, format!("{VARIABLE}={AUDIT}\n").into_bytes()),
            file(PROFILE, profile().into_bytes()),
        ])
        .collect()
}

/// What tells the services of the system that bring a runtime, and no others.
fn for_services() -> [Addition; 3] {
    let program = format!("{THERE}/{}/{}", driver::OWN_FOLDER, driver::FOR_SERVICES);
    let unit = |kind: &str, text: String, started| Addition::Unit {
        scope: Scope::System,
        name: format!("{SERVICES_UNIT}{kind}"),
        text,
        started,
    };
    [
        Addition::Link {
            path: GENERATOR.to_owned(),
            target: program.clone(),
        },
        // Any service may be the caller, whatever user it runs as. Nothing runs before one calls.
        unit(
            ".socket",
            "[Unit]\n\
             Description=Services that come with a CUDA runtime of their own\n\
             [Socket]\n\
             ListenStream=/run/dsl/cuda-service.sock\n\
             SocketMode=0666\n\
             Accept=yes\n"
                .to_owned(),
            true,
        ),
        unit(
            "@.service",
            format!(
                "[Unit]\n\
                 Description=Has a service take the host's CUDA\n\
                 CollectMode=inactive-or-failed\n\
                 [Service]\n\
                 ExecStart={program} heard\n\
                 StandardInput=socket\n\
                 StandardOutput=journal\n\
                 StandardError=journal\n"
            ),
            false,
        ),
    ]
}

/// Whether an entry at `path` is of what [`instead`] and [`for_services`] add, which the user can turn off.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub fn is_instead(path: &str) -> bool {
    let name = path
        .strip_prefix(FIRST)
        .and_then(|rest| rest.strip_prefix('/'));
    let own = path.strip_prefix(INSTEAD_FOLDER);
    own.is_some_and(|rest| rest.starts_with('/'))
        || [ENVIRONMENT, PROFILE, SUDOERS, GENERATOR].contains(&path)
        || path.ends_with(LOGIN_UNIT)
        || path.contains(&format!("/{SERVICES_UNIT}"))
        || name.is_some_and(|name| driver::INSTEAD.contains(&name))
}

/// What a session gets for it. The value is this file's and never the user's, whose own the C library takes
/// away before a program with more rights than theirs begins.
///
/// Only what a person starts with these gets it. The jobs of `cron` and others that have the same sessions
/// do not: one that brings a runtime is heard of as a service is. A user's systemd has it already
/// ([`ENVIRONMENT`]).
fn profile() -> String {
    format!(
        "Name: CUDA of the host for programs with a runtime of their own\n\
         Default: yes\n\
         Priority: 0\n\
         Session-Type: Additional\n\
         Session:\n\
         \t[success=ignore default=1]\tpam_succeed_if.so quiet service in {STARTERS}\n\
         \toptional\t\t\tpam_env.so readenv=1 envfile={VARIABLES}\n"
    )
}

/// What has a program that `sudo` and its like start take this subsystem's runtime as well, for a
/// distribution without it. `user` is what the user changed in it, and `image` the publisher's files.
///
/// On Debian and Ubuntu the distribution's own program writes the sessions of all of them, and it does so
/// whenever a package brings something for them. So it is needed once. It keeps a file that the user wrote
/// by hand. Elsewhere `sudo` reads a folder.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub fn sessions(additions: &[Addition], user: &Path, image: &Path) -> Option<Addition> {
    let ours =
        |addition: &Addition| matches!(addition, Addition::File { path, .. } if path == PROFILE);
    if !additions.iter().any(ours) {
        return None;
    }
    let there = |path: &str| [user, image].iter().any(|layer| layer.join(path).exists());
    if !there("usr/sbin/pam-auth-update") {
        return there("etc/sudoers.d").then(|| Addition::File {
            path: SUDOERS.to_owned(),
            bytes: format!("Defaults env_file={VARIABLES}\n").into_bytes(),
            mode: 0o440,
        });
    }
    let sessions =
        std::fs::read(user.join(SESSIONS)).or_else(|_| std::fs::read(image.join(SESSIONS)));
    let has = sessions.is_ok_and(|sessions| holds(&sessions, VARIABLES.as_bytes()));
    (!has).then(|| Addition::Unit {
        scope: Scope::System,
        name: LOGIN_UNIT.to_owned(),
        // After what an app needs, which does not wait for it.
        text: format!(
            "[Unit]\n\
             Description=Has the programs that sudo starts find the host's CUDA\n\
             DefaultDependencies=no\n\
             After={}\n\
             [Service]\n\
             Type=oneshot\n\
             Environment=DEBIAN_FRONTEND=noninteractive\n\
             ExecStart=-/usr/sbin/pam-auth-update --package\n",
            crate::units::TARGET
        ),
        started: true,
    })
}

/// What a shell starts with for it, in the distribution it runs in.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub fn environment() -> Option<(&'static str, &'static str)> {
    let on = [AUDIT, ENVIRONMENT]
        .iter()
        .all(|path| Path::new(path).is_file());
    on.then_some((VARIABLE, AUDIT))
}

/// `nvidia-smi` of a Windows host. The one that its driver has for Linux speaks only with
/// NVIDIA's library of the same build, which speaks only with WSL.
fn manager() -> [Addition; 2] {
    let name = driver::MANAGER;
    let place = format!("/usr/local/bin/{name}");
    let paths = dsl_run_protocol::PATHS;
    let text = format!(
        "#!/bin/sh\n\
         # The host's own, which came with its driver.\n\
         if [ -r {paths} ] && read -r dsl_path < {paths}; then PATH=\"$PATH:$dsl_path\"; fi\n\
         exec {name}.exe \"$@\"\n"
    );
    [
        Addition::File {
            path: place.clone(),
            bytes: text.into_bytes(),
            mode: 0o755,
        },
        Addition::Link {
            path: format!("/usr/bin/{name}"),
            target: place,
        },
    ]
}

/// What makes the loader's list anew, for a distribution whose list has not the libraries of
/// `additions` and would lead a program elsewhere. `user` is what the user changed in it, and
/// `image` the publisher's files.
///
/// It is needed once: the list that was made stays the distribution's. One that names nobody's
/// library of these names needs it not at all, since the loader then finds the links where it
/// looks for whatever the list has not.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub fn list_anew(additions: &[Addition], user: &Path, image: &Path) -> Option<Addition> {
    let list = std::fs::read(user.join(LIST)).or_else(|_| std::fs::read(image.join(LIST)));
    let list = list.unwrap_or_default();
    let folder = format!("usr/lib/{TRIPLET}");
    // Another system's loader looks in folders of other names.
    let looks_there = image.join(&folder).is_dir();
    // The list has a library by the name it gives itself, which these two are loaded by.
    let mut loaded = firsts(additions).filter(|name| driver::OWN.contains(name));
    let astray = loaded.any(|name| {
        let named = |place: &str| holds(&list, format!("{place}/{name}\0").as_bytes());
        // The user's file, or the mark that one was deleted, is seen before the link.
        let hidden = std::fs::symlink_metadata(user.join(&folder).join(name)).is_ok();
        !named(FIRST) && (!looks_there || hidden || named(""))
    });
    astray.then(|| Addition::Unit {
        scope: Scope::System,
        name: LIST_UNIT.to_owned(),
        text: format!(
            "[Unit]\n\
             Description=Has programs find the host's CUDA before a package's\n\
             DefaultDependencies=no\n\
             Before={}\n\
             [Service]\n\
             Type=oneshot\n\
             ExecStart=-/sbin/ldconfig\n",
            crate::units::TARGET
        ),
        started: true,
    })
}

fn holds(all: &[u8], part: &[u8]) -> bool {
    all.windows(part.len()).any(|bytes| bytes == part)
}

/// The links to DSL's own libraries.
fn own(triplet: &str) -> Vec<(String, String)> {
    let [cuda, management] = driver::OWN;
    // The plain name, which some programs load, is the same library.
    [(cuda, cuda), ("libcuda.so", cuda), (management, management)]
        .into_iter()
        .map(|(name, file)| {
            (
                format!("/usr/lib/{triplet}/{name}"),
                format!("{THERE}/{}/{file}", driver::OWN_FOLDER),
            )
        })
        .collect()
}

/// The links to the files of the host's driver, which `dsl-init` has below [`HERE`].
fn theirs(version: &str, folders: &[PathBuf], triplet: &str) -> Vec<(String, String)> {
    driver::links(version, folders, triplet)
        .into_iter()
        .map(|(path, file)| {
            let file = file.strip_prefix(HERE).unwrap_or(&file).to_owned();
            (path, format!("{THERE}/{}", file.display()))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lfr8_without_a_driver_on_the_host_no_library_is_there() {
        assert_eq!(additions(), []);
    }

    fn target<'a>(additions: &'a [Addition], wanted: &str) -> Option<&'a str> {
        additions.iter().find_map(|addition| match addition {
            Addition::Link { path, target } if path == wanted => Some(target.as_str()),
            _ => None,
        })
    }

    fn file<'a>(additions: &'a [Addition], wanted: &str) -> Option<(&'a str, u32)> {
        additions.iter().find_map(|addition| match addition {
            Addition::File { path, bytes, mode } if path == wanted => {
                Some((std::str::from_utf8(bytes).unwrap(), *mode))
            }
            _ => None,
        })
    }

    #[test]
    fn lfr8_programs_find_the_guests_own_library_where_they_look() {
        let additions = placed(own("x86_64-linux-gnu"), "x86_64-linux-gnu");
        for folder in [FIRST, "/usr/lib/x86_64-linux-gnu"] {
            for (name, file) in [
                ("libcuda.so", "libcuda.so.1"),
                ("libcuda.so.1", "libcuda.so.1"),
                ("libnvidia-ml.so.1", "libnvidia-ml.so.1"),
            ] {
                assert_eq!(
                    target(&additions, &format!("{folder}/{name}")).unwrap(),
                    format!("/run/dsl/parts/cuda/cuda-libraries/{file}")
                );
            }
        }
        assert_eq!(placed(Vec::new(), "x86_64-linux-gnu"), []);
    }

    #[test]
    fn lfr8_the_loader_is_told_of_the_guests_library_before_every_other_folder() {
        let additions = placed(own(TRIPLET), TRIPLET);
        assert_eq!(file(&additions, ORDER), Some(("/run/dsl/cuda\n", 0o644)));
        // `ldconfig` reads them in this order.
        let mut names = [
            "x86_64-linux-gnu.conf",
            "nvidia-x86_64-linux-gnu.conf",
            "ld.wsl.conf",
            "aarch64-linux-gnu.conf",
            "000_cuda.conf",
            "00-dsl-cuda.conf",
            "libc.conf",
        ];
        names.sort();
        assert_eq!(names[0], ORDER.rsplit('/').next().unwrap());
    }

    #[test]
    fn lfr8_a_linux_hosts_driver_comes_before_a_packages_too() {
        let folder = std::env::temp_dir().join(format!("dsl-cuda-theirs-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        for name in ["libcuda.so.580.1", "libnvidia-ml.so.580.1", "nvidia-smi"] {
            std::fs::write(folder.join(name), "").unwrap();
        }
        let links = theirs("580.1", std::slice::from_ref(&folder), "x86_64-linux-gnu");
        let additions = placed(links, "x86_64-linux-gnu");
        for name in ["libcuda.so.1", "libcuda.so.580.1", "libnvidia-ml.so.1"] {
            assert!(target(&additions, &format!("{FIRST}/{name}")).is_some());
        }
        assert!(target(&additions, "/usr/local/bin/nvidia-smi").is_some());
        assert!(target(&additions, "/usr/bin/nvidia-smi").is_some());
        assert!(file(&additions, ORDER).is_some());
        std::fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn lfr8_a_program_with_a_runtime_of_its_own_has_the_guests_and_nothing_does_when_it_is_off() {
        let additions = instead(vec![1, 2], vec![3]);
        assert_eq!(
            target(&additions, "/run/dsl/cuda/libcudart.so.12"),
            Some("/run/dsl/parts/cuda/cuda-libraries/libcudart.so.12")
        );
        let environment = file(&additions, ENVIRONMENT).unwrap();
        let line = "LD_AUDIT=${LD_AUDIT:+$LD_AUDIT:}/usr/lib/dsl-cuda/audit.so\n";
        assert_eq!(environment, (line, 0o644));
        assert_eq!(
            file(&additions, PRELOADED),
            Some(("/usr/lib/dsl-cuda/again.so\n", 0o644))
        );
        let again = include_str!("audit/src/again.rs");
        assert!(again.contains(&format!("b\"{VARIABLE}={AUDIT}\\0\"")));
        // The same places as in the library itself.
        let audit = include_str!("audit/src/lib.rs");
        assert!(audit.contains(&format!("concat!(\"{FIRST}/\", $name")));
        for name in driver::INSTEAD.iter().chain(&driver::OWN) {
            assert!(audit.contains(&format!("\"{name}\"")), "{name}");
        }
        for addition in &additions {
            let (Addition::File { path, .. } | Addition::Link { path, .. }) = addition else {
                panic!("nothing starts for it");
            };
            assert!(is_instead(path), "{path}");
        }
        for addition in placed(own(TRIPLET), TRIPLET) {
            let (Addition::File { path, .. } | Addition::Link { path, .. }) = addition else {
                panic!();
            };
            assert!(!is_instead(&path), "{path}");
        }
    }

    #[test]
    fn lfr8_a_program_of_sudo_gets_the_guests_runtime_and_nothing_of_the_users() {
        let additions = instead(Vec::new(), Vec::new());
        let (variables, _) = file(&additions, VARIABLES).unwrap();
        assert_eq!(variables, "LD_AUDIT=/usr/lib/dsl-cuda/audit.so\n");
        let (profile, mode) = file(&additions, PROFILE).unwrap();
        assert!(profile.contains("Default: yes\n") && mode == 0o644);
        assert!(profile.ends_with("pam_env.so readenv=1 envfile=/usr/lib/dsl-cuda/variables\n"));
        // Neither the jobs of the system nor the user's own systemd, which has it.
        for not in ["cron", "systemd-user"] {
            assert!(!profile.contains(not));
        }
        // No variable of the user's is let through.
        assert!(!profile.contains("user_readenv") && !profile.contains("env_keep"));

        let place = std::env::temp_dir().join(format!("dsl-cuda-sudo-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&place);
        let [user, image] = ["user", "image"].map(|layer| place.join(layer));
        for layer in [&user, &image] {
            std::fs::create_dir_all(layer.join("etc/pam.d")).unwrap();
        }
        let made = || sessions(&additions, &user, &image);
        assert_eq!(made(), None, "nothing there has sessions");
        std::fs::create_dir_all(image.join("etc/sudoers.d")).unwrap();
        let expected = Addition::File {
            path: SUDOERS.to_owned(),
            bytes: b"Defaults env_file=/usr/lib/dsl-cuda/variables\n".to_vec(),
            mode: 0o440,
        };
        assert_eq!(made(), Some(expected));
        // Ubuntu.
        std::fs::create_dir_all(image.join("usr/sbin")).unwrap();
        std::fs::write(image.join("usr/sbin/pam-auth-update"), "").unwrap();
        std::fs::write(image.join(SESSIONS), "session required pam_unix.so\n").unwrap();
        let Some(Addition::Unit { name, started, .. }) = made() else {
            panic!("the sessions are not written");
        };
        assert!(started && is_instead(&format!("/run/systemd/system/{name}")));
        assert_eq!(sessions(&[], &user, &image), None, "it is turned off");
        std::fs::write(user.join(SESSIONS), profile).unwrap();
        assert_eq!(made(), None, "it is done once");
        std::fs::remove_dir_all(place).unwrap();
    }

    #[test]
    fn lfr8_the_services_that_bring_a_runtime_are_looked_for_until_it_is_turned_off() {
        let mut entries = Vec::new();
        for addition in for_services() {
            addition.place(&mut entries);
        }
        assert_eq!(entries.len(), 4);
        for entry in &entries {
            use crate::units::Entry;
            let (Entry::File { path, .. }
            | Entry::Link { path, .. }
            | Entry::OverlaidLink { path, .. }) = entry
            else {
                panic!("{entry:?}");
            };
            assert!(is_instead(path), "{path}");
        }
        assert!(!is_instead(
            "/run/systemd/system/dsl-cuda-libraries.service"
        ));
        // The other side has the same places.
        let caller = include_str!("src/service.rs");
        assert!(caller.contains("\"/run/dsl/cuda-service.sock\""));
        let program = include_str!("services/src/main.linux.rs");
        assert!(program.contains(&format!("\"{AUDIT}\"")));
    }

    #[test]
    fn lfr8_nvidia_smi_is_the_hosts_own_program() {
        let additions = manager();
        let (text, mode) = file(&additions, "/usr/local/bin/nvidia-smi").unwrap();
        assert!(text.starts_with("#!/bin/sh\n") && mode == 0o755);
        assert!(text.ends_with("\nexec nvidia-smi.exe \"$@\"\n"));
        assert_eq!(
            target(&additions, "/usr/bin/nvidia-smi"),
            Some("/usr/local/bin/nvidia-smi")
        );
    }

    #[test]
    fn lfr8_the_loaders_list_is_made_anew_once_when_it_would_lead_to_a_packages_library() {
        let place = std::env::temp_dir().join(format!("dsl-cuda-list-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&place);
        let [user, image] = ["user", "image"].map(|layer| place.join(layer));
        let folder = format!("usr/lib/{TRIPLET}");
        for made in [
            user.join("etc"),
            user.join(&folder),
            image.join("etc"),
            image.join(&folder),
        ] {
            std::fs::create_dir_all(made).unwrap();
        }
        let additions = placed(own(TRIPLET), TRIPLET);
        let anew = || list_anew(&additions, &user, &image).is_some();
        let list = |layer: &Path, places: &[String]| {
            std::fs::write(layer.join(LIST), places.join("\0") + "\0").unwrap();
        };
        let package = |name: &str| format!("/{folder}/{name}");
        let first = |name: &str| format!("{FIRST}/{name}");
        // The publisher's list, which has none of them.
        list(&image, &[package("libc.so.6")]);
        assert!(!anew());
        assert_eq!(list_anew(&[], &user, &image), None, "no driver");
        // What the user has under the name of a link hides it, whatever the list has.
        let own = user.join(&folder).join("libcuda.so.1");
        std::fs::write(&own, "").unwrap();
        assert!(anew());
        // A package's, which `ldconfig` listed before DSL said anything.
        list(&user, &[package("libcuda.so.1"), package("libc.so.6")]);
        assert!(anew());
        std::fs::remove_file(own).unwrap();
        assert!(anew());
        // Once it was made with DSL's in it, there is nothing to do.
        let both = driver::OWN
            .map(|name| [first(name), package(name)])
            .concat();
        list(&user, &both);
        assert!(!anew());
        // A system whose loader looks elsewhere has them only by the list.
        std::fs::remove_dir(image.join(&folder)).unwrap();
        assert!(!anew());
        std::fs::remove_file(user.join(LIST)).unwrap();
        assert!(anew());
        std::fs::remove_dir_all(place).unwrap();
    }
}
