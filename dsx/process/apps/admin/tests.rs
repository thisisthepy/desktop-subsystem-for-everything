use super::*;
use dsx_transport::memory::connection_pair;
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::thread::JoinHandle;

const WAIT: Duration = Duration::from_secs(60);
const ANA: &str = "S-1-5-21-1-2-3-1001";
const BO: &str = "S-1-5-21-1-2-3-1002";

/// What a user has, in memory.
#[derive(Default)]
struct Fake {
    apps: Mutex<BTreeMap<String, BTreeMap<String, String>>>,
    room: Mutex<Holds>,
    /// Held by a test to have a request take until it lets go.
    slow: Mutex<()>,
    /// Hears of each request as it begins.
    begins: Mutex<Option<Sender<()>>>,
}

impl Work for Fake {
    fn holds(&self, _user: &str) -> Holds {
        *held(&self.room)
    }

    fn has(&self, user: &str, key: &str) -> bool {
        self.all(user).contains(key)
    }

    fn show(&self, user: &str, key: &str, asked: &ShowApp) -> Result<Vec<String>, String> {
        if let Some(begins) = &*held(&self.begins) {
            let _ = begins.send(());
        }
        drop(held(&self.slow));
        assert_ne!(asked.label, "panic");
        let mut apps = held(&self.apps);
        let own = apps.entry(user.to_owned()).or_default();
        own.insert(key.to_owned(), asked.label.clone());
        Ok(Vec::new())
    }

    fn keep(&self, user: &str, keys: &BTreeSet<String>) -> Result<Vec<String>, String> {
        if let Some(own) = held(&self.apps).get_mut(user) {
            own.retain(|key, _| keys.contains(key));
        }
        Ok(Vec::new())
    }

    fn all(&self, user: &str) -> BTreeSet<String> {
        let apps = held(&self.apps);
        let own = apps.get(user).into_iter().flatten();
        own.map(|(key, _)| key.clone()).collect()
    }
}

type Came = Option<(Box<dyn Connection>, Who)>;

struct Queue(Receiver<Came>, Sender<Came>);

impl Callers for Queue {
    fn next(
        &mut self,
        timeout: Option<Duration>,
    ) -> Result<(Box<dyn Connection>, Who), TransportError> {
        match self.0.recv_timeout(timeout.unwrap_or(WAIT)) {
            Ok(came) => came.ok_or(TransportError::Closed),
            Err(RecvTimeoutError::Timeout) => Err(TransportError::Timeout),
            Err(RecvTimeoutError::Disconnected) => Err(TransportError::Closed),
        }
    }

    fn closer(&self) -> Closer {
        let ends = self.1.clone();
        Closer::new(move || drop(ends.send(None)))
    }
}

struct Running {
    work: Arc<Fake>,
    door: Sender<Came>,
    service: JoinHandle<Result<(), TransportError>>,
}

impl Running {
    fn new() -> Self {
        let work = Arc::new(Fake::default());
        let (door, came) = channel();
        let (own, mut queue) = (Arc::clone(&work), Queue(came, door.clone()));
        let service = std::thread::spawn(move || serve(&mut queue, own));
        Self {
            work,
            door,
            service,
        }
    }

    fn connect(&self, user: &str) -> Box<dyn Connection> {
        let (ours, theirs) = connection_pair();
        let user = user.to_owned();
        let who: Who = Box::new(move || match &*user {
            "" => Err("nobody".to_owned()),
            _ => Ok(user),
        });
        self.door.send(Some((Box::new(theirs), who))).unwrap();
        Box::new(ours)
    }

    fn asks(&self, user: &str) -> Asks {
        Asks::new(self.connect(user), "test", WAIT).unwrap()
    }
}

fn app(system: &str, app: &str, label: &str) -> ShowApp {
    ShowApp {
        system: system.into(),
        app: app.into(),
        label: label.into(),
        ..ShowApp::default()
    }
}

fn keep(system: &str, apps: &[&str]) -> KeepApps {
    KeepApps {
        system: system.into(),
        apps: apps.iter().map(|app| (*app).to_owned()).collect(),
    }
}

fn keys(all: &[&str]) -> BTreeSet<String> {
    all.iter().map(|key| (*key).to_owned()).collect()
}

#[test]
fn x_fr41_what_is_asked_for_is_done_for_the_user_who_is_connected_alone() {
    let running = Running::new();
    let (mut ana, mut bo) = (running.asks(ANA), running.asks(BO));
    for asks in [&mut ana, &mut bo] {
        for system in ["ubuntu-26.04", "ubuntu-24.04"] {
            asks.show(
                app(system, "org.gnome.Calculator.desktop", "Calculator"),
                WAIT,
            )
            .unwrap();
        }
    }
    ana.show(app("ubuntu-26.04", "vlc.desktop", "VLC"), WAIT)
        .unwrap();
    // One system's list says nothing of another's, nor of another user's.
    ana.keep(keep("ubuntu-26.04", &["vlc.desktop"]), WAIT)
        .unwrap();
    let old = "ubuntu-24.04/org.gnome.Calculator.desktop";
    assert_eq!(
        running.work.all(ANA),
        keys(&[old, "ubuntu-26.04/vlc.desktop"])
    );
    assert_eq!(running.work.all(BO).len(), 2);
    ana.keep(keep("ubuntu-26.04", &[]), WAIT).unwrap();
    assert_eq!(running.work.all(ANA), keys(&[old]));
}

