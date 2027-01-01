//! DSL's host side: its distributions, the kernel of each that runs, and the service that runs them.
//!
//! - [`absent`]: an app that is opened without a connection while nothing of it is on this computer.
//! - [`blank_disk`]: the file of an ext4, before the guest makes it.
//! - [`channels`]: the places where DSL's programs and the guest reach the service.
//! - [`choosing`]: which distribution is meant when none is named.
//! - [`command_line`]: a command for the guest's shell, as it was typed.
//! - [`commands`]: what the `dsl` command does with one distribution.
//! - [`container`]: the container of the host that the user's kernels run in.
//! - [`control`]: what the guest's first program says to the service.
//! - `cuda`: CUDA on the host's GPU, where the host has it (Windows and Linux).
//! - [`data_files`]: where all that a distribution writes is.
//! - [`disk_use`]: how much of the host's disk a distribution takes.
//! - [`disks`]: the disks of the host that the user gives a distribution.
//! - [`distros`]: the distributions DSL offers and the ones a user installed.
//! - [`export`]: writes a distribution to a tarball.
//! - [`exports`]: passes a tarball from the guest to whoever exports.
//! - [`fetch`]: downloads a publisher's image, and what DSL updates itself from.
//! - [`file_commands`]: the words of the `dsl` command for these files.
//! - [`first_user`]: asks for a distribution's default user as it is first opened.
//! - [`held`]: a distribution's folders, as the process of its kernel has them.
//! - [`idle`]: when nobody uses the host, as the host says it.
//! - [`image`]: makes a distribution's disk from its publisher's image, on any host.
//! - [`import`]: makes a distribution of a tarball.
//! - [`install`]: installs and removes distributions, whole or not at all.
//! - [`integration`]: the guest's apps, sound and files on the host, and the host's in the guest.
//! - [`kernel`]: how the kernel's process of a distribution starts.
//! - [`kernels`]: the kernels that run now.
//! - [`layout`]: what is where in the folder of a user's state.
//! - [`leaving`]: what DSL takes back from a user when it is removed from the computer.
//! - [`limit`]: the most that a distribution may take of the host's drive.
//! - [`lock`]: a file that one process at a time holds.
//! - [`log`]: where the service, which has no terminal, says what went wrong.
//! - [`looking`]: whether a shell or a window of the guest is open.
//! - `moving`: copies a distribution to another drive.
//! - [`notices`]: how DSL shows the notices of what waits for the internet ([`dsx_window::notice`]).
//! - [`orders`]: what the service tells a guest's kernel while it runs.
//! - [`own_settings`]: the settings of each distribution, as WSL has them in `/etc/wsl.conf`.
//! - [`parts`]: where DSL's other parts (windows, integration, CUDA) join the service.
//! - [`place`]: the folder of each distribution, which the user may choose.
//! - [`places`]: where DSL keeps a user's state on this host.
//! - [`ports`]: the distributions' ports at the host's `localhost`.
//! - [`power`]: starts and ends each distribution while the others go on.
//! - [`processes`]: starts the process of a kernel and hears its end.
//! - [`programs`]: the programs of a Windows host that the distributions run.
//! - [`running`]: one service for each user at a time, with the kernels it runs.
//! - [`service`]: the service's answers to DSL's other programs.
//! - [`session`]: what the service knows of the user's distributions and their kernels.
//! - [`session_end`]: the user signs out, which shuts every guest down.
//! - [`settings`]: what the settings app shows of DSL.
//! - [`shells`]: the shells of the host's terminals in the guest.
//! - [`starting`]: reaching the service, and starting it when it does not run.
//! - [`systems`]: which kernel each operating system of a user runs on.
//! - [`terminal_profiles`]: a profile for each distribution in the host's terminal program.
//! - [`terminal_window`]: a new window of the host's terminal, for the settings app.
//! - [`units`]: what DSL puts into a running distribution without changing its files.
//! - [`update`]: finds a newer DSL, checks it and has it installed.
//! - [`updating`]: whether setup is replacing or removing DSL.
//! - [`versions`]: which DSL, kernel and distributions are installed.
//! - [`windows`]: the distributions' app windows as windows of the host.
//! - [`wsl`]: DSL beside WSL, which it never touches.

pub mod absent;
pub mod blank_disk;
pub mod channels;
pub mod choosing;
pub mod command_line;
pub mod commands;
pub mod container;
pub mod control;
#[cfg(any(windows, target_os = "linux"))]
pub mod cuda;
pub mod cuda_packages;
pub mod data_files;
pub mod desktops;
pub mod disk_use;
pub mod disks;
pub mod distros;
pub mod export;
pub mod exports;
pub mod features;
pub mod features_heard;
pub mod fetch;
pub mod file_commands;
pub mod first_user;
pub mod held;
pub mod idle;
pub mod image;
pub mod import;
pub mod install;
pub mod integration;
pub mod kernel;
pub mod kernels;
pub mod layout;
pub mod leaving;
pub mod limit;
pub mod log;
pub mod looking;
pub mod maintenance;
mod moving;
pub mod notices;
pub mod orders;
pub mod own_settings;
pub mod parts;
pub mod place;
#[cfg_attr(windows, path = "places.mingw.rs")]
#[cfg_attr(target_os = "linux", path = "places.linux.rs")]
#[cfg_attr(target_os = "macos", path = "places.macos.rs")]
pub mod places;
pub mod ports;
pub mod power;
pub mod processes;
pub mod programs;
pub mod publisher;
pub mod running;
pub mod service;
pub mod session;
pub mod session_end;
pub mod settings;
pub mod shells;
pub mod ssh;
pub mod starting;
pub mod system_pieces;
pub mod systems;
pub mod terminal_profiles;
pub mod terminal_window;
pub mod units;
pub mod update;
pub mod updating;
pub mod versions;
pub mod windows;
pub mod wsl;
pub mod x_server;
