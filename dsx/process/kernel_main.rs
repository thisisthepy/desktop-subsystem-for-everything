//! The kernel's process: enters the kernel in a file and runs the guest's processes.
//!
//! `<kernel program> [--inside <container> [--as <user>]] [--guest-program <path>]
//! [--folder <name>=<path>]... [--own-folder <name>=<path>]... [--own-folders-in <folder>]
//! [--admissions <place>]
//! [--offered <place> | --service-offered <place>] [--link <name>=<place>]...
//! [--service-link <name>=<place>]... [--link-memory <name>=<read|write>]...
//! [--reach <place>=<path>[,drops][,service]]... [--memory <MiB>]
//! [--power-button] [--orders] [--localhost] [--crash-watch] [--first-files <archive>] [<the devices' names>]...
//! [--disk-key <disk>]... [--last-lines <file>] <kernel image> [command line]`. The process ends with the code the kernel
//! halted with, or with another of [`code`]'s after saying why. Each subsystem ships this program under its
//! own name ([`crate::programs::kernel`]).
//!
//! `--guest-program` names the program of a guest process, which the kernel starts for each of
//! the guest's processes. Without it, that is the subsystem's guest program beside this one
//! ([`crate::programs::Kernel::guest_program`]).
//!
//! `--folder` gives the kernel a folder of the host, which it mounts by that name
//! (`mount -t hosted <name> <where>`). The path `*` is every drive the host has at the moment it
//! is asked, each a folder there, for a kernel outside a container.
//!
//! `--own-folder` is a `--folder` that holds files of the guest's own and nothing else of the user's,
//! which may be many. A container is let into it for good: on Windows, which keeps who is let in on
//! each file, that is written once for the folder and stays when this program ends, for the container
//! of that name alone. Each start looks at the folder's own list and writes only one that is not as it
//! should be. Whoever removes the guest takes it back (`dsx_process::contain::Container::dismiss`).
//!
//! `--admissions` is where the program of the user's that started this one answers
//! ([`crate::admissions`]), to have the container let into such folders and out of them while the
//! kernel runs, with `--inside`. The run inside does not hear of the place. `--own-folders-in` is the
//! folder that those which come and go are in, for a host that shows a container that runs no folder
//! from elsewhere.
//!
//! `--offered` is where a program of the user's answers that offers more folders, which come and
//! go while the kernel runs (`dsx_files::folder::Offered`): that program opens their files, so a
//! container is let into none of them, and one that is taken away is closed at once. The guest
//! mounts them by their names as the others. With `--service-offered` it is the host's own service
//! that answers there, as with `--service-link`.
//!
//! `--link` gives the guest a program of the host to connect to by that name: the one that
//! answers at that place (a named pipe on Windows, a Unix socket on Linux). The place has to
//! belong to this program's user, and with `--service-link` to the host's own service: one that
//! somebody else made there is closed again and the guest has no connection. The program can say
//! whenever it begins to listen, also after it started again, and the guest's programs that wait
//! for it are woken (`dsx_kernel::links::listening_again`). A connection that finds the program's
//! queue full waits for room, as one waits for a busy pipe on Windows: on Linux the program keeps
//! what `listening_again` gives while it listens and says over it when it has room again
//! (`Listening::has_room`).
//!
//! `--link-memory` says that the program given by that name (with `--link` or `--service-link`)
//! takes the memory a program of the guest makes for its connection, for reading alone or for
//! writing too: it is given those pieces of memory and nothing else (`dsx_kernel::links::lent`).
//! `--reach` lets this program's user and the host's service connect to the guest's Unix socket at
//! `path` through this process: the kernel connects each connection that comes to `place` (a
//! named pipe of this process's on Windows, by its name under `\\.\pipe\LOCAL\`; a Unix socket at
//! that path on Linux) to that socket itself, and nothing stands between the two
//! (`dsx_kernel::links::Reach`). With `,drops`, a connection to a socket that keeps its messages
//! apart drops the oldest messages rather than hold the guest's program back, once what waits for
//! the host is full, and tells the host how many. With `,service`, only the host's service may
//! connect, which hands the connection on to whom it may; this program's user cannot.
//!
//! `--memory` says how much memory the kernel has, 64 MiB when it is not given. The host computer
//! gives a page when it is first used. `--map-range` says how many addresses the kernel may map
//! other memory in, 1024 MiB when it is not given: XNU gives each kind of object addresses of its
//! own and asks for more. They take no memory. On Linux `--memory-in` names a folder of a file system in
//! memory to have it in, which `--inside` gives by itself where there is a `--device`; without one
//! the guest has no such device. `--first-files` names an archive of the guest's first
//! files, which the kernel unpacks before it starts its first program.
//!
//! `--disk-key` says that the kernel's writable disk of that name is encrypted, and that its key
//! is the next 32 bytes of this program's input, before anything else there: the first disk's
//! first, in the order the options are given. Whoever starts this program writes them into the
//! pipe it gives it, so the key is never in a file or on a command line. The kernel takes it as
//! it adds the disk, and this process forgets it then.
//!
//! `--crash-watch` says that whoever started this program keeps a record when it ends wrongly: the
//! word it is to say comes first on the input, before the keys ([`crate::crash`]).
//!
//! `--last-lines` names a file that the guest's programs' last lines go in, and that the last
//! boot's are in ([`crate::last_lines`]).
//!
//! With `--power-button` the end of this program's input is the machine's power button: the
//! kernel is asked to power off, which ends the guest's programs and writes what is not on its
//! disks yet.
//!
//! With `--localhost` the host's programs reach the guest's servers at the host's localhost, also
//! those that listen at 127.0.0.1 or ::1 alone (`dsx_kernel::localhost`). Nothing more is open to
//! the network by it, and the guest's programs reach no server of the host's. Without it such a
//! server is the guest's alone, and on Windows no server of the guest is reached there.
//! With `--kernel-memory` the host's service says which servers those are ([`crate::localhost_ports`]):
//! until it does, all are with `--localhost` and none is without it.
//!
//! The kernel's code also runs in the compartments of the guest's programs, for their own system calls,
//! on every host that has it so ([`Guests::RUNS_KERNEL`]). Elsewhere every call comes to this program.
//!
//! With `--orders` the input is not the console's: each line of it is an order of whoever started
//! this program ([`crate::orders`]), to have the guest's programs rest and go on, to have them work
//! faster or save power, to have the guest let go of what it does not use, to say which app the user
//! opens, and to have the guest, or the kernel alone, write everything and end.
//!
//! The guest's sound, microphone, video codecs, cameras and sensors are this program's own: the
//! guest reaches them as `audio`, `video`, `camera` and `sensors`, and this program uses the
//! host's devices for them while a connection wants them (`devices.rs`). What the host shows of
//! them is named with options of each host's own (`kernel_main.mingw.rs`,
//! `kernel_main.linux.rs`): what the log calls the guest, the guest's sound in the host's mixer,
//! and where the host's services that follow each app's sound are.
//!
//! `--system-folder <name>=<path>` names a folder of the host's own system for the guest to mount,
//! which the guest only reads, such as the one a driver's libraries are in; `--device <path>`
//! names a node of the host's driver that the kernel serves a device of the guest's from.
//!
//! Host processes are made before the guest asks for them where that saves it a wait
//! ([`crate::ahead`]). The variable `DSX_PROCESS_AHEAD` in this program's environment turns that off,
//! to measure what it brings: `off` for all of it, `begun` for those that are guesses. The process of a
//! program's child that ended is its next child's, once nothing of the first is left in it. With `made`
//! a new one is made for each instead.
//!
//! With `--inside` it starts itself again in the host's container of that name, which lets
//! the kernel and its guest processes read the folders of this program, of the guest program
//! and of the image, read and write the folders given with `--folder`, and reach nothing else of
//! the user's. It waits for that run and ends with its code. `--as` names the user of the host
//! whose container it is and whom the run inside is, when the host's administrator starts this
//! program, as a service of the host does for one of its users.
//!
//! Whoever measures the guest's memory asks this process, each host its own way, and it answers
//! with one line on its error output: how much of the kernel's memory no guest process maps,
//! which is the kernel's own, and how much guest processes share. With the private memory of
//! each guest process, that is all the guest uses, each page counted once.

