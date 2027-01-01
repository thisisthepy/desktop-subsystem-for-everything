use super::*;
use crate::admin::{app_key, FIRST};
use dsx_base::user::current_user_sid;

const WAIT: Duration = Duration::from_secs(60);

fn pipe(what: &str) -> String {
    format!(r"\\.\pipe\dsx-admin-{what}-{}", std::process::id())
}

/// The list of the service's own names the system, as which no test runs.
fn takes() -> String {
    TAKES.replace("SY", &current_user_sid().unwrap())
}

struct Nothing;

impl Work for Nothing {
    fn holds(&self, _: &str) -> Holds {
        Holds::default()
    }

    fn has(&self, _: &str, _: &str) -> bool {
        false
    }

    fn show(&self, user: &str, key: &str, _: &ShowApp) -> Result<Vec<String>, String> {
        Ok(vec![user.to_owned(), key.to_owned()])
    }

    fn keep(&self, _: &str, _: &BTreeSet<String>) -> Result<Vec<String>, String> {
        Ok(Vec::new())
    }

    fn all(&self, _: &str) -> BTreeSet<String> {
        BTreeSet::new()
    }
}

#[test]
fn x_fr41_windows_says_whose_program_asks() {
    let name = pipe("who");
    let mut callers = PipeCallers::bind_as(&name, &takes()).unwrap();
    let service = std::thread::spawn(move || serve(&mut callers, Arc::new(Nothing)));
    let connection = dsx_process::link_listener::connect(&name).unwrap();
    let mut asks = Asks::new(connection, "test", WAIT).unwrap();
    let asked = ShowApp {
        system: "ubuntu-26.04".into(),
        app: "vlc.desktop".into(),
        ..ShowApp::default()
    };
    let user = current_user_sid().unwrap();
    let key = app_key("ubuntu-26.04", "vlc.desktop");
    assert_eq!(asks.show(asked, WAIT), Ok(vec![user, key]));
    drop(asks);
    assert_eq!(service.join().unwrap(), Ok(()));
    assert!(FIRST > Duration::ZERO);
}

/// A user's pipe of that name is not the service's.
#[test]
fn x_fr41_a_pipe_that_somebody_else_made_is_not_believed() {
    assert!(TAKES.starts_with("O:SY"), "whoever asks looks for the system's");
    let name = pipe("false");
    let _callers = PipeCallers::bind_as(&name, &takes()).unwrap();
    let why = connect_to(&name, Keeper::Service)
        .err()
        .expect("the pipe was believed");
    assert_eq!(why.kind(), io::ErrorKind::PermissionDenied);
}

#[test]
fn x_fr41_a_subsystem_without_the_service_is_told_at_once() {
    let place = Place {
        service: "DsxNoSuchService",
        pipe: r"\\.\pipe\dsx-no-such-service",
        whose: "DSX",
    };
    let begun = Instant::now();
    assert!(ask(&place, "test", WAIT).is_err());
    assert!(begun.elapsed() < WAIT);
}

#[test]
fn x_fr41_what_is_counted_of_a_user_is_what_takes_room() {
    let folder = std::env::temp_dir().join(format!("dsx-admin-bytes-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&folder);
    std::fs::create_dir_all(folder.join("app/en-US")).unwrap();
    std::fs::write(folder.join("app/made.json"), [0; 10]).unwrap();
    std::fs::write(folder.join("app/en-US/App.exe.mui"), [0; 100]).unwrap();
    // A further name of a program that is there anyway.
    std::fs::write(folder.join("app/App.exe"), [0; 1000]).unwrap();
    assert_eq!(bytes_in(&folder), 110);
    std::fs::remove_dir_all(&folder).unwrap();
}
