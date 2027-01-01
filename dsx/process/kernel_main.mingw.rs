//! What the kernel's process does Windows' way: the devices' names, the container's signing, and
//! the event that asks for the guest's memory.
//!
//! `--guest-name` is what the log calls the guest, `--sound-name` the name the guest's sound has
//! in the host's volume mixer, and `--sound-identity` what that line's identity is made from.
//! Each app's sound plays as that app there: `--app-audio` is the pipe of the host's service that
//! says which app each output plays and the icon its line shows, and takes the volumes the user
//! sets.
//!
//! Whoever measures the guest's memory sets the event `dsx-kernel-memory-<process id>`, which is
//! among the container's own names ([`tell_memory_when_asked`]).
//! `--kernel-memory` is the pipe of the host's service that asks what the guest's memory is, when
//! the user's memory is counted. `--listening-ports` is the pipe of the host's service that is told
//! where the guest's programs listen for connections. `--guest-programs` is the pipe of the host's
//! service that says which program the processes that go by a name of their own run from.
//!
//! Those pipes have to be the host's own service's, which is LocalSystem's. A subsystem whose
//! service is a program of the user's names that user with `--service-user <SID>`: the pipes then
//! have to be made by a program of that user with the rights the user's programs have.

use crate::contain::Container;
use crate::devices::{self, Names};
use std::ffi::OsString;
use std::path::Path;

/// The options that name what the devices show.
pub const NAME_OPTIONS: &[&str] = &[
    "--guest-name",
    "--sound-name",
    "--sound-identity",
    "--app-audio",
    "--listening-ports",
    "--kernel-memory",
    "--guest-programs",
    crate::told_ends::OPTION,
    "--service-user",
];

/// How the usage line writes them.
pub const NAME_USAGE: &str = "[--guest-name <name>] [--sound-name <name>] \
                              [--sound-identity <text>] [--app-audio <place>] \
                              [--listening-ports <place>] \
                              [--kernel-memory <place>] [--guest-programs <place>] \
                              [--told-of-ends <process>] \
                              [--service-user <SID>]";

/// The video decoders and the cameras ask a child of this program what this computer has.
pub fn child_answer(given: &[OsString]) -> Option<String> {
    devices::child_answer(given)
}

/// Nothing to set before the process's threads.
pub fn prepare() {}

/// What connects to the service at a place, in the protocol's frames.
pub fn service_connector(names: &Names) -> devices::ConnectService {
    names.service_connector()
}

/// The names before any option.
pub fn names() -> Names {
    Names {
        guest: "the guest".to_owned(),
        sound: "Guest".to_owned(),
        sound_identity: "dsx".to_owned(),
        app_audio: None,
        listening_ports: None,
        kernel_memory: None,
        guest_programs: None,
        told_of_ends: None,
        hears_ends: false,
        service_user: None,
    }
}

/// Takes `value` for the name `option` sets. `None` when it is no such value.
pub fn name_option(names: &mut Names, option: &str, value: OsString) -> Option<()> {
    let value = value.into_string().ok().filter(|value| !value.is_empty())?;
    match option {
        "--guest-name" => names.guest = value,
        "--sound-name" => names.sound = value,
        "--sound-identity" => names.sound_identity = value,
        "--listening-ports" => names.listening_ports = Some(value),
        "--kernel-memory" => names.kernel_memory = Some(value),
        "--guest-programs" => names.guest_programs = Some(value),
        crate::told_ends::OPTION => names.told_of_ends = Some(value),
        "--service-user" => names.service_user = Some(value),
        _ => names.app_audio = Some(value),
    }
    Some(())
}

/// Has the guest processes leave as their ends are heard of from outside the container. The answer is why
/// nobody hears of them.
pub fn hear_of_ends(
    by: Option<&str>,
    guests: &'static crate::guests::Guests,
) -> Result<(), String> {
    let by = by.ok_or("whoever started this program does not listen for them")?;
    crate::told_ends::follow(by, |process| guests.leave_process(process))
        .map_err(|why| why.to_string())
}

/// Finds out whether this process can hear of the ends of the guest processes that run from `program`, for
/// [`name_arguments`] and [`while_inside`]: where setup had Windows tell of them. Nothing is there for it
/// otherwise.
pub fn find_whether_ends_are_told(names: &mut Names, program: &Path) {
    names.hears_ends = match dsx_setup::endings::notice_of(program) {
        Ok(_) => true,
        Err(why) => {
            eprintln!("a guest process that is ended from outside is not heard of before: {why}");
            false
        }
    };
}

/// Whether it can.
pub fn hears_ends(names: &Names) -> bool {
    names.hears_ends
}

/// The process that says of them.
pub fn told_of_ends(names: &Names) -> Option<String> {
    names.told_of_ends.clone()
}

/// Where the service says which programs the guest's processes run from.
pub fn guest_programs(names: &Names) -> Option<&str> {
    names.guest_programs.as_deref()
}

/// The options that give the same names to the run in the container.
pub fn name_arguments(names: &Names) -> Vec<String> {
    let mut given = Vec::new();
    for (option, name) in [
        ("--guest-name", &names.guest),
        ("--sound-name", &names.sound),
        ("--sound-identity", &names.sound_identity),
    ] {
        given.extend([option.to_owned(), name.clone()]);
    }
    if let Some(place) = &names.app_audio {
        given.extend(["--app-audio".to_owned(), place.clone()]);
    }
    if let Some(place) = &names.listening_ports {
        given.extend(["--listening-ports".to_owned(), place.clone()]);
    }
    if let Some(place) = &names.kernel_memory {
        given.extend(["--kernel-memory".to_owned(), place.clone()]);
    }
    if let Some(place) = &names.guest_programs {
        given.extend(["--guest-programs".to_owned(), place.clone()]);
    }
    if names.hears_ends {
        given.extend([
            crate::told_ends::OPTION.to_owned(),
            crate::told_ends::Ends::for_kernel(),
        ]);
    }
    if let Some(user) = &names.service_user {
        given.extend(["--service-user".to_owned(), user.clone()]);
    }
    given
}