#[cfg_attr(windows, path = "kernel_main.mingw.rs")]
#[cfg_attr(target_os = "linux", path = "kernel_main.linux.rs")]
#[cfg_attr(target_os = "macos", path = "kernel_main.macos.rs")]
mod host;

use crate::devices::{self, Names};
use crate::orders::{code, Order};
use crate::programs::Kernel;
use dsx_kernel::fault::{Fault, FaultKind};
use dsx_kernel::links::{Keeper, Program, Reach};
use dsx_kernel::start::{Connect, EVERY_DRIVE};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// What the kernel's program was started with.
pub struct Command {
    /// The host's container to run in, with `--inside`.
    pub inside: Option<OsString>,
    /// The user of the host whose container that is, with `--as`; whoever started this program
    /// without it.
    pub user: Option<String>,
    /// The program of a guest process, with `--guest-program`, as an absolute path.
    pub guest_program: Option<PathBuf>,
    /// The host's folders the kernel mounts, by name.
    pub folders: Vec<(String, PathBuf)>,
    /// Those of them that the container stays let into, with `--own-folder`.
    pub own_folders: Vec<PathBuf>,
    /// The folder such ones come to and go from while the kernel runs.
    pub own_folders_in: Option<PathBuf>,
    /// Where the program answers that says which come and go.
    pub admissions: Option<String>,
    /// Folders of the host's own system for the guest to mount, by name, which it only reads.
    pub system: Vec<(String, PathBuf)>,
    /// Nodes of the host's drivers that the kernel serves devices of the guest's from.
    pub nodes: Vec<PathBuf>,
    /// Where the host's program that offers more folders answers, and who runs it.
    pub offered: Option<(String, Keeper)>,
    /// The host's programs the guest connects to.
    pub links: Vec<Program>,
    /// The guest's sockets that programs of the host connect to.
    pub reaches: Vec<Reach>,
    /// The kernel's memory, in MiB.
    pub memory: usize,
    /// The addresses the kernel may map other memory in, in MiB.
    pub map_range: usize,
    /// The folder of a file system in memory to have it in, on a host that needs one.
    pub memory_in: Option<PathBuf>,
    pub power_button: bool,
    /// The input is orders ([`crate::orders`]), and not typed for the console.
    pub orders: bool,
    /// The host's programs reach the guest's servers at the host's localhost.
    pub localhost: bool,
    /// The program that started this one keeps a record when it ends wrongly: the word it is to
    /// say comes first on the input ([`crate::crash`]).
    pub crash_watch: bool,
    /// The file of the last lines ([`crate::last_lines`]).
    pub last_lines: Option<String>,
    /// The archive of the guest's first files.
    pub first_files: Option<OsString>,
    /// The encrypted disks, whose keys come on the input in this order.
    pub disk_keys: Vec<String>,
    /// What the devices show the user.
    pub names: Names,
    /// The kernel's image.
    pub image: OsString,
    /// What follows the image: the kernel's command line.
    pub rest: Vec<OsString>,
}

