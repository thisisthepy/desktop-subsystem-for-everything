//! Which ports of each distribution the host's programs reach at the host's `localhost`.
//!
//! A port is of TCP or of UDP, and is open until the user closes it, and has the same number on the host until the user
//! gives it another. What was chosen is kept in the distribution's folder of the state, by the
//! port, and goes with the distribution. The process of each kernel opens and closes the ports: this
//! service tells it the rule when it connects and at each change, and hears from it where the
//! distributions' programs listen. Nothing here waits on a timer.
//!
//! This is the host's way to the distributions' servers alone. A distribution's program is offered
//! no way to those of the host's `localhost`, and cannot change a choice: only the user's programs
//! outside the kernel's container reach the service's place ([`crate::service`]).

use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use dsx_api::guest_ports::{asked, rows, rule, Choice, Choices, Listener, Port, Whose};
use dsx_process::link_listener::{Carries, LinkListener};
use dsx_protocol::host_api::types::{
    envelope::Body, Envelope, GuestPort, GuestPorts, ListeningPort, LocalhostPorts, SetGuestPort,
};
use dsx_protocol::{kernel_memory, listening_ports};
use dsx_transport::accept_wait::accept_until_stopped;
use dsx_transport::{Closer, Connection, FrameSender, Stop, TransportError};

use crate::channels::{self, Caller};
use crate::kernels::Guest;
use crate::layout;
use crate::parts::{ForKernel, Given, Part, Running};

/// What a port is until the user says otherwise.
pub const OPEN_BY_DEFAULT: bool = true;

fn say(what: &str) {
    eprintln!("dsl-hostd: {what}");
}

fn build() -> String {
    crate::service::build()
}

/// A line for each port: its number, with `/udp` for one of UDP, `on` or `off`, and the host's port when
/// it is another.
fn to_text(choices: &Choices, id: &str) -> String {
    let line = |(port, choice): (Port, Choice)| {
        let on = if choice.open { "on" } else { "off" };
        match choice.host_port {
            Some(host_port) => format!("{port} {on} {host_port}\n"),
            None => format!("{port} {on}\n"),
        }
    };
    choices.of(id).map(line).collect()
}

/// What `text` says for `id`. A line this build does not know is left out.
fn parse(text: &str, id: &str, choices: &mut Choices) {
    for line in text.lines() {
        let words: Vec<&str> = line.split(' ').collect();
        let (port, on, host_port) = match words.as_slice() {
            [port, on] => (port, on, None),
            [port, on, host_port] => (port, on, Some(host_port)),
            _ => continue,
        };
        let (Ok(port), Some(open)) = (port.parse::<Port>(), on_or_off(on)) else {
            continue;
        };
        let host_port = host_port.and_then(|port| port.parse().ok());
        let host_port = host_port.filter(|other| ![0, port.number].contains(other));
        choices.set(id, port, Choice { open, host_port }, OPEN_BY_DEFAULT);
    }
}

/// `on` or `off`, as the command and the file have it.
pub fn on_or_off(word: &str) -> Option<bool> {
    match word {
        "on" => Some(true),
        "off" => Some(false),
        _ => None,
    }
}

/// What the user chose for these distributions.
pub fn read(state: &Path, ids: &[String]) -> Choices {
    let mut choices = Choices::default();
    for id in ids {
        let text = std::fs::read_to_string(layout::ports(state, id)).unwrap_or_default();
        parse(&text, id, &mut choices);
    }
    choices
}

/// Keeps what `set` asks for its distribution. The service does it while it runs
/// ([`Ports::set`]), so that it takes effect at once.
pub fn keep(state: &Path, set: &SetGuestPort) -> Result<(), String> {
    let (port, choice) = asked(set)?;
    let mut choices = read(state, std::slice::from_ref(&set.owner));
    choices.set(&set.owner, port, choice, OPEN_BY_DEFAULT);
    write(state, &set.owner, &choices)
}

fn write(state: &Path, id: &str, choices: &Choices) -> Result<(), String> {
    let path = layout::ports(state, id);
    dsx_files::file_write::replace_on_disk(&path, to_text(choices, id).as_bytes(), "new")
        .map_err(|why: io::Error| format!("{}: {why}", path.display()))
}

