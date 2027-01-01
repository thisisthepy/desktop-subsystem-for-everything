//! The program that has one app's windows. Every app has a process of its own, so one whose
//! window hangs or crashes takes no other's with it, and the taskbar has a button for each.
//!
//! The windows are the shared window layer's. This gives it DSL's names and looks, and its way to
//! the window manager.

use std::path::Path;
use std::sync::mpsc::Receiver;
use std::sync::Arc;
use std::time::Duration;

use dsx_api::settings::PlacesIn;
use dsx_process::link_listener::connect;
use dsx_protocol::window_host::types::Attach;
use dsx_transport::{Connection, Connector, TransportError};
use dsx_window::accessibility::Role;
use dsx_window::app_window::drag_source::{desktop_starter, DragStarter};
use dsx_window::app_window::drop_target::hear_drags;
use dsx_window::app_window::host::{run_host, HostRun, UiLinks};
use dsx_window::app_window::splash::ProgramIcons;
use dsx_window::app_window::window::UiSetup;
use dsx_window::app_window::AppWindowLooks;
use dsx_window::compositor::fluent::read_theme;
use dsx_window::compositor::log::{note, use_log_names, CompositorLogger};
use dsx_window::compositor::present::WindowLooks;
use dsx_window::compositor::window_tasks::WindowTasks;
use dsx_window::input::InputEvent;
use dsx_window::scheduling;
use dsx_window::ui_automation::TreeLooks;
use windows_sys::Win32::UI::Shell::SetCurrentProcessExplicitAppUserModelID;

use super::drags::{self, Over};
use super::input_link;
use super::names::{self, APP_WINDOW_LOG, WINDOW_NAMES};
use super::tasks::{GUEST, KEY_MAPS};
use crate::layout;

/// How DSL's app windows look and what they are called.
static LOOKS: AppWindowLooks = AppWindowLooks {
    window: &WindowLooks {
        names: &WINDOW_NAMES,
        model: &GUEST.display,
        dark_mode: || read_theme().dark,
    },
    tree: &TreeLooks {
        // A distribution's apps give no tree.
        role: |_| Role::Text,
        framework: "Linux",
        description: "Desktop Subsystem for Linux",
        toast_activity: "dsl.toast",
        announcement_activity: "dsl.announcement",
        names: &WINDOW_NAMES,
    },
    // The program holds no app's icon: it is told the app's.
    icons: ProgramIcons {
        splash: 0,
        caption: 0,
    },
    guest: &GUEST,
    product_icon: || None,
    dialog_item: "Thisisthepy.DSL.SystemDialog",
};

/// Reaches the window manager.
struct Manager(String);

impl Connector for Manager {
    fn connect(&mut self, _timeout: Duration) -> Result<Box<dyn Connection>, TransportError> {
        Ok(connect(&self.0)?)
    }
}

/// Sends what the user does to the window manager. What cannot be sent is dropped: nobody wants
/// a press delivered long after it happened.
fn send_input(place: &str, events: Receiver<InputEvent>, tasks: &WindowTasks) {
    scheduling::raise_this_thread();
    let mut link: Option<Box<dyn Connection>> = None;
    while let Ok(event) = events.recv() {
        let Some(frame) = input_link::encode(&tasks.input(event)) else {
            continue;
        };
        if link.as_mut().is_some_and(|link| link.send(&frame).is_ok()) {
            continue;
        }
        // The first, or the window manager is another since.
        link = connect(place).ok();
        if link.as_mut().is_some_and(|link| link.send(&frame).is_err()) {
            link = None;
        }
    }
}

/// Has the app's windows on the button of its entry in the start menu.
fn use_app_id(app: &str) -> Result<(), String> {
    let wide: Vec<u16> = app.encode_utf16().chain(std::iter::once(0)).collect();
    // SAFETY: a string that ends with a zero, read during the call.
    let done = unsafe { SetCurrentProcessExplicitAppUserModelID(wide.as_ptr()) };
    if done < 0 {
        return Err(format!(
            "the taskbar does not know the app (error {done:#x})"
        ));
    }
    Ok(())
}

/// Has the window manager at `place` hear of the drags over the windows, and gives what asks it for
/// those out of them.
fn drags_of(
    place: &str,
    tasks: &WindowTasks,
    logger: Option<Arc<CompositorLogger>>,
) -> DragStarter {
    hear_drags(Arc::new(Over::new(place.to_owned(), tasks.clone())));
    let place = place.to_owned();
    desktop_starter(
        Arc::new(move |out| drags::find(&place, out)),
        tasks.clone(),
        Arc::new(move |line| note(logger.as_deref(), line)),
        &WINDOW_NAMES,
    )
}

/// Has the windows of the app `app` until its last one closes. The user's state is in `state`.
pub fn run(state: &Path, app: String) -> Result<(), String> {
    use_log_names(&APP_WINDOW_LOG);
    for done in [scheduling::raise_this_process(), use_app_id(&app)] {
        if let Err(why) = done {
            eprintln!("dsl-app-window: {why}");
        }
    }
    // The app may run for days, so its windows' lines are in the part of the log that is bounded.
    let logger = CompositorLogger::open(layout::windows_log(state))
        .map_err(|why| eprintln!("dsl-app-window: {why}"))
        .ok()
        .map(Arc::new);
    let input = names::input(state);
    let drags = names::drags(state);
    let places = PlacesIn {
        dir: layout::app_windows(state),
        apps: &GUEST.apps,
    };
    let package = app.clone();
    run_host(HostRun {
        connector: Box::new(Manager(names::hosts(state))),
        attach: Attach {
            package_name: app,
            process_id: std::process::id(),
            launch: false,
            shortcut_id: String::new(),
        },
        build: "dsl-app-window",
        guest: GUEST.name,
        names: &WINDOW_NAMES,
        logger: logger.clone(),
        serve_input: Box::new(move |events, tasks| send_input(&input, events, &tasks)),
        ui: Box::new(move |links: UiLinks| UiSetup {
            drags: Some(drags_of(&drags, &links.tasks, logger.clone())),
            report: links.report,
            input: links.input,
            surfaces: links.surfaces,
            presenters: links.presenters,
            logger,
            listing: Arc::default(),
            listed: None,
            first_window: None,
            trees: None,
            key_maps: None,
            key_map_model: &KEY_MAPS,
            looks: &LOOKS,
            give_back_minimized: dsx_base::heap::give_back,
            tasks: links.tasks,
            // What is dropped is heard of as every drag is.
            drops: None,
            package,
            places: Some(Arc::new(places)),
        }),
    })
}