impl Command {
    /// Reads the options in `given`, which leaves out the program's own name. `None` when they
    /// are not the program's options; the usage line ([`usage`]) says what they are.
    pub fn parse(given: impl IntoIterator<Item = OsString>) -> Option<Command> {
        let mut arguments = given.into_iter();
        let mut lent = Vec::new();
        let mut command = Command {
            inside: None,
            user: None,
            guest_program: None,
            folders: Vec::new(),
            own_folders: Vec::new(),
            own_folders_in: None,
            admissions: None,
            system: Vec::new(),
            nodes: Vec::new(),
            offered: None,
            links: Vec::new(),
            reaches: Vec::new(),
            memory: 64,
            map_range: 1024,
            memory_in: None,
            power_button: false,
            orders: false,
            localhost: false,
            crash_watch: false,
            last_lines: None,
            first_files: None,
            disk_keys: Vec::new(),
            names: host::names(),
            image: OsString::new(),
            rest: Vec::new(),
        };
        command.image = loop {
            let next = arguments.next();
            let known = match next.as_deref().and_then(|next| next.to_str()) {
                Some("--inside") => arguments.next().map(|name| command.inside = Some(name)),
                Some("--as") => arguments
                    .next()
                    .and_then(|name| name.into_string().ok())
                    .map(|name| command.user = Some(name)),
                Some("--guest-program") => arguments
                    .next()
                    .filter(|path| !path.is_empty())
                    .and_then(|path| std::path::absolute(path).ok())
                    .map(|path| command.guest_program = Some(path)),
                Some("--memory") => arguments
                    .next()
                    .and_then(|size| size.to_str()?.parse().ok())
                    .filter(|size| (1..=1 << 20).contains(size))
                    .map(|size| command.memory = size),
                Some("--map-range") => arguments
                    .next()
                    .and_then(|size| size.to_str()?.parse().ok())
                    .filter(|size| (1..=1 << 20).contains(size))
                    .map(|size| command.map_range = size),
                Some("--memory-in") => arguments
                    .next()
                    .map(|folder| command.memory_in = Some(folder.into())),
                Some("--power-button") => {
                    command.power_button = true;
                    Some(())
                }
                Some("--orders") => {
                    command.orders = true;
                    Some(())
                }
                Some("--localhost") => {
                    command.localhost = true;
                    Some(())
                }
                Some(crate::crash::OPTION) => {
                    command.crash_watch = true;
                    Some(())
                }
                Some(crate::last_lines::OPTION) => arguments
                    .next()
                    .and_then(|file| file.into_string().ok())
                    .map(|file| command.last_lines = Some(file)),
                Some("--first-files") => arguments
                    .next()
                    .map(|file| command.first_files = Some(file)),
                Some(kind @ ("--offered" | "--service-offered")) => arguments
                    .next()
                    .and_then(|place| place.into_string().ok())
                    .map(|place| {
                        let keeper = match kind {
                            "--service-offered" => Keeper::Service,
                            _ => Keeper::User,
                        };
                        command.offered = Some((place, keeper))
                    }),
                Some("--disk-key") => arguments
                    .next()
                    .and_then(|name| name.into_string().ok())
                    .filter(|name| (1..32).contains(&name.len()) && !name.contains(['/', '=']))
                    .map(|name| command.disk_keys.push(name)),
                Some(option) if host::NAME_OPTIONS.contains(&option) => arguments
                    .next()
                    .and_then(|value| host::name_option(&mut command.names, option, value)),
                Some(kind @ ("--link" | "--service-link")) => arguments
                    .next()
                    .as_deref()
                    .and_then(|link| link.to_str()?.split_once('='))
                    .filter(|(name, _)| (1..=64).contains(&name.len()) && !name.contains('/'))
                    .map(|(name, place)| {
                        command.links.push(Program {
                            name: name.to_owned(),
                            place: place.to_owned(),
                            keeper: match kind {
                                "--service-link" => Keeper::Service,
                                _ => Keeper::User,
                            },
                            memory: None,
                        })
                    }),
                Some("--link-memory") => arguments
                    .next()
                    .as_deref()
                    .and_then(|given| given.to_str()?.split_once('='))
                    .and_then(|(name, access)| {
                        let access = dsx_kernel::links::lent::Access::parse(access)?;
                        lent.push((name.to_owned(), access));
                        Some(())
                    }),
                Some("--reach") => arguments
                    .next()
                    .as_deref()
                    .and_then(|reach| Reach::from_argument(reach.to_str()?))
                    .map(|reach| command.reaches.push(reach)),
                Some("--device") => arguments
                    .next()
                    .and_then(|node| std::path::absolute(node).ok())
                    .map(|node| command.nodes.push(node)),
                Some("--own-folders-in") => arguments
                    .next()
                    .and_then(|folder| std::path::absolute(folder).ok())
                    .map(|folder| command.own_folders_in = Some(folder)),
                Some("--admissions") => arguments
                    .next()
                    .and_then(|place| place.into_string().ok())
                    .map(|place| command.admissions = Some(place)),
                Some(kind @ ("--folder" | "--own-folder" | "--system-folder")) => arguments
                    .next()
                    .as_deref()
                    .and_then(|folder| folder.to_str()?.split_once('='))
                    .and_then(|(name, path)| {
                        let path = if path == EVERY_DRIVE {
                            PathBuf::from(path)
                        } else {
                            std::path::absolute(path).ok()?
                        };
                        let of_its_kind = match kind {
                            "--system-folder" => &mut command.system,
                            _ => &mut command.folders,
                        };
                        if kind == "--own-folder" {
                            command.own_folders.push(path.clone());
                        }
                        of_its_kind.push((name.to_owned(), path));
                        Some(())
                    }),
                _ => match next {
                    Some(path) => break path,
                    None => None,
                },
            };
            known?;
        };
        command.rest = arguments.collect();
        // Both are between this program and the one that started it, and not for the run inside.
        if (command.crash_watch || command.last_lines.is_some()) && command.inside.is_some() {
            return None;
        }
        // Without a container this program is whoever started it.
        if command.user.is_some() && command.inside.is_none() {
            return None;
        }
        // Nor is there anything to let in.
        if command.admissions.is_some() && command.inside.is_none() {
            return None;
        }
        // Each program that takes memory is one the host gives.
        for (name, access) in lent {
            let program = command
                .links
                .iter_mut()
                .find(|program| program.name == name)?;
            program.memory = Some(access);
        }
        Some(command)
    }

    /// The program of a guest process: the one `--guest-program` named, or `program`'s guest
    /// program beside this one.
    pub fn guest_program(&self, program: &Kernel<'_>) -> std::io::Result<PathBuf> {
        match &self.guest_program {
            Some(path) => Ok(path.clone()),
            None => Ok(program.guest_program(&std::env::current_exe()?)),
        }
    }
}

/// The usage line of the kernel's program called `name`.
pub fn usage(name: &str) -> String {
    format!(
        "usage: {name} [--inside <container> [--as <user>]] [--guest-program <path>] \
         [--folder <name>=<path>]... [--own-folder <name>=<path>]... [--own-folders-in <folder>] \
         [--admissions <place>] [--system-folder <name>=<path>]... [--device <path>]... \
         [--offered <place> | --service-offered <place>] \
         [--link <name>=<place>]... \
         [--service-link <name>=<place>]... [--link-memory <name>=<read|write>]... \
         [--reach <place>=<path>[,drops][,service]]... [--memory <MiB>] [--map-range <MiB>] [--memory-in <folder>] [--power-button] [--orders] [--localhost] \
         [--crash-watch] \
         [--first-files <archive>] {} [--disk-key <disk>]... [--last-lines <file>] <kernel image> [command line]",
        host::NAME_USAGE
    )
}

