//! One window of the host for each window of the distributions' apps, with input, the clipboard
//! and the input method.
//!
//! A compositor in each distribution hands its apps' windows over a connection of its own
//! ([`guests`]), and this side makes them windows of the host's desktop. On a Linux host the
//! apps' GPU buffers come beside it as they are ([`buffer_link`]) and go to the host's Wayland, and
//! where no GPU draws the pictures do that the guest drew in memory it shares. On a
//! Windows host the service hands the connections to a program of the user's desktop (`dsl-wm`),
//! which reads the apps' own memory and has a program for each app's windows, and a renderer for what
//! the apps draw with the GPU.

#[cfg(windows)]
#[path = "windows/app_window.mingw.rs"]
pub mod app_window;
#[cfg(target_os = "linux")]
#[path = "windows/buffer_link.linux.rs"]
pub mod buffer_link;
pub mod clips;
#[cfg(any(windows, target_os = "linux"))]
mod drag;
#[cfg(windows)]
#[path = "windows/drags.mingw.rs"]
mod drags;
pub mod guests;
#[cfg(windows)]
#[path = "windows/handed.mingw.rs"]
mod handed;
#[cfg(windows)]
mod input_link;
#[cfg(windows)]
#[path = "windows/loans.mingw.rs"]
mod loans;
#[cfg(windows)]
mod memory;
#[cfg(windows)]
#[path = "windows/names.mingw.rs"]
pub mod names;
#[cfg(windows)]
#[path = "windows/of_program.mingw.rs"]
pub mod of_program;
pub mod paths;
#[cfg(windows)]
#[path = "windows/program.mingw.rs"]
pub mod program;
#[cfg(windows)]
#[path = "windows/renderers.mingw.rs"]
mod renderers;
#[cfg(windows)]
#[path = "windows/service.mingw.rs"]
mod service;
#[cfg(any(windows, target_os = "linux"))]
mod tasks;
#[cfg(target_os = "linux")]
#[path = "windows/wayland.linux.rs"]
mod wayland;
#[cfg(windows)]
#[path = "windows/wm.mingw.rs"]
pub mod wm;

#[cfg(windows)]
pub use service::Windows;

#[cfg(target_os = "linux")]
pub use host::Windows;

#[cfg(target_os = "linux")]
mod host {
    use std::path::Path;
    use std::sync::{mpsc, Arc};

    use dsl_base_protocol::{BUFFERS_LINK, PICTURES_LINK, WINDOWS_LINK};
    use dsx_process::link_listener::Carries;
    use dsx_transport::Stop;

    use super::buffer_link::Buffers;
    use super::guests;
    use super::paths::Paths;
    use super::wayland::{door, Door, Event, Screen};
    use crate::channels::{self, Caller};
    use crate::looking::{Counted, Looking};
    use crate::parts::{Given, Part, Running};

    /// The part of the service that shows the guests' windows.
    #[derive(Default)]
    pub struct Windows {
        shown: Option<Shown>,
    }

    /// What runs while the guest does.
    struct Shown {
        stop: Stop,
        door: Door,
        _pictures: [Buffers; 2],
        links: Vec<(String, String)>,
    }

    impl Drop for Shown {
        fn drop(&mut self) {
            self.stop.stop();
            self.door.send(Event::End);
        }
    }

    fn show(state: &Path, looking: &Arc<Looking>) -> Result<Shown, String> {
        let said = |what: &str, error: &dyn std::fmt::Display| format!("{what}: {error}");
        let (door, events) = door().map_err(|e| said("no way into the desktop", &e))?;
        let (connected, connects) = mpsc::channel();
        let own = door.clone();
        let paths = Paths::new(state);
        std::thread::Builder::new()
            .name("dsl-desktop".into())
            .spawn(move || {
                let screen = match Screen::connect(&own, events, &paths) {
                    Ok(screen) => screen,
                    Err(error) => {
                        let _ = connected.send(Err(error));
                        return;
                    }
                };
                let _ = connected.send(Ok(()));
                if let Err(error) = screen.run() {
                    eprintln!("dsl-hostd: {error}");
                }
            })
            .map_err(|e| said("the windows' thread does not start", &e))?;
        connects
            .recv()
            .map_err(|e| said("the windows' thread ended", &e))??;

        let at = |name: &str| (name.to_owned(), channels::link(state, name));
        let links = vec![at(WINDOWS_LINK), at(BUFFERS_LINK), at(PICTURES_LINK)];
        // First, as it finds out whether another service of this state has the places.
        let mut listener = channels::bind(&links[0].1, Carries::Frames, Caller::Guest)
            .map_err(|e| said("no socket for the apps' windows", &e))?;
        let taken = Buffers::take(Path::new(&links[1].1), Arc::new(door.clone()))
            .map_err(|e| said("no socket for the apps' pictures", &e))?;
        let shared = Buffers::share(Path::new(&links[2].1), Arc::new(door.clone()))
            .map_err(|e| said("no socket for the memory of the apps' pictures", &e))?;
        let stop = Stop::new();
        let stopped = stop.clone();
        let hears = Counted {
            looking: Arc::clone(looking),
            shows: door.clone(),
        };
        std::thread::Builder::new()
            .name("dsl-windows".into())
            .spawn(move || {
                let hears: Arc<dyn guests::Hears> = Arc::new(hears);
                guests::serve(&mut listener, &stopped, &hears);
            })
            .map_err(|e| said("the apps' windows are not served", &e))?;
        Ok(Shown {
            stop,
            door,
            _pictures: [taken, shared],
            links,
        })
    }

    impl Part for Windows {
        fn name(&self) -> &'static str {
            "windows"
        }

        fn prepare(&mut self, running: &Running<'_>) -> Result<Given, String> {
            match show(running.state, &running.looking) {
                Ok(now) => self.shown = Some(now),
                // The rest of DSL works without a desktop, as on a server.
                Err(why) => {
                    eprintln!("dsl-hostd: the apps have no windows: {why}");
                    return Ok(Given::default());
                }
            }
            Ok(Given {
                arguments: vec!["--link-memory".to_owned(), format!("{PICTURES_LINK}=write")],
                ..Given::default()
            })
        }

        fn links(&self) -> Vec<(String, String)> {
            (self.shown.as_ref())
                .map(|shown| shown.links.clone())
                .unwrap_or_default()
        }

        fn stopped(&mut self) {
            self.shown = None;
        }
    }
}