#[test]
fn x_fr41_the_service_ends_with_its_last_connection() {
    let running = Running::new();
    let (first, second) = (running.asks(ANA), running.asks(BO));
    drop(first);
    let mut second = second;
    second.show(app("a", "b", "B"), WAIT).unwrap();
    assert!(!running.service.is_finished());
    drop(second);
    assert_eq!(running.service.join().unwrap(), Ok(()));
}

#[test]
fn x_fr41_a_connection_that_asks_for_nothing_makes_way_for_the_users_next() {
    let running = Running::new();
    let silent = running.connect(ANA);
    let mut greeted = running.asks(ANA);
    let mut real = running.asks(ANA);
    // It waited for no time: the next one of the same user is there.
    assert_eq!(greeted.0.recv(Some(WAIT)), Err(TransportError::Closed));
    real.show(app("a", "b", "B"), WAIT).unwrap();
    // Another user's stays.
    let mut other = running.asks(BO);
    real.show(app("a", "c", "C"), WAIT).unwrap();
    other.show(app("a", "b", "B"), WAIT).unwrap();
    drop((silent, greeted, real, other));
    assert_eq!(running.service.join().unwrap(), Ok(()));
}

#[test]
fn x_fr41_what_is_being_done_is_finished_before_its_connection_makes_way() {
    let running = Running::new();
    let (begins, begun) = channel();
    *held(&running.work.begins) = Some(begins);
    let slow = held(&running.work.slow);
    let mut first = running.asks(ANA);
    std::thread::scope(|scope| {
        let asked = scope.spawn(move || {
            let done = first.show(app("a", "b", "B"), WAIT);
            (done, first.show(app("a", "c", "C"), WAIT))
        });
        begun.recv_timeout(WAIT).unwrap();
        let mut second = running.asks(ANA);
        drop(slow);
        let (done, next) = asked.join().unwrap();
        assert_eq!(done, Ok(Vec::new()));
        assert!(next.is_err());
        second.show(app("a", "c", "C"), WAIT).unwrap();
    });
    assert_eq!(running.work.all(ANA), keys(&["a/b", "a/c"]));
}

#[test]
fn x_fr41_a_request_that_cannot_be_changes_nothing() {
    let running = Running::new();
    let mut asks = running.asks(ANA);
    let long = "x".repeat(LONGEST_NAME + 1);
    let mut large = app("a", "b", "B");
    large.icon_png = vec![0; LARGEST_ICON + 1];
    let mut torn = app("a", "b", "B");
    torn.icon_png = b"\x89PNG\r\n\x1a\n".to_vec();
    let mut torn_small = app("a", "b", "B");
    torn_small.small_icon_png = b"no picture".to_vec();
    let refused = [
        app("", "b", "B"),
        app("a", "", "B"),
        app("..\\a", "b", "B"),
        app("a/b", "c", "B"),
        app("a", "..\\..\\b", "B"),
        app("a", "b/c", "B"),
        app("a", "b\nc", "B"),
        app("a", &long, "B"),
        app(&long, "b", "B"),
        app("a", "b", &long),
        large,
        torn,
        torn_small,
    ];
    for asked in refused {
        assert!(asks.show(asked.clone(), WAIT).is_err(), "{asked:?}");
    }
    let many = vec!["b"; MOST_APPS + 1];
    assert!(asks.keep(keep("a", &many), WAIT).is_err());
    assert!(asks.keep(keep("a/", &[]), WAIT).is_err());
    assert!(running.work.all(ANA).is_empty());
    // The connection is still good.
    asks.show(app("a", "b", "B"), WAIT).unwrap();
    // What is no request at all is refused as well.
    asks.0.send(&[0xff; 40]).unwrap();
    assert!(matches!(
        Asks::answered(&mut *asks.0, WAIT),
        Ok(Body::Answer(answer)) if !answer.refused.is_empty()
    ));
}

#[test]
fn x_fr41_a_user_has_no_more_than_there_is_room_for() {
    let running = Running::new();
    *held(&running.work.room) = Holds {
        apps: MOST_APPS - 1,
        bytes: 0,
    };
    let mut asks = running.asks(ANA);
    asks.show(app("a", "last", "Last"), WAIT).unwrap();
    assert!(asks.show(app("a", "more", "More"), WAIT).is_err());
    *held(&running.work.room) = Holds {
        apps: 1,
        bytes: MOST_BYTES,
    };
    assert!(asks.show(app("a", "more", "More"), WAIT).is_err());
    assert_eq!(running.work.all(ANA), keys(&["a/last"]));
}

#[test]
fn x_fr41_a_request_that_fails_inside_ends_its_own_connection_alone() {
    let running = Running::new();
    let (mut ana, mut bo) = (running.asks(ANA), running.asks(BO));
    assert!(ana.show(app("a", "b", "panic"), WAIT).is_err());
    bo.show(app("a", "b", "B"), WAIT).unwrap();
    drop((ana, bo));
    assert_eq!(running.service.join().unwrap(), Ok(()));
}

#[test]
fn x_fr41_a_program_of_nobody_known_is_refused() {
    let running = Running::new();
    assert!(Asks::new(running.connect(""), "test", WAIT).is_err());
    assert_eq!(running.service.join().unwrap(), Ok(()));
}

#[test]
fn x_fr28_a_program_of_another_definition_is_told_why_it_is_refused() {
    let running = Running::new();
    let mut connection = running.connect(ANA);
    let mut other = hello("older");
    other.schema_hash[0] ^= 1;
    connection.send(&encode(Body::Hello(other))).unwrap();
    let answer = Asks::answered(&mut *connection, WAIT).unwrap();
    assert!(matches!(answer, Body::HelloAnswer(it) if it.refused.contains("older")));
    assert_eq!(running.service.join().unwrap(), Ok(()));
}