/// What of the host the kernel's process reaches besides its own files.
struct Reaches<'a> {
    /// The program of a guest process.
    guest_program: &'a Path,
    /// The archive of the guest's first files.
    first_files: Option<&'a Path>,
    /// What the devices read of the host's ([`host::read_by_devices`]).
    devices: Option<&'a Path>,
    /// The guest's sockets that programs of the host connect to.
    sockets: &'a [Reach],
    /// Folders of the host's system for the guest to mount.
    system: &'a [(String, PathBuf)],
    /// Nodes of the host's drivers.
    nodes: &'a [PathBuf],
    /// Where the host's service answers that says which app each output plays, that is told where
    /// the guest's programs listen, that says which of their ports are at localhost, and that says
    /// which program the guest's processes of a name run from.
    services: [Option<&'a str>; 4],
    /// Where the host's program that offers folders answers, and who runs it.
    offered: Option<(&'a str, Keeper)>,
    /// Whether the host's programs reach the guest's servers at localhost, every one of them.
    localhost: bool,
    /// Whether they reach any, so that this process is asked for listeners.
    listeners: bool,
    /// Whether the ends of guest processes are heard of here.
    ends: bool,
    /// The folders the container stays let into, what those that come and go are in, and where the
    /// program answers that says which do.
    own_folders: &'a [PathBuf],
    own_folders_in: Option<&'a Path>,
    admissions: Option<&'a str>,
}

fn inside(
    (name, user): (&str, Option<&str>),
    machine: &[String],
    shared: &[(String, PathBuf)],
    links: &[Program],
    reaches: Reaches<'_>,
    image: &Path,
    rest: &[String],
) -> std::io::Result<u32> {
    let Reaches {
        guest_program,
        first_files,
        devices,
        system,
        sockets,
        nodes,
        services,
        offered,
        localhost,
        listeners,
        ends,
        own_folders,
        own_folders_in,
        admissions,
    } = reaches;
    use crate::contain::Container;

    let own = std::env::current_exe()?;
    let image = std::path::absolute(image)?;
    let first_files = first_files.map(std::path::absolute).transpose()?;
    let mut read: Vec<_> = [
        Some(own.as_path()),
        Some(guest_program),
        Some(image.as_path()),
        first_files.as_deref(),
    ]
    .into_iter()
    .flatten()
    .filter_map(Path::parent)
    .chain(devices)
    .collect();
    // Where the container has files of its own, those of the system are shown in it. Elsewhere
    // every program of the host reads them already, one in the container too.
    let shown = |paths| {
        if host::OWN_FILES {
            paths
        } else {
            Default::default()
        }
    };
    read.extend(shown(Vec::from_iter(
        system.iter().map(|(_, path)| path.as_path()),
    )));
    let nodes = shown(Vec::from_iter(nodes.iter().map(|path| path.as_path())));
    // The driver behind a node uses programs' memory by its address: the kernel's memory is where
    // what the driver still holds can be taken out of it.
    let memory_in = host::KERNEL_MEMORY.filter(|_| !nodes.is_empty());
    // Each folder once: what is let in is taken back the same number of times.
    read.sort();
    read.dedup();
    let programs = read.into_iter();
    let shared_paths = (shared.iter().map(|(_, path)| path.as_path())).chain(nodes);
    // No host lets a container into every drive: they are offered.
    if (shared_paths.clone()).any(|path| path.as_os_str() == EVERY_DRIVE) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "a container has the drives only from the program that offers them",
        ));
    }
    // What is taken back when the kernel ended.
    let folders: Vec<_> = (programs.clone().chain(shared_paths.clone()))
        .filter(|path| !own_folders.iter().any(|own| own == path))
        .collect();
    let places: Vec<&str> = (links.iter().map(|link| link.place.as_str()))
        .chain(offered.map(|(place, _)| place))
        .chain(services.into_iter().flatten())
        .collect();
    // A container with files of its own is shown the whole folder of each socket it connects to.
    let folder_of = |place: &str| Path::new(place).parent().map(Path::to_owned);
    if host::OWN_FILES
        && admissions.is_some_and(|told| places.iter().any(|at| folder_of(at) == folder_of(told)))
    {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "what says which folders are let in listens where the container could reach it",
        ));
    }
    // Shared with the thread that hears which folders come and go.
    let container = std::sync::Arc::new(match user {
        Some(user) => Container::open_for(name, user)?,
        None => Container::open(name)?,
    });
    if let Some(above) = own_folders_in {
        container.comes_and_goes(above)?;
    }
    let told = (admissions.map(crate::link_listener::connect)).transpose()?;
    // The run inside starts the same guest program, wherever it is.
    let mut arguments = vec![
        "--guest-program".to_owned(),
        guest_program.to_string_lossy().into_owned(),
    ];
    for (name, path) in shared {
        arguments.push("--folder".to_owned());
        arguments.push(format!("{name}={}", path.display()));
    }
    for (name, path) in system {
        arguments.push("--system-folder".to_owned());
        arguments.push(format!("{name}={}", path.display()));
    }
    for program in links {
        arguments.push(match program.keeper {
            Keeper::User => "--link".to_owned(),
            Keeper::Service => "--service-link".to_owned(),
        });
        arguments.push(format!("{}={}", program.name, program.place));
        if let Some(access) = program.memory {
            arguments.push("--link-memory".to_owned());
            arguments.push(format!("{}={}", program.name, access.name()));
        }
    }
    if let Some((place, keeper)) = offered {
        let option = match keeper {
            Keeper::User => "--offered",
            Keeper::Service => "--service-offered",
        };
        arguments.extend([option.to_owned(), place.to_owned()]);
    }
    for reach in sockets {
        arguments.push("--reach".to_owned());
        arguments.push(reach.argument());
    }
    if localhost {
        arguments.push("--localhost".to_owned());
    }
    if let Some(files) = &first_files {
        arguments.push("--first-files".to_owned());
        arguments.push(files.to_string_lossy().into_owned());
    }
    if let Some(folder) = memory_in {
        arguments.push("--memory-in".to_owned());
        arguments.push(folder.to_owned());
    }
    arguments.extend_from_slice(machine);
    arguments.push(image.to_string_lossy().into_owned());
    arguments.extend_from_slice(rest);
    let arguments: Vec<&str> = arguments.iter().map(String::as_str).collect();
    let ended = programs
        .clone()
        .try_for_each(|folder| match Some(folder) == guest_program.parent() {
            true => container.admit(folder),
            // Of what is here the guest processes read nothing.
            false => container.admit_kernel(folder),
        })
        .and_then(|()| {
            shared_paths
                .clone()
                .try_for_each(|folder| container.admit_writing(folder))
        })
        .and_then(|()| host::let_connect(&container, &places))
        .and_then(|()| container.guests_run(guest_program))
        .and_then(|()| {
            host::while_inside(&container, listeners, ends.then_some(guest_program), || {
                let run = container.start(&own, &arguments)?;
                if let Some(told) = told {
                    let container = std::sync::Arc::clone(&container);
                    // It ends with the service, or with this program.
                    let change = move |folder: &Path, comes| match comes {
                        true => container.let_in_now(folder),
                        false => container.let_out_now(folder),
                    };
                    std::thread::Builder::new()
                        .name("kernel admissions".into())
                        .spawn(move || crate::admissions::serve(told, change))?;
                }
                run.wait()
            })
        });
    // The folders and the host are left as they were, however the run went.
    let dismissed: std::io::Result<Vec<()>> = folders
        .iter()
        .map(|folder| container.dismiss(folder))
        .collect();
    // Another kernel may run in the same container.
    let removed = container.leave(name);
    let ended = ended?;
    // The kernel's process says why it ends itself, and nothing when the host ends it.
    if let Some(why) = crate::ended::by_the_host(ended) {
        eprintln!("the kernel's process was ended by the host: {why}");
    }
    dismissed?;
    removed?;
    Ok(ended)
}