/// Whether programs in the container see files of its own: they see the host's, and are kept from
/// the user's.
pub const OWN_FILES: bool = false;

/// The container has no folder of its own for the kernel's memory.
pub const KERNEL_MEMORY: Option<&str> = None;

/// The devices read no folder of the host in the container: the service names the apps' icons.
pub fn read_by_devices(_names: &Names) -> Option<&Path> {
    None
}

/// Windows was updated since setup saw that it waits before it lets a program be ended. So it is seen again,
/// once for each start until setup runs, beside the start.
fn try_an_end(program: std::path::PathBuf) {
    let tries = move || {
        match crate::told_ends::is_waited_for(&program) {
        Ok(true) => {}
        Ok(false) => eprintln!(
            "this Windows does not wait before it lets a program be ended: one that is ended while the \
             kernel works for it has the guest start again"
        ),
        Err(why) => eprintln!("whether Windows tells of ends could not be seen: {why}"),
    }
    };
    let _ = std::thread::Builder::new()
        .name("ends tried".into())
        .spawn(tries);
}

/// Runs `run` while a proxy that asks who the user is hears it from here, with the user's
/// rights, with the echo requests of the guest's programs sent from here, and with `localhost` while
/// listeners for the guest's servers are made here. With `ends`, the program that guest processes run from,
/// their ends are heard of here.
pub fn while_inside(
    container: &Container,
    localhost: bool,
    ends: Option<&Path>,
    run: impl FnOnce() -> std::io::Result<u32>,
) -> std::io::Result<u32> {
    let _signing = crate::sign::Signing::start(container)?;
    let _listeners = localhost
        .then(|| crate::localhost::Listeners::start(container))
        .transpose()?;
    let _echoes = crate::echoes::Echoes::start(container)?;
    let _ends = ends
        .map(|_| crate::told_ends::Ends::start(container))
        .transpose()?;
    if let Some(program) = ends.filter(|it| !dsx_setup::endings::is_tried(it)) {
        try_an_end(program.to_owned());
    }
    run()
}

/// Each pipe names the container it lets in itself.
pub fn let_connect(_container: &Container, _places: &[&str]) -> std::io::Result<()> {
    Ok(())
}

/// The container has the host itself keep the guest's connections and datagrams from the host's own
/// services. Of a connection Windows says nothing, so this process does, and an echo request it lets
/// through.
pub fn keeps() -> Option<dsx_kernel::guard::Keeps> {
    crate::contain::contained().then_some(dsx_kernel::guard::Keeps::Connections(
        dsx_kernel::networks::own_addresses,
    ))
}

/// The process outside the container makes the listeners at localhost, or this one in none.
pub fn opens() -> std::sync::Arc<dyn dsx_kernel::localhost::Opens> {
    crate::localhost::opens()
}

/// Calls `tell` whenever the event `dsx-kernel-memory-<process id>` is set. The thread only waits
/// for the event.
///
/// This process runs in its container, whose names are apart from the session's: what it calls
/// `Local\` is `\Sessions\<session>\AppContainerNamedObjects\<the container's SID>\`, with session
/// 0 when the host's service started it. A program outside does not find the event as `Local\` of
/// any session: it opens the whole name with `NtOpenEvent`.
pub fn tell_memory_when_asked(tell: Box<dyn Fn() + Send>) {
    when_asked("memory", tell);
}

/// Calls `tell` whenever the event `dsx-kernel-tasks-<process id>` is set, which is found as the one for
/// the memory is ([`tell_memory_when_asked`]).
#[cfg(feature = "settle-dump")]
pub fn tell_tasks_when_asked(tell: Box<dyn Fn() + Send>) {
    when_asked("tasks", tell);
}

/// Calls `tell` whenever the event `dsx-kernel-<what>-<process id>` is set.
fn when_asked(what: &str, tell: Box<dyn Fn() + Send>) {
    use windows_sys::Win32::Foundation::WAIT_OBJECT_0;
    use windows_sys::Win32::System::Threading::{CreateEventW, WaitForSingleObject, INFINITE};

    let name: Vec<u16> = format!("Local\\dsx-kernel-{what}-{}", std::process::id())
        .encode_utf16()
        .chain([0])
        .collect();
    // SAFETY: the name ends with a zero; the event resets itself and starts unset.
    let event = unsafe { CreateEventW(std::ptr::null(), 0, 0, name.as_ptr()) };
    if event.is_null() {
        eprintln!(
            "the {what} of the guest cannot be asked for: {}",
            std::io::Error::last_os_error()
        );
        return;
    }
    let event = event as usize;
    let told = std::thread::Builder::new()
        .name(format!("kernel {what} report"))
        .spawn(move || {
            // SAFETY: the handle stays open as long as the process.
            while unsafe { WaitForSingleObject(event as _, INFINITE) } == WAIT_OBJECT_0 {
                tell();
            }
        });
    if let Err(why) = told {
        eprintln!("the {what} of the guest cannot be asked for: {why}");
    }
}