/// The changed ports of these distributions while no program of theirs runs.
pub fn at_rest(state: &Path, ids: &[String]) -> Vec<GuestPort> {
    rows([], &read(state, ids), OPEN_BY_DEFAULT, |_| String::new())
}

/// The ports of the distributions while DSL runs.
pub struct Ports {
    state: PathBuf,
    now: Mutex<Now>,
}

#[derive(Default)]
struct Now {
    distributions: Vec<String>,
    choices: Choices,
    /// By the number of the kernel that says so.
    listening: BTreeMap<u64, Vec<ListeningPort>>,
    /// Tells the process of each kernel the rule, once that is there.
    kernels: BTreeMap<u64, Box<dyn FrameSender>>,
    watches: BTreeMap<u64, Box<dyn FrameSender>>,
    last_watch: u64,
}

impl Now {
    fn rule(&self) -> LocalhostPorts {
        let chosen = (self.choices.iter())
            .map(|(id, port, choice)| (Whose::Group(id.to_owned()), port, choice));
        rule(chosen, OPEN_BY_DEFAULT)
    }

    fn tell_kernels(&mut self) {
        let rule = self.rule();
        self.kernels.retain(|_, kernel| {
            let told = kernel_memory::tell_localhost_ports(&mut **kernel, rule.clone());
            if let Err(why) = &told {
                say(&format!("the ports at localhost stay as they were: {why}"));
            }
            told.is_ok()
        });
    }
}

fn frame(ports: Vec<GuestPort>) -> Vec<u8> {
    dsx_protocol::host_api::encode(&Envelope {
        body: Some(Body::GuestPorts(GuestPorts { ports })),
    })
}

impl Ports {
    pub fn new(state: &Path, distributions: &[String]) -> Ports {
        Ports {
            state: state.to_owned(),
            now: Mutex::new(Now {
                distributions: distributions.to_vec(),
                choices: read(state, distributions),
                ..Now::default()
            }),
        }
    }

    fn now(&self) -> MutexGuard<'_, Now> {
        self.now.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// These are the distributions from now on.
    pub fn set_installed(&self, distributions: &[String]) {
        self.change(|now| {
            now.distributions = distributions.to_vec();
            now.choices = read(&self.state, distributions);
            now.tell_kernels();
        });
    }

    /// Every port of the distributions: where their programs listen, and what the user changed.
    fn rows(&self, now: &Now) -> Vec<GuestPort> {
        let listeners = (now.listening.values().flatten())
            // What is in no distribution is DSL's own.
            .filter(|one| now.distributions.contains(&one.group))
            .filter_map(|one| {
                Some(Listener {
                    port: u16::try_from(one.port).ok()?,
                    udp: one.udp,
                    owner: one.group.clone(),
                    name: one.program.clone(),
                    at_localhost: one.at_localhost,
                    taken: one.localhost_taken,
                })
            });
        rows(listeners, &now.choices, OPEN_BY_DEFAULT, |_| String::new())
    }

    /// Makes `change`, and tells each watch when the ports are not as they were.
    fn change<T>(&self, change: impl FnOnce(&mut Now) -> T) -> T {
        let mut now = self.now();
        let before = self.rows(&now);
        let done = change(&mut now);
        let ports = self.rows(&now);
        if ports != before {
            let frame = frame(ports);
            now.watches.retain(|_, watch| watch.send(&frame).is_ok());
        }
        done
    }

    /// Opens or closes a port at once, and keeps it so.
    pub fn set(&self, set: &SetGuestPort) -> Result<(), String> {
        let (port, choice) = asked(set)?;
        self.change(|now| {
            if !now.distributions.contains(&set.owner) {
                return Err(format!("{} is not installed", set.owner));
            }
            let mut choices = now.choices.clone();
            choices.set(&set.owner, port, choice, OPEN_BY_DEFAULT);
            write(&self.state, &set.owner, &choices)?;
            now.choices = choices;
            now.tell_kernels();
            Ok(())
        })
    }