/// How long the service's question waits for the kernel to say which processes the guest has, and
/// for these to say which pages they hold: those that run say it at once.
const CENSUS_WAIT: std::time::Duration = std::time::Duration::from_secs(2);

/// What the kernel says of the guest's memory, and what the guest's processes and this one hold of it.
/// These are asked first, for the kernel counts what they hold as in the host's memory too.
fn asked(
    guests: &'static crate::guests::Guests,
) -> (
    dsx_kernel::census::Told,
    std::io::Result<Option<crate::guests::InMemory>>,
) {
    let mut held = guests.in_memory(CENSUS_WAIT).transpose();
    let pieces = match &mut held {
        Ok(Some(held)) => std::mem::take(&mut held.pieces),
        _ => Default::default(),
    };
    let told = dsx_kernel::start::census(CENSUS_WAIT, pieces).unwrap_or_default();
    (told, held)
}

/// What the guest's memory is now, each page once: what the kernel's memory takes of the host's,
/// what the kernel uses it for, and what each guest process on this host runs.
fn kernel_memory(
    guests: &'static crate::guests::Guests,
) -> dsx_protocol::host_api::types::KernelMemory {
    use dsx_protocol::host_api::types::{GuestProcess, KernelMemory, KernelMemoryUse};
    let (told, held) = asked(guests);
    let hosts = guests.host_ids();
    if let Err(why) = &held {
        eprintln!("kernel memory: a guest process did not say which pages it holds: {why}");
    }
    // Without what they hold, what is shared is not known, and no part of it is said to be all.
    let in_use = match &held {
        Ok(Some(held)) => Some(held.kernel),
        Ok(None) => guests.taken(),
        Err(_) => None,
    };
    KernelMemory {
        in_use_kb: in_use.map(|bytes| bytes >> 10),
        used_for: told.figures.map(|has| KernelMemoryUse {
            shared_memory_kb: has.shared_memory,
            files_kb: has.files,
            names_kb: has.names,
            records_kb: has.records,
            page_tables_kb: has.page_tables,
            stacks_kb: has.stacks,
            per_processor_kb: has.per_processor,
            lent_kb: has.lent,
            free_kb: has.free,
        }),
        files_in_place_kb: held.ok().flatten().map_or(0, |held| held.files >> 10),
        processes: (told.processes.into_iter())
            .filter_map(|process| {
                Some(GuestProcess {
                    // A space whose process has not started takes nothing of the host's yet.
                    pid: *hosts.get(&process.space)?,
                    guest_pid: process.pid,
                    uid: process.user,
                    name: process.name,
                    oom_score_adj: process.adjustment,
                })
            })
            .collect(),
    }
}

/// Answers the service at `place`, each time it asks, with what `memory` says then. The thread
/// waits in a read until a question comes, and ends with the connection: nothing is counted or
/// kept between questions. In between the service says which of the guest's ports are at the
/// host's localhost, which `localhost` follows. The last word holds when the connection ends.
fn answer_kernel_memory(
    place: String,
    connect: devices::ConnectService,
    build: String,
    memory: impl Fn() -> dsx_protocol::host_api::types::KernelMemory + Send + 'static,
    localhost: Option<dsx_kernel::localhost::Rules>,
) {
    let ports = move |said| {
        if let Some(rules) = &localhost {
            rules.set(std::sync::Arc::new(crate::localhost_ports::Given::new(
                said,
            )));
        }
    };
    let log = |line: &str| eprintln!("{line}");
    let spawned = std::thread::Builder::new()
        .name("kernel memory".into())
        .stack_size(256 << 10)
        .spawn(move || match connect(&place) {
            Ok(connection) => {
                dsx_protocol::kernel_memory::answer(connection, &build, &memory, &ports, &log)
            }
            Err(why) => log(&format!(
                "kernel memory: the service cannot be reached, so it counts none of the memory \
                 the guest's processes share: {why}"
            )),
        });
    if let Err(why) = spawned {
        log(&format!(
            "kernel memory: no thread to answer the service: {why}"
        ));
    }
}

/// Has the service at `place` say which program the guest's processes of a name run from
/// ([`crate::named`]), and hear when the last of them ended. The thread sleeps until a process of a
/// name starts that has no other, or ended.
fn ask_guest_programs(
    place: String,
    connect: devices::ConnectService,
    build: String,
    named: &Arc<crate::named::Named>,
) {
    use crate::named::{Program, Running};
    use dsx_protocol::guest_programs::{ask, Said, Sayings};
    let log = |line: &str| eprintln!("{line}");
    let sayings = Sayings::default();
    named.asks({
        let sayings = sayings.clone();
        move |name| sayings.say(Said::Wants(name.to_owned()))
    });
    let answers = named.clone();
    let says = sayings.clone();
    let spawned = std::thread::Builder::new()
        .name("kernel guest programs".into())
        .stack_size(256 << 10)
        .spawn(move || {
            match connect(&place) {
                Ok(connection) => {
                    let mut answered = |answer: dsx_protocol::host_api::types::GuestProgram| {
                        if !answer.why.is_empty() {
                            let how = match answer.program.is_empty() {
                                true => "runs from the program of every other process",
                                false => "is shown one process at a time",
                            };
                            log(&format!("{} {how}: {}", answer.name, answer.why));
                        }
                        let running = (!answer.program.is_empty()).then(|| {
                            let above = (answer.parent != 0).then(|| {
                                let id = u32::try_from(answer.parent).unwrap_or_default();
                                crate::above::Above::open(id).inspect_err(|why| {
                                    log(&format!(
                                        "{}: its processes are shown one by one: {why}",
                                        answer.name
                                    ))
                                })
                            });
                            let program = Program {
                                file: answer.program.into(),
                                above: above.and_then(Result::ok).map(Arc::new),
                            };
                            let says = says.clone();
                            Running::new(program, move || {
                                says.say(Said::Ended(answer.number));
                            })
                        });
                        answers.answered(&answer.name, running);
                    };
                    ask(connection, &build, &says, &mut answered, &log);
                }
                Err(why) => {
                    log(&format!(
                        "guest programs: the service cannot be reached, so every process runs from \
                         the one program: {why}"
                    ));
                    says.end();
                }
            }
            answers.unanswered();
        });
    if let Err(why) = spawned {
        log(&format!("guest programs: no thread to ask for them: {why}"));
        sayings.end();
        named.unanswered();
    }
}

