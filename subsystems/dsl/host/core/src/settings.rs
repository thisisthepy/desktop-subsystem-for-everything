//! What DSX's settings app shows of DSL: every installed distribution, how it is, what it sees of
//! the host's folders, and its ports at the host's `localhost`. `dsl settings --json` says it once,
//! and with `--watch` again at each change, one line of JSON each time.
//!
//! The app changes something with a command (`dsl share`, `dsl port`, `dsl option`,
//! `dsl set-default`, `dsl features`, `dsl desktop`, `dsl install`, `dsl remove`, `dsl start`,
//! `dsl stop`, `dsl move`, `dsl limit`), and hears of it here like of any other change. Nothing here starts DSL or looks on a timer: the host says when a file of
//! the state is replaced ([`FolderWatch`]), and the service when a distribution or a port changed.
//! The kernel's disks are in folders below the ones watched, so what a distribution writes wakes
//! nobody.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::OnceLock;
use std::thread::JoinHandle;

use dsl_integration_protocol::{Distribution, DistributionState};
use dsx_files::file_share::FOLDERS;
use dsx_files::folder_watch::FolderWatch;
use dsx_protocol::host_api::types::GuestPort;
use serde_json::{json, Value};

use crate::choosing::default_id;
use crate::distros::{self, display_name, Processor};
use crate::install::{Computer, Host};
use crate::integration::shares::{Chosen, ALL_DRIVES};
use crate::integration::{is_sandbox, opener};
use crate::starting::Service;
use crate::{
    cuda_packages, desktops, disks, features, first_user, install, layout, limit, own_settings,
    ports, system_pieces, versions,
};
use dsx_files::lock::Lock;

/// What DSL says of itself, beside what is kept in the state.
#[derive(Debug, Clone, Default, PartialEq)]
struct Now {
    /// A program is starting DSL's service.
    starting: bool,
    /// DSL runs, and does not understand this program: it is of another version.
    unreachable: bool,
    /// How each distribution is; `None` while DSL does not run.
    distributions: Option<Vec<Distribution>>,
    /// Their ports; `None` while DSL does not run or did not say yet.
    ports: Option<Vec<GuestPort>>,
}

pub(crate) fn word(state: DistributionState) -> &'static str {
    match state {
        DistributionState::Starting => "starting",
        DistributionState::Running => "running",
        DistributionState::Stopping => "stopping",
        DistributionState::Stopped | DistributionState::Unspecified => "stopped",
    }
}

/// What DSL offers for this computer, how many bytes the install of each gets, and whether the rest comes
/// piece by piece. One that is a desktop is chosen among the desktops, not among the operating systems.
/// It is the same for as long as this program runs.
fn offered() -> &'static [(distros::Offered, u64, bool)] {
    static OFFERED: OnceLock<Vec<(distros::Offered, u64, bool)>> = OnceLock::new();
    OFFERED.get_or_init(|| {
        let with_size = |one: distros::Offered| {
            let pin = distros::pin(one.id, Processor::host())?;
            let way = Computer::default().in_pieces(&pin);
            let in_pieces = way.is_some();
            let download = way.map_or(pin.download, |way| system_pieces::download(&way));
            Some((one, download, in_pieces))
        };
        let all = distros::offered_on(Processor::host()).into_iter();
        all.filter(|one| !desktops::is_desktop(one.id))
            .filter_map(with_size)
            .collect()
    })
}

