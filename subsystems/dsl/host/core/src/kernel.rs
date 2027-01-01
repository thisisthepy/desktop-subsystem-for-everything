//! How the kernel's process of a distribution starts: `dsl-kernel` with DSL's kernel and the folders of
//! that distribution.
//!
//! Each distribution that runs has a kernel process of its own. Only the desktops of one distribution
//! share a kernel, also when they have a file system of their own ([`crate::systems`]). DSL's first
//! program in the guest (`dsl-init`) has the kernel make a disk of each system's files as that starts,
//! mounts it and starts the system in namespaces of its own, with systemd as the first process there.
//! The folders come and go while the kernel runs ([`crate::held`]). A distribution has its publisher's user space, a
//! disk which nobody writes and whose pages are the host's own cache of the file, and all that
//! changed, in files of the host's ([`crate::data_files`]).

use std::path::{Path, PathBuf};

use crate::held;
use crate::parts::Given;

/// The name the guest's log and the host's lists call DSL's guest.
pub const GUEST_NAME: &str = "DSL";

/// The prefixes of the names the kernel mounts a distribution's folders by, and the guest its disks in
/// them (`/dev/<prefix><id>`): the publisher's user space, the user's data, and the old disk that the
/// user's data is copied from.
pub const SYSTEM_FOLDER: &str = "system-";
pub const DATA_FOLDER: &str = "data-";
pub const OLD_FOLDER: &str = "old-";

/// The publisher's disk in its folder.
pub const SYSTEM_FILE: &str = "system.erofs";

/// In the folder of the user's data: the ext4 with the names, and the folder of what the files hold,
/// which the guest's first program tells the kernel.
pub const NAMES_FILE: &str = "names.img";
pub const CONTENTS_FOLDER: &str = "contents";

/// Of a distribution that an earlier DSL installed, or that was imported with containers: the disk that held names and contents, in a folder
/// of its own, and the file beside the names by which the guest says that both are in the places above.
pub const OLD_DISK_FILE: &str = "data.img";
pub const CARRIED_FILE: &str = "carried";

/// Beside the names too, of a distribution that was imported: the services that its user had turned on,
/// which the guest makes the user's again at the first start.
pub const TURNED_ON_FILE: &str = "turned-on";

/// The word that has the guest say what runs in each distribution once it is up.
pub const REPORT_WORD: &str = "dsl.report";

/// The kernel command line's word for disks that come and go while it runs.
pub const DISKS_LATER_WORD: &str = "hosted_disk_later";

/// The word that has the kernel drop, when it is told to let go of what it does not use, the
/// inodes, names and disks' blocks that nothing used since it last did as well, and what the last
/// program used once more by itself some time later. The contents of a distribution's files are the
/// host's, and all the rest of what a program looked at would stay in the guest.
pub const LET_GO_WORD: &str = "hosted_let_go=files";

/// A distribution on the host: its id and the folders its files are in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Distribution {
    pub id: String,
    pub system: PathBuf,
    pub data: PathBuf,
    /// The folder of an old disk that the guest is to copy the user's files from.
    pub old: Option<PathBuf>,
}

/// What a kernel's process is started with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plan {
    /// `dsl-kernel`.
    pub program: PathBuf,
    pub arguments: Vec<String>,
}

/// Why the kernel is not started.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NotStarted {
    /// No distribution is installed: there is nothing for the kernel to run.
    NoDistribution,
    /// What the parts say does not fit in the kernel's command line.
    LineTooLong,
}

impl std::fmt::Display for NotStarted {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            NotStarted::NoDistribution => {
                "no distribution is installed; `dsl install <distribution>` adds one"
            }
            NotStarted::LineTooLong => "the kernel cannot be told all that DSL's parts say",
        })
    }
}

/// The room of the kernel's command line, with the zero after it.
const COMMAND_LINE: usize = 4096;