/// Tells the service at `place` where the guest's programs listen for connections: what the
/// returned function is given, now and each time it changed. It runs on a thread of the kernel's,
/// so it only leaves the news for a thread that sleeps until there is any.
fn tell_listening_ports(
    place: String,
    connect: devices::ConnectService,
    build: String,
) -> Option<dsx_kernel::listens::Told> {
    use dsx_protocol::listening_ports::{tell, Latest};
    let latest = Latest::default();
    let news = latest.clone();
    let log = |line: &str| eprintln!("{line}");
    let spawned = std::thread::Builder::new()
        .name("kernel listening ports".into())
        .stack_size(256 << 10)
        .spawn(move || match connect(&place) {
            Ok(connection) => tell(connection, &build, &news, &log),
            Err(why) => log(&format!(
                "listening ports: the service cannot be reached, so it does not show where the \
                 guest's programs listen: {why}"
            )),
        });
    if let Err(why) = spawned {
        log(&format!("listening ports: no thread to tell them: {why}"));
        return None;
    }
    Some(dsx_kernel::listens::Told::new(move |listening| {
        latest.set(
            (listening.into_iter())
                .map(crate::localhost_ports::told)
                .collect(),
        )
    }))
}

/// Which of the guest's servers are at the host's localhost until the service says it, or `None` where
/// none ever is. The program outside a container and the one inside both go by this: that one makes
/// the listeners which this one asks for.
fn rules_at_first(every: bool, names: &Names) -> Option<dsx_kernel::localhost::Rules> {
    crate::localhost_ports::at_first(every, names.kernel_memory.is_some())
}

/// How this process reaches the program at `place`, which is `keeper`'s and offers it folders.
#[cfg(unix)]
fn offers(place: String, keeper: Keeper) -> Connect {
    // The user's program may start after this process, and start again while it runs. What it says
    // is heard from before the first connect, so none of its starts is missed.
    let again = dsx_kernel::links::hear_again(&place, keeper);
    let connect = Connect::new(move || crate::link_listener::connect_passing(&place, keeper));
    match again {
        Ok(again) => connect.with_returns(move || again.wait()),
        Err(why) => {
            eprintln!("the shared folders are had only from a program that listens now: {why}");
            connect
        }
    }
}

/// How this process reaches the program at `place`, which is `keeper`'s and offers it folders. That
/// is the host's service, which started this process and is there as long as it.
#[cfg(not(unix))]
fn offers(place: String, keeper: Keeper) -> Connect {
    Connect::new(move || crate::link_listener::connect_passing(&place, keeper))
}

/// Gives the kernel's console what comes on the input, until the input ends.
fn type_input() {
    use std::io::Read;
    let mut bytes = [0u8; 256];
    while let Ok(read @ 1..) = std::io::stdin().lock().read(&mut bytes) {
        dsx_kernel::start::give_input(&bytes[..read]);
    }
}

/// Carries out the orders that come on the input, until the input ends.
fn take_orders(guests: &'static crate::guests::Guests) {
    let mut line = String::new();
    loop {
        line.clear();
        match std::io::stdin().read_line(&mut line) {
            Ok(1..) => {}
            _ => return,
        }
        match Order::parse(&line) {
            Some(Order::Rest) => dsx_kernel::start::ask_freeze(true),
            Some(Order::GoOn) => dsx_kernel::start::ask_freeze(false),
            Some(Order::LetGo(quiet)) => guests.rest(quiet, dsx_kernel::start::ask_let_go),
            Some(Order::Work(speed)) => guests.work(speed),
            Some(Order::Opens(name)) => guests.opens(name.as_deref()),
            Some(Order::PowerOff) => dsx_kernel::start::ask_power_off(),
            Some(Order::End) => dsx_kernel::start::ask_end(),
            None => eprintln!("an order this program does not know: {}", line.trim_end()),
        }
    }
}