/// Everything, as one JSON object.
fn all(state: &Path, now: &Now) -> Value {
    let installed = install::read_installed(state);
    let ports = match &now.ports {
        Some(ports) => ports.clone(),
        None => ports::at_rest(state, installed.ids()),
    };
    let default = default_id(state);
    let one = |id: &String| {
        let known = now.distributions.iter().flatten().find(|one| one.id == *id);
        let how = match known {
            Some(one) => word(one.state()),
            // The one that is started first, as far as anybody can tell yet.
            None if now.starting && default.as_ref() == Some(id) => "starting",
            None => "stopped",
        };
        let chosen = Chosen::read(state, id);
        let shares: Vec<Value> = (std::iter::once(ALL_DRIVES).chain(FOLDERS))
            .map(|name| json!({ "name": name, "on": chosen.is_on(name, is_sandbox()) }))
            .collect();
        let folders: Vec<String> = (chosen.folders.iter())
            .map(|folder| folder.display().to_string())
            .collect();
        let ports: Vec<Value> = (ports.iter())
            .filter(|port| port.owner == *id)
            .map(|port| {
                json!({
                    "port": port.port,
                    "udp": port.udp,
                    "program": port.name,
                    "listening": port.listening,
                    "open": port.open,
                    "host_port": port.host_port,
                    "taken": port.taken,
                    "changeable": port.changeable,
                })
            })
            .collect();
        let (picked, values) = (
            own_settings::chosen(state, id),
            first_user::shown_settings(state, id),
        );
        let options: Vec<Value> = own_settings::in_app()
            .map(|setting| {
                json!({
                    "name": setting.name(),
                    "switch": setting.is_switch(),
                    "value": values.get(setting).unwrap_or_default(),
                    "chosen": picked.get(setting).is_some(),
                })
            })
            .collect();
        json!({
            "id": id,
            "name": display_name(id),
            "sandbox": is_sandbox(),
            "default": default.as_ref() == Some(id),
            "state": how,
            "problem": known.map(|one| one.problem.as_str()).unwrap_or_default(),
            "options": options,
            "shares": shares,
            "folders": folders,
            "ports": ports,
            "disks": disks::shown(known.map_or(&[], |one| &one.disks)),
            "features": features::shown(state, id),
            "desktops": desktops::shown(state, id, now.distributions.as_deref()),
            "location": layout::distribution(state, id).display().to_string(),
            // In bytes; none without one.
            "limit": limit::read(state, id).ok().flatten(),
            // One that has a user was in use before anybody could go through its first settings.
            "guided": layout::guided(state, Some(id)).exists() || values.default_user.is_some(),
        })
    };
    let offered = offered().iter();
    let offered = offered.filter(|(one, ..)| !installed.contains(one.id));
    let offered: Vec<Value> = offered
        .map(|(offered, download, in_pieces)| {
            json!({
                "id": offered.id,
                "name": offered.name,
                "default": offered.default,
                "download": download,
                // It comes piece by piece, and could be on this computer whole.
                "in_pieces": in_pieces,
                // What it begins with, and the desktops it can have.
                "first": one(&offered.id.to_owned()),
            })
        })
        .collect();
    json!({
        "version": versions::DSL,
        "unreachable": now.unreachable,
        "cuda": cuda_packages::shown(state),
        "instances": installed.distributions().map(one).collect::<Vec<_>>(),
        "offered": offered,
        // There was a distribution before, or the first settings were left for later.
        "guided": layout::guided(state, None).exists() || layout::installed(state).exists(),
        "offered_user": first_user::offered_name(),
    })
}

/// How everything is now, as one line.
pub fn once(state: &Path) -> String {
    let mut now = Now::default();
    let mut reach = || -> Result<(), String> {
        if let Some(mut watch) = opener::watch_distributions(state)? {
            now.distributions = watch.next();
        }
        if let Some(service) = Service::connect(state)? {
            now.ports = service.watch_ports()?.next();
        }
        Ok(())
    };
    if let Err(why) = reach() {
        eprintln!("dsl: {why}");
        now.unreachable = true;
    }
    all(state, &now).to_string()
}

/// The ports of the distribution `id`.
pub fn ports_of(state: &Path, id: &str) -> Result<Vec<GuestPort>, String> {
    let running = match Service::connect(state)? {
        Some(service) => service.watch_ports()?.next(),
        None => None,
    };
    let all = running.unwrap_or_else(|| ports::at_rest(state, &[id.to_owned()]));
    Ok(all.into_iter().filter(|port| port.owner == id).collect())
}

