//! What a distribution's units run: `dsl-integration open`, `start <program> [<argument>]...`,
//! `sound`, `session`, `folder <user> [anew]`, `installed` and `starts`. By the names of
//! `dsl_integration::browser` it opens a link for a program of the distribution, and as `dsl-path` it converts a path.

use std::process::ExitCode;

#[cfg(target_os = "linux")]
fn main() -> ExitCode {
    let mut words: Vec<std::ffi::OsString> = std::env::args_os().collect();
    let started_as = (!words.is_empty()).then(|| words.remove(0));
    if dsl_integration::path::is_called(started_as.as_deref()) {
        return ended(
            dsl_integration::path::NAME,
            dsl_integration::path::main(&words),
        );
    }
    if let Some(name) = dsl_integration::links::name(started_as.as_deref()) {
        return ended(name, dsl_integration::links::main(name, &words));
    }
    let done = match words
        .split_first()
        .map(|(word, rest)| (word.to_str(), rest))
    {
        Some((Some("open"), [])) => dsl_integration::open::main(),
        Some((Some("start"), line)) => dsl_integration::open::session(line),
        Some((Some("sound"), [])) => sound(),
        Some((Some("session"), [])) => dsl_integration::session::relay::main(),
        Some((Some("folder"), [user, anew @ ..])) => {
            dsl_integration::session::prepare::lay_out_for(
                &user.to_string_lossy(),
                anew == [std::ffi::OsStr::new("anew")],
            )
        }
        Some((Some("installed"), [])) => {
            dsl_integration::installed::main();
            Ok(())
        }
        Some((Some("starts"), not_these)) => dsl_integration::starts::main(not_these),
        _ => Err(
            "usage: dsl-integration open | start <program> [<argument>]... | sound | session | \
             folder <user> [anew] | installed | starts [<unit>]..."
                .into(),
        ),
    };
    ended("dsl-integration", done)
}

#[cfg(target_os = "linux")]
fn ended(name: &str, done: Result<(), String>) -> ExitCode {
    match done {
        Ok(()) => ExitCode::SUCCESS,
        Err(why) => {
            eprintln!("{name}: {why}");
            ExitCode::FAILURE
        }
    }
}

/// Serves the apps that connect to the socket systemd listens on, and ends with the last one:
/// systemd starts this program again for the next.
#[cfg(target_os = "linux")]
fn sound() -> Result<(), String> {
    use dsl_integration::session::relay::{passed, until_the_last};
    use dsl_integration::sound::server::{Host, Server};

    fn link(name: &str) -> Result<Box<dyn dsx_transport::Connection>, String> {
        dsx_transport::host_link::link(name)
            .map_err(|error| error.to_string())?
            .map(dsx_transport::host_link::framed)
            .ok_or_else(|| format!("the kernel has no {name} of the host's"))
    }

    let listeners = passed()?;
    // The guest's first program says which one this is as it starts it.
    let distribution = std::fs::read_to_string("/run/dsl/id").unwrap_or_default();
    let host = Host {
        sound: || link("audio"),
        apps: || link(dsl_integration_protocol::SOUND_LINK),
    };
    let server = Server::new(host, distribution.trim());
    server.follow_speakers();
    until_the_last(&listeners, move |socket, _| server.serve(socket))
}

#[cfg(not(target_os = "linux"))]
fn main() -> ExitCode {
    eprintln!("dsl-integration is a program of DSL's Linux guest, and runs only there");
    ExitCode::FAILURE
}