/// The whole life of the kernel's process that `program` names: the code it is to end with.
/// `given` is what the program was started with, without its own name.
pub fn run(program: &Kernel<'_>, given: Vec<OsString>, test_words: &str) -> u32 {
    use crate::guests::Guests;
    use dsx_kernel::start::{host_refused, run_image, Ended, Options, StartError};
    use std::io::Write;

    // The video decoders and the cameras may ask a child of this program what this computer has.
    if let Some(answer) = host::child_answer(&given) {
        print!("{answer}");
        return code::HALTED.into();
    }
    // Before any thread: each one this process makes keeps the host's settings of this one.
    host::prepare();
    let Some(command) = Command::parse(given) else {
        eprintln!("{}", usage(program.name));
        return code::NOT_RUN.into();
    };
    let guest_program = match command.guest_program(program) {
        Ok(path) => path,
        Err(why) => {
            eprintln!("this program cannot find itself: {why}");
            return code::NOT_RUN.into();
        }
    };
    let Command {
        inside: container,
        user,
        mut folders,
        own_folders,
        own_folders_in,
        admissions,
        mut system,
        nodes,
        offered,
        links,
        reaches,
        memory,
        map_range,
        memory_in,
        power_button,
        orders,
        localhost,
        crash_watch,
        last_lines,
        first_files,
        disk_keys,
        mut names,
        image: path,
        rest,
        ..
    } = command;
    if let Some(name) = container {
        let rest: Vec<String> = rest
            .iter()
            .map(|argument| argument.to_string_lossy().into_owned())
            .collect();
        let mut machine = vec![
            "--memory".to_owned(),
            memory.to_string(),
            "--map-range".to_owned(),
            map_range.to_string(),
        ];
        if power_button {
            machine.push("--power-button".to_owned());
        }
        if orders {
            machine.push("--orders".to_owned());
        }
        if <Guests>::RUNS_KERNEL {
            // None of the kernel's work is in a guest process otherwise.
            host::find_whether_ends_are_told(&mut names, &guest_program);
        }
        machine.extend(host::name_arguments(&names));
        // The program in the container reads the keys from the input, which it is given.
        for disk in &disk_keys {
            machine.extend(["--disk-key".to_owned(), disk.clone()]);
        }
        return match inside(
            (&name.to_string_lossy(), user.as_deref()),
            &machine,
            &folders,
            &links,
            Reaches {
                guest_program: &guest_program,
                first_files: first_files.as_deref().map(Path::new),
                devices: host::read_by_devices(&names),
                sockets: &reaches,
                system: &system,
                nodes: &nodes,
                services: [
                    names.app_audio.as_deref(),
                    names.listening_ports.as_deref(),
                    names.kernel_memory.as_deref(),
                    host::guest_programs(&names),
                ],
                offered: (offered.as_ref()).map(|(place, keeper)| (place.as_str(), *keeper)),
                localhost,
                // The kernel's process inside has its rule by the same words.
                listeners: rules_at_first(localhost, &names).is_some(),
                ends: host::hears_ends(&names),
                own_folders: &own_folders,
                own_folders_in: own_folders_in.as_deref(),
                admissions: admissions.as_deref(),
            },
            path.as_ref(),
            &rest,
        ) {
            Ok(code) => code,
            Err(why) => {
                eprintln!("the kernel could not be run in the container: {why}");
                code::NOT_RUN.into()
            }
        };
    }
    // The word comes before the keys, and all that this process says of its end after it.
    if crash_watch {
        if let Err(why) = crate::crash::follow(std::io::stdin().lock()) {
            eprintln!("what to say of a crash did not come on the input: {why}");
            return code::NOT_RUN.into();
        }
    }
    let command_line = rest
        .first()
        .map(|line| line.to_string_lossy().into_owned())
        .unwrap_or_default();
    let command_line = match cfg!(feature = "settle-dump") {
        true => format!("{command_line} {test_words}"),
        false => command_line,
    };
    let read = |path: &std::ffi::OsStr| {
        std::fs::read(path).map_err(|why| format!("{}: {why}", path.to_string_lossy()))
    };
    let files = first_files.as_deref().map_or(Ok(Vec::new()), read);
    // The image is read through the host's cache of its file, and its code stays there.
    let image = dsx_memory::CodeFile::open(Path::new(&path))
        .map_err(|why| format!("{}: {why}", path.to_string_lossy()));
    let (file, first_files) = match (image, files) {
        (Ok(file), Ok(files)) => (file, files),
        (Err(why), _) | (_, Err(why)) => {
            eprintln!("{why}");
            return code::NOT_RUN.into();
        }
    };
    // The keys come first on the input, before anything typed for the console.
    for disk in &disk_keys {
        use std::io::Read;
        let mut key = [0u8; dsx_kernel::start::DISK_KEY];
        if let Err(why) = std::io::stdin().lock().read_exact(&mut key) {
            eprintln!("the key of the disk {disk} did not come on the input: {why}");
            return code::NOT_RUN.into();
        }
        dsx_kernel::start::give_disk_key(disk, key);
        key.fill(0);
    }
    // Without them the guest runs as well.
    let last_lines = last_lines.map_or(0, |file| {
        crate::last_lines::map(&file, std::io::stdin().lock()).unwrap_or_else(|why| {
            eprintln!("the last lines of the guest's programs are not kept: {why}");
            0
        })
    });
    folders.append(&mut system);
    let devices = devices::Devices::new();
    let build = format!("{} {}", program.name, program.version);
    let connect = host::service_connector(&names);
    let listening = (names.listening_ports.clone())
        .and_then(|place| tell_listening_ports(place, connect.clone(), build.clone()));
    let rules = rules_at_first(localhost, &names);
    let options = Options {
        memory: memory << 20,
        map_range: map_range << 20,
        // Linux's records of so many pages take 256 MiB of the range above.
        file_room: 16 << 30,
        memory_in,
        command_line,
        // As many processors as the host has, in all its groups, each a thread of this process.
        processors: dsx_kernel::processors::count(),
        folders,
        offered: offered.map(|(place, keeper)| offers(place, keeper)),
        links,
        served: devices.served(),
        listening,
        localhost: (rules.clone())
            .map(|rules| dsx_kernel::localhost::Localhost::new(rules, host::opens())),
        keeps: host::keeps(),
        reaches,
        first_files,
        // Its other processors may wait for ever for the one that is gone.
        on_fault: Some(|fault| {
            tell(&fault);
            let ended = fault_code(&fault).into();
            crate::crash::fall(ended, 0, fault.stack);
            crate::ended::end(ended)
        }),
        // A kernel that panicked said why on its console; its memory goes when this returns.
        on_halt: Some(|halted, stack| {
            // A kernel made to be tested may stop before anybody can ask it.
            #[cfg(feature = "settle-dump")]
            say_what_the_host_holds();
            if halted == code::PANICKED.into() {
                let ended = halt_code(code::PANICKED.into(), host_refused());
                crate::crash::fall(ended, 0, stack);
            }
        }),
        last_lines,
    };
    #[cfg(feature = "settle-dump")]
    let mut marks = crate::spent_since::Marks::default();
    #[cfg(feature = "settle-dump")]
    let (marked, spent_at) = std::sync::mpsc::channel::<String>();
    // Each piece is written through at once, so what the kernel said last is not lost if it
    // takes the process down.
    let mut show = |text: &[u8]| {
        // The kernel writes this and has to go on, so another thread looks.
        #[cfg(feature = "settle-dump")]
        for mark in marks.of(text) {
            let _ = marked.send(mark);
        }
        let mut out = std::io::stdout().lock();
        let _ = out.write_all(text);
        let _ = out.flush();
    };
    let memory_place = names.kernel_memory.clone();
    let ends_by = host::told_of_ends(&names);
    let programs_place = host::guest_programs(&names).map(str::to_owned);
    devices.serve(&build, names);
    // The guests live as long as the process, as does what tells of their memory.
    let guests = Guests::new(guest_program).with_ahead(crate::ahead::Mode::asked());
    let guests: &'static Guests = Box::leak(Box::new(guests));
    guests.begin_work();
    // Without it a program that is ended while the kernel works for it has the guest start again.
    if <Guests>::RUNS_KERNEL {
        if let Err(why) = host::hear_of_ends(ends_by.as_deref(), guests) {
            eprintln!("nobody tells the kernel before a program of the guest's is ended: {why}");
        }
    }
    // What is typed for this process goes to the kernel's console, as it comes, or is an order.
    // The thread waits in the read and ends with the input; the process does not wait for it.
    std::thread::Builder::new()
        .name("kernel input".into())
        .spawn(move || {
            match orders {
                true => take_orders(guests),
                false => type_input(),
            }
            if power_button {
                dsx_kernel::start::ask_power_off();
            }
        })
        .ok();
    if let Some(place) = programs_place {
        ask_guest_programs(place, connect.clone(), build.clone(), guests.named());
    }
    if let Some(place) = memory_place {
        answer_kernel_memory(place, connect, build, move || kernel_memory(guests), rules);
    }
    // At a mark of the start only the names are asked for: that every process looks at what it holds takes
    // up to seconds there, and what the marks measure would be that.
    #[cfg(feature = "settle-dump")]
    let say_spent = move |with_held: bool| {
        guests.say_spent(|| {
            let told = match with_held {
                true => asked(guests).0,
                false => {
                    dsx_kernel::start::census(CENSUS_WAIT, Default::default()).unwrap_or_default()
                }
            };
            (told.processes.into_iter())
                .map(|process| (process.space, (process.pid, process.name)))
                .collect()
        })
    };
    #[cfg(feature = "settle-dump")]
    std::thread::Builder::new()
        .name("kernel spent marks".into())
        .spawn(move || {
            for mark in spent_at {
                eprintln!("spent: until {mark}");
                say_spent(false);
            }
        })
        .ok();
    #[cfg(all(windows, feature = "settle-dump"))]
    host::tell_tasks_when_asked(Box::new(dsx_kernel::start::ask_tasks));
    host::tell_memory_when_asked(Box::new(move || {
        #[cfg(feature = "settle-dump")]
        say_spent(true);
        let held = guests.memory();
        eprintln!(
            "memory: the kernel's own {} KiB, shared with guest processes {} KiB, \
             in pieces of one guest process alone (its own) {} KiB",
            held.alone >> 10,
            held.shared >> 10,
            held.own >> 10
        );
        say_what_the_host_holds();
    }));
    match run_image(&file, options, &mut show, guests) {
        Ok(Ended::Halted(code)) => halt_code(code as u32, host_refused()),
        Ok(Ended::Faulted(fault)) => {
            tell(&fault);
            fault_code(&fault).into()
        }
        Err(why) => {
            eprintln!("{why}");
            match why {
                StartError::Image(_) => code::UNUSABLE.into(),
                _ => code::NOT_RUN.into(),
            }
        }
    }
}