/// What wakes the watch.
enum News {
    /// A file of the state came, went or was replaced.
    Files,
    /// How DSL is was asked and is this.
    Dsl(fn(&mut Now)),
    Distributions(Vec<Distribution>),
    Ports(Vec<GuestPort>),
    /// Whoever reads the lines is gone.
    Over,
}

/// Writes a line to `out` now and each time anything changed, until `input` ends, as it does when
/// the program that reads the lines is gone however that ended.
pub fn watch(
    state: &Path,
    input: impl Read + Send + 'static,
    out: &mut dyn Write,
) -> Result<(), String> {
    // This program ends with the watch, and what still follows a service that runs ends with it.
    tell_changes(state, input, out).map(drop)
}

/// [`watch`], with the thread that follows the service. It ends by itself once the service does,
/// or at once when none runs.
fn tell_changes(
    state: &Path,
    mut input: impl Read + Send + 'static,
    out: &mut dyn Write,
) -> Result<JoinHandle<()>, String> {
    let (tell, news) = channel();
    let over = tell.clone();
    thread("input", move || {
        let mut bytes = [0; 64];
        while input.read(&mut bytes).is_ok_and(|count| count != 0) {}
        let _ = over.send(News::Over);
    })?;
    let (wake, woken) = channel();
    let (place, telling) = (state.to_owned(), tell.clone());
    let following = thread("service", move || follow(&place, &woken, &telling))?;
    let mut watched: Option<(Vec<PathBuf>, FolderWatch)> = None;
    let mut look = move || -> Result<(), String> {
        // A distribution's own folder comes and goes with it.
        let ids = install::read_installed(state);
        let own = (ids.ids().iter()).map(|id| layout::distribution(state, id));
        // There it is told that a feature came or went.
        let systems = (ids.ids().iter()).map(|id| layout::system(state, id));
        let systems = systems.filter(|system| system_pieces::is_in_pieces(system));
        let folders: Vec<PathBuf> = std::iter::once(state.to_owned())
            .chain(own)
            .chain(systems)
            .chain(cuda_packages::watched(state))
            .collect();
        if watched
            .as_ref()
            .is_none_or(|(before, _)| *before != folders)
        {
            let tell = tell.clone();
            let watch = FolderWatch::new(folders.clone(), move || {
                let _ = tell.send(News::Files);
            });
            let watch = watch.map_err(|why| format!("{}: {why}", state.display()))?;
            watched = Some((folders, watch));
        }
        Ok(())
    };
    look()?;

    // Until it is known whether DSL runs there is nothing to say.
    let (mut now, mut known, mut last) = (Now::default(), false, String::new());
    while let Ok(first) = news.recv() {
        for one in std::iter::once(first).chain(news.try_iter()) {
            match one {
                News::Over => return Ok(following),
                News::Files => {
                    look()?;
                    let _ = wake.send(());
                    continue;
                }
                News::Dsl(change) => change(&mut now),
                News::Distributions(distributions) => {
                    now.starting = false;
                    now.unreachable = false;
                    now.distributions = Some(distributions);
                }
                News::Ports(ports) => now.ports = Some(ports),
            }
            known = true;
        }
        if !known {
            continue;
        }
        let line = all(state, &now).to_string();
        if line != last {
            let written = writeln!(out, "{line}").and_then(|()| out.flush());
            // Nobody reads any more.
            if written.is_err() {
                return Ok(following);
            }
            last = line;
        }
    }
    Ok(following)
}

fn thread(name: &str, run: impl FnOnce() + Send + 'static) -> Result<JoinHandle<()>, String> {
    std::thread::Builder::new()
        .name(name.into())
        .spawn(run)
        .map_err(|why| why.to_string())
}

/// Follows the service whenever it runs. `woken` has word each time it may have started: as it
/// starts it replaces the file that says why it last ended.
fn follow(state: &Path, woken: &Receiver<()>, tell: &Sender<News>) {
    while woken.recv().is_ok() {
        while woken.try_recv().is_ok() {}
        loop {
            match follow_one(state, tell) {
                // It ended, and another may have begun meanwhile.
                Ok(true) => {}
                Ok(false) => break,
                Err(why) => {
                    eprintln!("dsl: {why}");
                    let _ = tell.send(News::Dsl(|now| {
                        *now = Now {
                            unreachable: true,
                            ..Now::default()
                        };
                    }));
                    break;
                }
            }
        }
    }
}

