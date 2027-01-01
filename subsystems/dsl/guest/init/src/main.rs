//! `dsl-init`: DSL's first program in the guest, the kernel's `/init`.
//!
//! It puts an installed distribution's file systems together and starts it once the host asks for
//! it, in namespaces of its own (mounts, process numbers, host name, System V objects, cgroups),
//! with that distribution's systemd as the first process there, and ends it when the host says so.
//! Others go on. The publisher's files are never written:
//! what changes goes to files of the user's, and the units and files DSL adds
//! (`host/core/src/units.rs`, and those of DSL's parts in [`parts`]) are in memory.
//!
//! The kernel also runs it as `/sbin/poweroff` when the host presses the power button: it then
//! tells the first process, which has every distribution's systemd stop.

#[path = "../../../host/core/src/units.rs"]
#[allow(dead_code)]
mod units;

#[path = "../../cuda/additions.rs"]
mod cuda;
#[path = "../../../host/cuda/src/driver.rs"]
#[allow(dead_code)]
mod driver;
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
mod file_systems;
#[path = "../../graphics/additions.rs"]
mod graphics;
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
mod jobs;
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
mod names_disk;
mod parts;
mod shown;

#[cfg(target_os = "linux")]
#[path = "attached.linux.rs"]
mod attached;
#[cfg(target_os = "linux")]
#[path = "carry.linux.rs"]
mod carry;
#[cfg(target_os = "linux")]
#[path = "devices.linux.rs"]
mod devices;
#[cfg(target_os = "linux")]
#[path = "disks.linux.rs"]
mod disks;
#[cfg(target_os = "linux")]
#[path = "distribution.linux.rs"]
mod distribution;
#[cfg(target_os = "linux")]
#[path = "export.linux.rs"]
mod export;
#[cfg(target_os = "linux")]
#[path = "formats.linux.rs"]
mod formats;
#[cfg(target_os = "linux")]
#[path = "init.linux.rs"]
mod init;
#[cfg(target_os = "linux")]
#[path = "live.linux.rs"]
mod live;
#[cfg(target_os = "linux")]
#[path = "programs.linux.rs"]
mod programs;
#[cfg(target_os = "linux")]
#[path = "proxy.linux.rs"]
mod proxy;
#[cfg(target_os = "linux")]
#[path = "services.linux.rs"]
mod services;
#[cfg(target_os = "linux")]
#[path = "settings.linux.rs"]
mod settings;
#[cfg(target_os = "linux")]
#[path = "shell.linux.rs"]
mod shell;
#[cfg(target_os = "linux")]
#[path = "sys.linux.rs"]
mod sys;
#[cfg(target_os = "linux")]
#[path = "user_files.linux.rs"]
mod user_files;

#[cfg(target_os = "linux")]
fn main() {
    match std::env::args().next() {
        Some(name) if name.ends_with("/poweroff") => init::power_off(),
        _ => match (std::env::args().nth(1), std::env::args().nth(2)) {
            (Some(word), Some(id)) if word == distribution::MOUNT => distribution::mount_main(&id),
            (Some(word), Some(id)) if word == export::EXPORT => export::main(&id),
            (Some(word), _) if word == attached::DISK => attached::main(),
            _ => init::main(),
        },
    }
}

#[cfg(not(target_os = "linux"))]
fn main() {
    let _ = (parts::additions, parts::in_pieces);
    let _ = parts::of_user(0, true);
    eprintln!("dsl-init is the first program of DSL's Linux guest, and runs only there");
    std::process::exit(1);
}