    /// Tells `watch` every port, now and at every change, until [`Ports::unwatch`] is given the
    /// number this returns.
    pub fn watch(&self, mut watch: Box<dyn FrameSender>) -> Result<u64, TransportError> {
        let mut now = self.now();
        watch.send(&frame(self.rows(&now)))?;
        now.last_watch += 1;
        let number = now.last_watch;
        now.watches.insert(number, watch);
        Ok(number)
    }

    pub fn unwatch(&self, number: u64) {
        self.now().watches.remove(&number);
    }

    /// The process of the kernel `number` says where its guest's programs listen, until it ends.
    fn hear(&self, number: u64, connection: Box<dyn Connection>) {
        let mut heard = |listening| {
            self.change(|now| drop(now.listening.insert(number, listening)));
        };
        listening_ports::hear(connection, &build(), &mut heard, &say);
        self.change(|now| drop(now.listening.remove(&number)));
    }

    /// The process of the kernel `number` is told the rule, now and at each change, until it ends.
    fn tell(&self, number: u64, mut connection: Box<dyn Connection>) {
        if let Err(why) = kernel_memory::accept(&mut *connection, &build()) {
            return say(&format!(
                "the kernel is not told the ports at localhost: {why}"
            ));
        }
        let Some(sender) = connection.try_clone_sender() else {
            return say("the kernel's connection for the ports is of one way");
        };
        {
            let mut now = self.now();
            now.kernels.insert(number, sender);
            now.tell_kernels();
        }
        // It says nothing: this ends with the kernel's process.
        while connection.recv(None).is_ok() {}
        self.now().kernels.remove(&number);
    }
}

/// The two channels of each kernel's process for its ports.
#[derive(Default)]
pub struct Channels(Option<(PathBuf, Arc<Ports>)>);

impl Channels {
    fn listen(
        place: &str,
        serve: impl Fn(Box<dyn Connection>) + Send + 'static,
    ) -> Result<Closer, String> {
        let mut listener: LinkListener = channels::bind(place, Carries::Frames, Caller::Guest)?;
        let stop = Stop::new();
        let over = stop.clone();
        // The kernel's process connects once, as it starts, so it needs no thread apart.
        let run = move || {
            let lost = |why: &TransportError| {
                if *why != TransportError::Closed {
                    say(&format!("the kernel's ports are not heard: {why}"));
                }
            };
            // A failure that ends it was said by `lost`.
            let _ = accept_until_stopped(&mut listener, &over, lost, |connection, _hold| {
                serve(connection);
            });
        };
        std::thread::Builder::new()
            .name("ports".into())
            .spawn(run)
            .map_err(|why| why.to_string())?;
        Ok(Closer::new(move || stop.stop()))
    }
}