/// Follows the service that runs until it ends; `false` when none does.
fn follow_one(state: &Path, tell: &Sender<News>) -> Result<bool, String> {
    let mut watch = opener::watch_distributions(state)?;
    if watch.is_none() && wait_for_start(state, tell)? {
        watch = opener::watch_distributions(state)?;
    }
    let Some(watch) = watch else {
        let _ = tell.send(News::Dsl(|now| *now = Now::default()));
        return Ok(false);
    };
    let (place, telling) = (state.to_owned(), tell.clone());
    let ports = std::thread::Builder::new()
        .name("ports".into())
        .spawn(move || follow_ports(&place, &telling))
        .map_err(|why| why.to_string())?;
    for distributions in watch {
        let _ = tell.send(News::Distributions(distributions));
    }
    match ports.join() {
        Ok(done) => done.map(|()| true),
        Err(_) => Err("the distributions' ports are followed no more".to_owned()),
    }
}

fn follow_ports(state: &Path, tell: &Sender<News>) -> Result<(), String> {
    let mut service = Service::connect(state)?;
    // The distributions can be heard before the service takes requests.
    if service.is_none() && wait_for_start(state, tell)? {
        service = Service::connect(state)?;
    }
    if let Some(service) = service {
        let watch = service.watch_ports()?;
        for ports in watch {
            let _ = tell.send(News::Ports(ports));
        }
    }
    Ok(())
}