/// Says what the host holds for this process: its own memory for the kernel's mappings is in no
/// other number.
fn say_what_the_host_holds() {
    let held = dsx_memory::host_facts::host::held_for_this_process();
    eprintln!("memory: the host holds for the kernel's process: {held}");
}

/// Says what the kernel's fault was, and in a line of its own what else the host saw of it.
fn tell(fault: &Fault) {
    eprintln!("{fault}");
    if let Some(seen) = dsx_kernel::fault::seen() {
        eprintln!("{seen}");
    }
}

/// What the program ends with when the kernel halted with `halted`; `host_refused` says that the
/// host refused what this kernel panics without.
fn halt_code(halted: u32, host_refused: bool) -> u32 {
    if host_refused && halted == code::PANICKED.into() {
        return code::HOST_REFUSED.into();
    }
    halted
}

fn fault_code(fault: &Fault) -> u8 {
    match fault.kind {
        FaultKind::HostMemory => code::HOST_REFUSED,
        _ => code::FAULTED,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A subsystem that does not ask for it, as Android's does not, has all as it was.
    #[test]
    fn x_fr7_no_server_of_the_guests_is_opened_at_localhost_unless_it_is_asked_for() {
        let opened = |options: &[&str]| {
            let given = options.iter().chain(&["image", "--localhost"]);
            Command::parse(given.map(OsString::from)).unwrap().localhost
        };
        // What follows the image is the guest's.
        assert!(!opened(&[]));
        assert!(!opened(&["--memory", "1024", "--power-button", "--orders"]));
        assert!(opened(&["--memory", "1024", "--localhost"]));
    }

    /// Also when a service says which ports there are, whatever else the kernel's process is told of.
    #[test]
    fn l_fr20_a_container_has_listeners_at_localhost_when_a_service_names_the_ports() {
        let has = |options: &[&str]| {
            let given = options.iter().chain(&["image"]).map(OsString::from);
            let command = Command::parse(given).unwrap();
            rules_at_first(command.localhost, &command.names).is_some()
        };
        assert!(has(&["--inside", "a", "--kernel-memory", "place"]));
        assert!(has(&["--inside", "a", "--localhost"]));
        assert!(!has(&["--inside", "a", "--listening-ports", "place"]));
    }

    #[test]
    fn x_fr21_a_folder_of_the_guests_own_is_one_that_the_container_stays_let_into() {
        let parse = |given: &[&str]| Command::parse(given.iter().map(OsString::from));
        let command = parse(&["--folder", "a=a", "--own-folder", "b=b", "image"]).unwrap();
        let of = |name: &str| std::path::absolute(name).unwrap();
        // The kernel mounts both alike.
        assert_eq!(
            command.folders,
            [("a".into(), of("a")), ("b".into(), of("b"))]
        );
        assert_eq!(command.own_folders, [of("b")]);
        // Without a container nobody is let in anywhere.
        assert!(parse(&["--admissions", "place", "image"]).is_none());
        assert!(parse(&["--inside", "c", "--admissions", "place", "image"]).is_some());
    }

    #[test]
    fn fr14_nfr5_a_kernel_the_host_had_no_memory_for_does_not_end_as_its_own_failure() {
        let ends = |halted: u8, refused| halt_code(halted.into(), refused);
        assert_eq!(ends(code::PANICKED, true), code::HOST_REFUSED.into());
        assert_eq!(ends(code::PANICKED, false), code::PANICKED.into());
        assert_eq!(ends(code::HALTED, true), code::HALTED.into());
        let of = |kind| {
            fault_code(&Fault {
                kind,
                at: 0,
                made: false,
                address: None,
                stack: 0,
                top: None,
                flags: 0,
            })
        };
        assert_eq!(of(FaultKind::HostMemory), code::HOST_REFUSED);
        assert_eq!(of(FaultKind::Access), code::FAULTED);
        assert!(!code::KERNELS_OWN.contains(&code::HOST_REFUSED));
    }
}