impl Part for Channels {
    fn name(&self) -> &'static str {
        "ports"
    }

    fn prepare(&mut self, running: &Running<'_>) -> Result<Given, String> {
        self.0 = Some((running.state.to_owned(), Arc::clone(&running.ports)));
        Ok(Given::default())
    }

    fn for_kernel(&self, guest: &Guest) -> Result<ForKernel, String> {
        let (state, ports) = self.0.as_ref().ok_or("it is not prepared")?;
        let number = guest.number;
        let [heard, rule] = ["listening-ports", "localhost-ports"]
            .map(|name| channels::link_of(state, number, name));
        let mut own = ForKernel::default();
        let hears = Arc::clone(ports);
        own.at_end
            .close(Channels::listen(&heard, move |connection| {
                hears.hear(number, connection);
            })?);
        let tells = Arc::clone(ports);
        own.at_end.close(Channels::listen(&rule, move |connection| {
            tells.tell(number, connection);
        })?);
        own.given.arguments = ["--listening-ports", &heard, "--kernel-memory", &rule]
            .map(str::to_owned)
            .to_vec();
        Ok(own)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dsx_protocol::host_api::{client_connect, decode, local_hello, types::Role};
    use dsx_transport::memory::connection_pair;

    const UBUNTU: &str = "ubuntu-24.04";
    const ZORIN: &str = "zorin-18-core";

    fn state(name: &str) -> PathBuf {
        let state = std::env::temp_dir().join(format!("dsl-ports-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&state);
        state
    }

    fn two() -> Vec<String> {
        [UBUNTU, ZORIN].map(str::to_owned).to_vec()
    }

    fn set(owner: &str, port: u32, open: bool, host_port: u32) -> SetGuestPort {
        SetGuestPort {
            owner: owner.into(),
            port,
            open,
            host_port,
            udp: false,
        }
    }

    fn listens(group: &str, port: u32, program: &str) -> ListeningPort {
        ListeningPort {
            port,
            group: group.into(),
            program: program.into(),
            at_localhost: true,
            ..ListeningPort::default()
        }
    }

    /// The kernel's end of a channel: it says the handshake, as its process does.
    fn kernel(serve: impl FnOnce(Box<dyn Connection>) + Send + 'static) -> Box<dyn Connection> {
        let (mut ours, theirs) = connection_pair();
        std::thread::spawn(move || serve(Box::new(theirs)));
        let hello = local_hello(Role::Client, "kernel");
        client_connect(&mut ours, &hello, std::time::Duration::from_secs(10)).unwrap();
        Box::new(ours)
    }

    fn rule_of(connection: &mut Box<dyn Connection>) -> LocalhostPorts {
        match decode(&connection.recv(None).unwrap()).unwrap().body {
            Some(Body::LocalhostPorts(rule)) => rule,
            other => panic!("{other:?}"),
        }
    }

    fn rows_of(connection: &mut dyn Connection) -> Vec<GuestPort> {
        match decode(&connection.recv(None).unwrap()).unwrap().body {
            Some(Body::GuestPorts(told)) => told.ports,
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn l_fr20_a_ports_choice_reaches_the_kernel_at_once_and_is_kept() {
        let state = state("kept");
        let ports = Arc::new(Ports::new(&state, &two()));
        let telling = Arc::clone(&ports);
        let mut kernel = kernel(move |connection| telling.tell(1, connection));
        let rule = rule_of(&mut kernel);
        assert!(rule.open_by_default && rule.ports.is_empty());

        ports.set(&set(UBUNTU, 8000, false, 0)).unwrap();
        let rule = rule_of(&mut kernel);
        assert!(rule.open_by_default);
        assert_eq!(rule.ports.len(), 1);
        assert_eq!(
            (rule.ports[0].group.as_str(), rule.ports[0].port),
            (UBUNTU, 8000)
        );
        assert!(!rule.ports[0].open);

        ports.set(&set(UBUNTU, 8000, true, 9000)).unwrap();
        let rule = rule_of(&mut kernel);
        assert_eq!((rule.ports[0].open, rule.ports[0].host_port), (true, 9000));

        // DSL starts again: the other number is still the port's.
        let again = Ports::new(&state, &two());
        assert_eq!(again.now().rule(), rule);
        // As it was at first nothing is kept for it.
        again.set(&set(UBUNTU, 8000, true, 0)).unwrap();
        assert!(read(&state, &two()).is_empty());
        std::fs::remove_dir_all(state).unwrap();
    }

    #[test]
    fn l_fr20_one_distributions_ports_are_not_the_others() {
        let state = state("apart");
        let ports = Ports::new(&state, &two());
        ports.set(&set(UBUNTU, 3000, false, 0)).unwrap();
        ports.set(&set(ZORIN, 3000, true, 3001)).unwrap();
        ports.change(|now| {
            // Each on a kernel of its own.
            now.listening = [
                (1, vec![listens(UBUNTU, 3000, "node")]),
                (2, vec![listens(ZORIN, 3000, "node")]),
            ]
            .into();
        });
        let of = |id: &str| {
            let all = ports.rows(&ports.now());
            let mut own = all.into_iter().filter(|row| row.owner == id);
            let row = own.next().unwrap();
            assert!(own.next().is_none());
            (row.open, row.host_port)
        };
        assert_eq!(of(UBUNTU), (false, 3000));
        assert_eq!(of(ZORIN), (true, 3001));

        // One that is removed takes its choices with it.
        std::fs::remove_dir_all(layout::distribution(&state, UBUNTU)).unwrap();
        let rest = at_rest(&state, &two());
        assert_eq!(rest.len(), 1);
        assert_eq!(rest[0].owner, ZORIN);
        std::fs::remove_dir_all(state).unwrap();
    }

    #[test]
    fn l_fr20_a_port_is_listed_while_its_server_runs_and_after_that_when_it_was_changed() {
        let state = state("listed");
        let ports = Arc::new(Ports::new(&state, &two()));
        let (mut ours, theirs) = connection_pair();
        let number = ports.watch(theirs.try_clone_sender().unwrap()).unwrap();
        assert!(rows_of(&mut ours).is_empty());

        // The kernel's own programs are in no distribution, and not shown.
        let hearing = Arc::clone(&ports);
        let mut kernel = kernel(move |connection| hearing.hear(1, connection));
        let mut says = |ports: Vec<ListeningPort>| {
            let body =
                Body::ListeningPorts(dsx_protocol::host_api::types::ListeningPorts { ports });
            let envelope = Envelope { body: Some(body) };
            let frame = dsx_protocol::host_api::encode(&envelope);
            kernel.send(&frame).unwrap();
        };
        says(vec![
            listens(UBUNTU, 8000, "python3"),
            listens("", 22, "init"),
        ]);
        let rows = rows_of(&mut ours);
        assert_eq!(rows.len(), 1);
        assert_eq!((rows[0].port, rows[0].name.as_str()), (8000, "python3"));
        assert!(rows[0].listening && rows[0].open && !rows[0].taken);

        // A program of the host has the port.
        let taken = ListeningPort {
            localhost_taken: true,
            ..listens(UBUNTU, 8000, "python3")
        };
        says(vec![taken]);
        assert!(rows_of(&mut ours)[0].taken);

        ports.set(&set(UBUNTU, 8000, false, 0)).unwrap();
        assert!(!rows_of(&mut ours)[0].open);
        says(Vec::new());
        let rows = rows_of(&mut ours);
        assert!(!rows[0].listening && !rows[0].open && rows[0].changeable);
        // Changed back it has nothing to be listed for.
        ports.set(&set(UBUNTU, 8000, true, 0)).unwrap();
        assert!(rows_of(&mut ours).is_empty());

        ports.unwatch(number);
        assert!(ports.now().watches.is_empty());
        std::fs::remove_dir_all(state).unwrap();
    }

    #[test]
    fn l_fr20_a_port_that_is_none_or_of_nobody_is_refused() {
        let state = state("refused");
        let ports = Ports::new(&state, &two());
        assert!(ports.set(&set("debian", 80, false, 0)).is_err());
        assert!(ports.set(&set(UBUNTU, 0, false, 0)).is_err());
        assert!(ports.set(&set(UBUNTU, 70_000, false, 0)).is_err());
        assert!(ports.set(&set(UBUNTU, 80, true, 70_000)).is_err());
        assert!(!layout::ports(&state, UBUNTU).exists());
    }

    #[test]
    fn l_fr20_what_the_file_has_is_what_was_chosen() {
        let state = state("file");
        keep(&state, &set(UBUNTU, 8000, true, 9000)).unwrap();
        keep(&state, &set(UBUNTU, 80, false, 0)).unwrap();
        let path = layout::ports(&state, UBUNTU);
        let text = std::fs::read_to_string(&path).unwrap();
        assert_eq!(text, "80 off\n8000 on 9000\n");
        // One of UDP by the same number is another.
        let udp = SetGuestPort {
            udp: true,
            ..set(UBUNTU, 80, true, 5080)
        };
        keep(&state, &udp).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert_eq!(text, "80 off\n80/udp on 5080\n8000 on 9000\n");
        // A line of a later build, or one that is spoilt, is left out.
        std::fs::write(&path, format!("{text}x on\n1 maybe\n0 off\n1/x off\n")).unwrap();
        let kept = read(&state, &two());
        assert_eq!(kept.of(UBUNTU).count(), 3);
        assert_eq!(kept.get(UBUNTU, 80).map(|it| it.open), Some(false));
        std::fs::remove_dir_all(state).unwrap();
    }
}