/// Sleeps while a program starts the service, which holds a file for that long. `false` when no
/// program did.
fn wait_for_start(state: &Path, tell: &Sender<News>) -> Result<bool, String> {
    if !state.is_dir() {
        return Ok(false);
    }
    let path = layout::starting(state);
    let failed = |why: std::io::Error| format!("{}: {why}", path.display());
    if Lock::take(&path).map_err(failed)?.is_some() {
        // It may have started between the two looks.
        return Ok(true);
    }
    let _ = tell.send(News::Dsl(|now| now.starting = true));
    drop(Lock::wait(&path).map_err(failed)?);
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use dsx_protocol::host_api::types::SetGuestPort;
    use std::sync::{Arc, Mutex};

    const UBUNTU: &str = "ubuntu-24.04";
    const ZORIN: &str = "zorin-18-core";

    /// The folder of a state with two distributions.
    fn two(name: &str) -> PathBuf {
        let state = std::env::temp_dir().join(format!("dsl-app-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&state);
        for id in [UBUNTU, ZORIN] {
            std::fs::create_dir_all(layout::distribution(&state, id)).unwrap();
        }
        std::fs::write(layout::installed(&state), format!("{UBUNTU}\n{ZORIN}\n")).unwrap();
        state
    }

    fn instance<'a>(all: &'a Value, id: &str) -> &'a Value {
        let instances = all["instances"].as_array().unwrap();
        instances.iter().find(|one| one["id"] == id).unwrap()
    }

    fn is_shared(all: &Value, id: &str, name: &str) -> bool {
        let shares = instance(all, id)["shares"].as_array().unwrap();
        let one = shares.iter().find(|one| one["name"] == name).unwrap();
        one["on"].as_bool().unwrap()
    }

    #[test]
    fn x_fr20_two_distributions_are_two_entries_and_one_keeps_its_folders() {
        let state = two("entries");
        let before = all(&state, &Now::default());
        assert_eq!(before["instances"].as_array().unwrap().len(), 2);
        assert_ne!(
            instance(&before, UBUNTU)["name"],
            instance(&before, ZORIN)["name"]
        );
        assert_eq!(instance(&before, ZORIN)["sandbox"], is_sandbox());
        let documents = is_shared(&before, UBUNTU, "Documents");
        let mut chosen = Chosen::default();
        chosen.set("Documents", !documents).unwrap();
        chosen.write(&state, UBUNTU).unwrap();
        let after = all(&state, &Now::default());
        assert_eq!(is_shared(&after, UBUNTU, "Documents"), !documents);
        assert_eq!(instance(&after, ZORIN), instance(&before, ZORIN));
        std::fs::remove_dir_all(state).unwrap();
    }

    #[test]
    fn x_fr20_what_can_be_installed_is_told_until_it_is() {
        let state = two("offered");
        let ids = |all: &Value| -> Vec<String> {
            let offered = all["offered"].as_array().unwrap().iter();
            offered
                .map(|one| {
                    assert!(one["download"].as_u64().unwrap() > 1 << 20, "{one}");
                    one["id"].as_str().unwrap().to_owned()
                })
                .collect()
        };
        let newest = "ubuntu-26.04".to_owned();
        let before = ids(&all(&state, &Now::default()));
        assert!(before.contains(&newest));
        assert!(!before.contains(&UBUNTU.to_owned()));
        std::fs::write(layout::installed(&state), format!("{newest}\n")).unwrap();
        let after = ids(&all(&state, &Now::default()));
        assert!(after.contains(&UBUNTU.to_owned()) && !after.contains(&newest));
        std::fs::remove_dir_all(state).unwrap();
    }

    #[test]
    fn x_fr39_a_desktop_is_not_among_the_operating_systems_to_choose_from() {
        let state = std::env::temp_dir().join(format!("dsl-app-{}-systems", std::process::id()));
        let _ = std::fs::remove_dir_all(&state);
        let offered = all(&state, &Now::default())["offered"].clone();
        let offered = offered.as_array().unwrap();
        let ids: Vec<_> = (offered.iter())
            .map(|one| one["id"].as_str().unwrap())
            .collect();
        assert_eq!(
            ids,
            ["ubuntu-26.04", "ubuntu-24.04", "debian-13", "fedora-45"]
        );
        // It is under each Ubuntu instead.
        #[cfg(target_arch = "x86_64")]
        for one in &offered[..2] {
            let desktops = one["first"]["desktops"].as_array().unwrap();
            assert!(desktops.iter().any(|desktop| desktop["id"] == ZORIN));
        }
        let _ = std::fs::remove_dir_all(&state);
    }

    #[test]
    fn x_fr20_the_first_settings_open_for_who_is_new_and_once() {
        let state = std::env::temp_dir().join(format!("dsl-app-{}-guided", std::process::id()));
        let _ = std::fs::remove_dir_all(&state);
        let now = || all(&state, &Now::default());
        assert_eq!(now()["guided"], false);
        // What an offered distribution begins with is told before it is installed.
        let offered = &now()["offered"][0];
        assert_eq!(offered["first"]["options"][0]["value"], "");
        assert!(!offered["first"]["desktops"].as_array().unwrap().is_empty());
        crate::commands::guided(&state, None).unwrap();
        assert_eq!(now()["guided"], true);
        std::fs::remove_dir_all(&state).unwrap();

        let state = two("guided");
        let now = |id: &str| instance(&all(&state, &Now::default()), id)["guided"].clone();
        assert_eq!(all(&state, &Now::default())["guided"], true);
        assert_eq!((now(UBUNTU), now(ZORIN)), (json!(false), json!(false)));
        crate::commands::guided(&state, Some(ZORIN)).unwrap();
        // One that was in use before has its user.
        crate::commands::set_default_user(&state, UBUNTU, "ana").unwrap();
        assert_eq!((now(UBUNTU), now(ZORIN)), (json!(true), json!(true)));
        std::fs::remove_dir_all(state).unwrap();
    }

    #[test]
    fn l_fr15_an_entry_says_where_its_files_are_and_the_most_they_may_take() {
        let state = two("storage");
        let before = all(&state, &Now::default());
        let own = layout::distribution(&state, UBUNTU).display().to_string();
        assert_eq!(instance(&before, UBUNTU)["location"], own);
        assert_eq!(instance(&before, UBUNTU)["limit"], Value::Null);
        limit::write(&state, UBUNTU, Some(50 << 30)).unwrap();
        let after = all(&state, &Now::default());
        assert_eq!(instance(&after, UBUNTU)["limit"], 50u64 << 30);
        assert_eq!(instance(&after, ZORIN)["limit"], Value::Null);
        std::fs::remove_dir_all(state).unwrap();
    }

    #[test]
    fn x_fr39_a_desktop_is_no_entry_of_its_own_and_sees_the_same_folders() {
        let state = two("desktops");
        let system = format!("{UBUNTU}+zorin-18-core");
        std::fs::create_dir_all(layout::distribution(&state, &system)).unwrap();
        let ids = format!("{UBUNTU}\n{ZORIN}\n{system}\n");
        std::fs::write(layout::installed(&state), ids).unwrap();
        let after = all(&state, &Now::default());
        assert_eq!(after["instances"].as_array().unwrap().len(), 2);
        let desktops = instance(&after, UBUNTU)["desktops"].as_array().unwrap();
        assert!(desktops
            .iter()
            .any(|one| one["system"] == system && one["added"] == true));
        let mut chosen = Chosen::read(&state, UBUNTU);
        chosen.set("Documents", false).unwrap();
        chosen.write(&state, UBUNTU).unwrap();
        assert!(!Chosen::read(&state, &system).is_on("Documents", false));
        assert!(Chosen::read(&state, ZORIN).is_on("Documents", false));
        std::fs::remove_dir_all(state).unwrap();
    }

    #[test]
    fn l_fr19_a_setting_is_shown_as_it_is_wherever_it_was_changed() {
        let state = two("options");
        let shown = |id: &str, name: &str| {
            let all = all(&state, &Now::default());
            let options = instance(&all, id)["options"].as_array().unwrap().clone();
            let one = options.into_iter().find(|one| one["name"] == name).unwrap();
            (one["value"].clone(), one["chosen"].clone())
        };
        let user = "default-user";
        // Nobody yet: the app offers to set them up.
        assert_eq!(shown(UBUNTU, user), (json!(""), json!(false)));
        let read = own_settings::Settings {
            default_user: Some("ana".into()),
            ..Default::default()
        };
        own_settings::keep_first(&state, UBUNTU, &read).unwrap();
        assert_eq!(shown(UBUNTU, user), (json!("ana"), json!(false)));
        crate::commands::set_default_user(&state, UBUNTU, "bo").unwrap();
        assert_eq!(shown(UBUNTU, user), (json!("bo"), json!(true)));
        assert_eq!(shown(ZORIN, user), (json!(""), json!(false)));
        std::fs::remove_dir_all(state).unwrap();
    }

    #[test]
    fn l_fr10_the_default_distribution_is_shown_and_changes_with_the_choice() {
        let state = two("default");
        let defaults = || {
            let all = all(&state, &Now::default());
            [UBUNTU, ZORIN].map(|id| instance(&all, id)["default"] == true)
        };
        assert_eq!(defaults(), [true, false]);
        crate::choosing::set_default(&state, ZORIN).unwrap();
        assert_eq!(defaults(), [false, true]);
        install::remove(&state, ZORIN).unwrap();
        assert_eq!(crate::choosing::default_id(&state).as_deref(), Some(UBUNTU));
        std::fs::remove_dir_all(state).unwrap();
    }

    #[test]
    fn x_fr20_a_removed_distribution_is_gone_with_its_values_alone() {
        let state = two("removed");
        let set = |id: &str| SetGuestPort {
            owner: id.into(),
            port: 8000,
            open: false,
            host_port: 0,
            udp: false,
        };
        ports::keep(&state, &set(UBUNTU)).unwrap();
        ports::keep(&state, &set(ZORIN)).unwrap();
        install::remove(&state, UBUNTU).unwrap();
        let after = all(&state, &Now::default());
        assert_eq!(after["instances"].as_array().unwrap().len(), 1);
        let ports = instance(&after, ZORIN)["ports"].as_array().unwrap();
        assert_eq!(ports.len(), 1);
        assert_eq!(ports[0]["open"], false);
        // Installed again it starts anew.
        std::fs::create_dir_all(layout::distribution(&state, UBUNTU)).unwrap();
        assert!(ports::at_rest(&state, &[UBUNTU.to_owned()]).is_empty());
        std::fs::remove_dir_all(state).unwrap();
    }

    #[test]
    fn x_fr20_an_entry_says_how_its_distribution_is() {
        let state = two("states");
        let one = |id: &str, state: DistributionState, problem: &str| Distribution {
            id: id.into(),
            state: state as i32,
            problem: problem.into(),
            disks: Vec::new(),
        };
        let now = Now {
            distributions: Some(vec![
                one(UBUNTU, DistributionState::Running, ""),
                one(ZORIN, DistributionState::Stopped, "no disk"),
            ]),
            ..Now::default()
        };
        let all_now = all(&state, &now);
        assert_eq!(instance(&all_now, UBUNTU)["state"], "running");
        assert_eq!(instance(&all_now, ZORIN)["state"], "stopped");
        assert_eq!(instance(&all_now, ZORIN)["problem"], "no disk");
        let starting = Now {
            starting: true,
            ..Now::default()
        };
        assert_eq!(
            instance(&all(&state, &starting), UBUNTU)["state"],
            "starting"
        );
        std::fs::remove_dir_all(state).unwrap();
    }

    /// Lines as whoever reads them gets them.
    struct Lines(Sender<Value>, Vec<u8>);

    impl Write for Lines {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.1.extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            let line = std::mem::take(&mut self.1);
            let line = serde_json::from_slice(&line).unwrap();
            self.0
                .send(line)
                .map_err(|_| std::io::ErrorKind::BrokenPipe.into())
        }
    }

    /// An input that goes on until its other end is dropped.
    struct Input(Arc<Mutex<Receiver<()>>>);

    impl Read for Input {
        fn read(&mut self, _: &mut [u8]) -> std::io::Result<usize> {
            Ok(usize::from(self.0.lock().unwrap().recv().is_ok()))
        }
    }

    #[test]
    fn x_fr20_what_changes_while_the_app_is_open_is_told_until_it_closes() {
        let state = two("watch");
        let (tells, told) = channel();
        let (open, input) = channel();
        let input = Input(Arc::new(Mutex::new(input)));
        let place = state.clone();
        let watching =
            std::thread::spawn(move || tell_changes(&place, input, &mut Lines(tells, Vec::new())));
        let mut heard = told.recv().unwrap();
        assert_eq!(instance(&heard, UBUNTU)["state"], "stopped");
        assert_eq!(instance(&heard, UBUNTU)["ports"], json!([]));

        // `dsl port` while DSL does not run.
        let set = SetGuestPort {
            owner: UBUNTU.into(),
            port: 8000,
            open: true,
            host_port: 9000,
            udp: true,
        };
        ports::keep(&state, &set).unwrap();
        while instance(&heard, UBUNTU)["ports"] == json!([]) {
            heard = told.recv().unwrap();
        }
        assert_eq!(instance(&heard, UBUNTU)["ports"][0]["host_port"], 9000);
        assert_eq!(instance(&heard, UBUNTU)["ports"][0]["udp"], true);
        assert_eq!(instance(&heard, ZORIN)["ports"], json!([]));

        install::remove(&state, UBUNTU).unwrap();
        while heard["instances"].as_array().unwrap().len() != 1 {
            heard = told.recv().unwrap();
        }
        drop(open);
        let following = watching.join().unwrap().unwrap();
        // The lines end with it, and nothing is told after that.
        assert!(told
            .iter()
            .all(|line| line["instances"].as_array().unwrap().len() == 1));
        // It looks into the folder until it ends.
        following.join().unwrap();
        std::fs::remove_dir_all(state).unwrap();
    }
}