/// What starts the process of one kernel.
#[derive(Debug, Clone)]
pub struct Start<'a> {
    /// `dsl-kernel`.
    pub program: &'a Path,
    /// DSL's kernel image.
    pub image: &'a Path,
    /// The archive of the guest's first files, which holds `dsl-init` as `/init`.
    pub first_files: &'a Path,
    /// The host's container the kernel runs in ([`crate::container`]).
    pub container: &'a str,
    /// The memory the guest sees, in MiB, which is all the host has: a page is taken from the
    /// host only when the guest first uses it.
    pub memory_mb: u64,
    /// Whether the guest says on its console what it starts, for tests.
    pub report: bool,
    /// The systems of its distribution, whose files it has from the start.
    pub distributions: &'a [Distribution],
    /// The folder of every distribution that the user chose no other place for.
    pub distributions_in: &'a Path,
    /// Where the service says which folders come and go.
    pub admissions: &'a str,
    /// The programs of the host the guest reaches, by name and pipe, from DSL's parts
    /// ([`crate::parts`]).
    pub links: &'a [(String, String)],
    /// What the parts give it beside those.
    pub given: &'a Given,
}

/// The arguments of the kernel's process.
pub fn plan(start: &Start<'_>) -> Result<Plan, NotStarted> {
    let mut arguments = vec![
        "--inside".to_owned(),
        start.container.to_owned(),
        "--memory".to_owned(),
        start.memory_mb.to_string(),
    ];
    arguments.extend(["--guest-name".to_owned(), GUEST_NAME.to_owned()]);
    arguments.extend([
        "--first-files".to_owned(),
        start.first_files.display().to_string(),
    ]);
    for distribution in start.distributions {
        for (name, folder) in held::folders(distribution) {
            // The user may have many files there, on each of which Windows would else write twice at
            // every start who is let in.
            arguments.extend([
                "--own-folder".to_owned(),
                format!("{name}={}", folder.display()),
            ]);
        }
    }
    arguments.extend([
        "--own-folders-in".to_owned(),
        start.distributions_in.display().to_string(),
        "--admissions".to_owned(),
        start.admissions.to_owned(),
    ]);
    for (name, pipe) in start.links {
        arguments.extend(["--link".to_owned(), format!("{name}={pipe}")]);
    }
    for (name, folder) in &start.given.folders {
        arguments.extend([
            "--folder".to_owned(),
            format!("{name}={}", folder.display()),
        ]);
    }
    arguments.extend_from_slice(&start.given.arguments);
    // The end of the input is the power button: the kernel is asked to power off, and each
    // distribution's systemd stops its units. Until then its lines are the service's orders.
    arguments.extend(["--power-button".to_owned(), "--orders".to_owned()]);
    arguments.push(start.image.display().to_string());
    let mut line = vec![DISKS_LATER_WORD.to_owned(), LET_GO_WORD.to_owned()];
    line.extend_from_slice(&start.given.words);
    line.push(if start.report { REPORT_WORD } else { "quiet" }.to_owned());
    let line = line.join(" ");
    if line.len() >= COMMAND_LINE {
        return Err(NotStarted::LineTooLong);
    }
    arguments.push(line);
    Ok(Plan {
        program: start.program.to_owned(),
        arguments,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn distributions() -> Vec<Distribution> {
        vec![
            Distribution {
                id: "ubuntu-26.04".into(),
                system: "D:/dsl/ubuntu-26.04/system".into(),
                data: "D:/dsl/ubuntu-26.04/files".into(),
                old: None,
            },
            Distribution {
                id: "ubuntu-26.04+zorin-18-core".into(),
                system: "D:/dsl/zorin-18-core/system".into(),
                data: "D:/dsl/zorin-18-core/files".into(),
                old: Some("D:/dsl/zorin-18-core/data".into()),
            },
        ]
    }

    /// With `--localhost` every port is open until the service says which are, one that the user
    /// turned off too.
    #[test]
    fn l_fr20_no_port_is_at_localhost_before_the_service_says_which_are() {
        let plan = plan(&Start {
            program: Path::new("dsl-kernel"),
            image: Path::new("vmlinux"),
            first_files: Path::new("dsl-first-files.cpio"),
            container: "dsl",
            memory_mb: 1024,
            report: false,
            distributions: &distributions(),
            distributions_in: Path::new("D:/dsl"),
            admissions: "admissions",
            links: &[],
            given: &Given::default(),
        })
        .unwrap();
        assert!(!plan.arguments.iter().any(|given| given == "--localhost"));
    }

    #[test]
    fn x_fr39_the_systems_of_one_distribution_run_on_one_kernel_process() {
        let distributions = distributions();
        let links = [("dsl-example".to_owned(), r"\\.\pipe\dsl-example".to_owned())];
        let given = Given {
            folders: vec![("share-1".into(), "D:/work".into())],
            arguments: vec![
                "--sound-name".into(),
                "DSL".into(),
                "--system-folder".into(),
                "nvidia-0=/usr/lib64".into(),
                "--device".into(),
                "/dev/nvidiactl".into(),
            ],
            words: vec![
                "dsl.share=ubuntu-26.04:share-1:work".into(),
                "dsl.nvidia=580.95.05:1".into(),
            ],
        };
        let start = Start {
            program: Path::new("dsl-kernel.exe"),
            image: Path::new("vmlinux"),
            first_files: Path::new("dsl-first-files.cpio"),
            container: "dsl",
            memory_mb: 65536,
            report: false,
            distributions: &distributions,
            distributions_in: Path::new("D:/dsl"),
            admissions: r"\\.\pipe\dsl-admissions",
            links: &links,
            given: &given,
        };
        let plan = plan(&start).unwrap();
        let of = |option: &str| -> Vec<&str> {
            let pairs = plan.arguments.windows(2);
            (pairs.filter(|pair| pair[0] == option))
                .map(|pair| pair[1].as_str())
                .collect()
        };
        // Who may look into the user's files is written once, and not at every start.
        assert_eq!(
            of("--own-folder"),
            [
                "system-ubuntu-26.04=D:/dsl/ubuntu-26.04/system",
                "data-ubuntu-26.04=D:/dsl/ubuntu-26.04/files",
                "system-ubuntu-26.04+zorin-18-core=D:/dsl/zorin-18-core/system",
                "data-ubuntu-26.04+zorin-18-core=D:/dsl/zorin-18-core/files",
                "old-ubuntu-26.04+zorin-18-core=D:/dsl/zorin-18-core/data",
            ]
        );
        assert_eq!(of("--folder"), ["share-1=D:/work"]);
        // Others come and go while it runs.
        assert_eq!(of("--own-folders-in"), ["D:/dsl"]);
        assert_eq!(of("--admissions"), [r"\\.\pipe\dsl-admissions"]);
        assert!(plan
            .arguments
            .contains(&r"dsl-example=\\.\pipe\dsl-example".to_owned()));
        assert_eq!(
            plan.arguments.last().unwrap(),
            "hosted_disk_later hosted_let_go=files \
             dsl.share=ubuntu-26.04:share-1:work dsl.nvidia=580.95.05:1 quiet"
        );
        let given: Vec<_> = plan
            .arguments
            .windows(2)
            .filter(|pair| ["--system-folder", "--device"].contains(&pair[0].as_str()))
            .map(|pair| pair[1].as_str())
            .collect();
        assert_eq!(given, ["nvidia-0=/usr/lib64", "/dev/nvidiactl"]);
        // The service gives the kernel orders, and the end of them shuts the guest down.
        for word in ["--orders", "--power-button"] {
            assert!(plan.arguments.contains(&word.to_owned()), "{word}");
        }
        // The guest has all of the host's memory to use, and always runs in the container.
        assert_eq!(
            plan.arguments[..4],
            ["--inside", "dsl", "--memory", "65536"]
        );
    }
}
